#!/usr/bin/env python3
"""Regression/negative-control tests for tools/bench-android17-line-table-ab.py (#177)."""

from __future__ import annotations

import copy
import hashlib
import importlib.util
import json
import os
import shutil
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
BENCH = HERE / "bench-android17-line-table-ab.py"
_spec = importlib.util.spec_from_file_location("bench_android17_line_table_ab", BENCH)
assert _spec is not None and _spec.loader is not None
B = importlib.util.module_from_spec(_spec)
sys.modules["bench_android17_line_table_ab"] = B
_spec.loader.exec_module(B)


def _read_build_info(path: Path) -> dict | None:
    try:
        return B.B164.read_build_info(str(path))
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
        "clean xref (dirty=false, index_format=22) not found; set XREF_BIN for #177 synthetic tests"
    )


def find_probe(side: str) -> Path:
    if side == "baseline":
        env_names = ("XREF_BASELINE_PROBE_BIN", "XREF_PROBE_BIN")
        name = "search_phase_probe"
    else:
        env_names = ("XREF_CANDIDATE_PROBE_BIN",)
        name = "line_table_probe"
    candidates: list[Path] = []
    for env_name in env_names:
        value = os.environ.get(env_name, "")
        if value:
            candidates.append(Path(value))
    candidates.extend(
        [
            HERE.parent / "target" / "release" / "examples" / f"{name}.exe",
            HERE.parent / "target" / "release" / "examples" / name,
            HERE.parent / "target" / "debug" / "examples" / f"{name}.exe",
            HERE.parent / "target" / "debug" / "examples" / name,
        ]
    )
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    raise unittest.SkipTest(
        f"{side} probe {name} not found; set XREF_*_PROBE_BIN for #177 synthetic tests"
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


def expect_reject(report: dict, label: str) -> None:
    try:
        B.validate_public_report(report, require_passed=True)
    except B.BenchError:
        return
    raise AssertionError(f"validator accepted tampered report: {label}")


def rederive_synthetic(report: dict) -> None:
    """Recompute public derived fields so only underlying event tampering remains."""
    report["http"]["summary"] = B.build_http_summary(report["http"]["events"])
    report["probe"]["summary"] = B.build_probe_summary(report["probe"]["events"])
    controls = report["controls"]
    controls["normal_instrumented_parity_ok"] = all(
        e["normal_instrumented_parity_ok"] is True for e in report["probe"]["events"]
    )
    controls["oracle_all_ok"] = all(
        e["oracle_ok"] is True for e in report["http"]["events"]
    ) and all(e["oracle_ok"] is True for e in report["probe"]["events"])
    controls["result_parity_ok"] = all(
        e["parity_ok"] is True for e in report["http"]["events"]
    ) and all(e["parity_ok"] is True for e in report["probe"]["events"])
    controls["schedule_interleaved_ok"] = True
    controls["all_events_bounded"] = B._events_bounded(
        report["http"]["events"], report["probe"]["events"], report["workload"]
    )
    controls["phase_sum_within_tolerance_ok"] = B._phase_sums_within_tolerance(
        report["probe"]["events"]
    )
    controls["line_table_work_verified"] = B._line_table_work_verified(
        report["probe"]["events"]
    )
    controls["redaction_self_check_ok"] = True
    report["verdict"] = B.build_verdict(
        fixture_kind=report["fixture_kind"],
        baseline=report["baseline"],
        candidate=report["candidate"],
        http_summary=report["http"]["summary"],
        probe_summary=report["probe"]["summary"],
        http_events=report["http"]["events"],
        probe_events=report["probe"]["events"],
        controls=controls,
        redaction_ok=True,
    )
    report["status"] = "passed" if report["verdict"]["measurement_valid"] else "failed"


class HarnessUnitTests(unittest.TestCase):
    """Negative controls that do not require prebuilt clean binaries/probes."""

    def test_output_guard_existing_reserved_namespace_symlink_and_protected(self) -> None:
        with tempfile.TemporaryDirectory(prefix="openxref-177-output-") as tmp:
            root = Path(tmp)
            existing = root / "existing.json"
            existing.write_text("keep-me\n", encoding="utf-8")
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(existing))
            self.assertEqual(ctx.exception.code, "output_exists")
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep-me\n")
            for bad_text, code in (
                ("-", "bad_arguments"),
                ("", "bad_arguments"),
                (str(root / "missing" / "report.json"), "output_parent_missing"),
                (str(root / "CON"), "output_reserved_name"),
                (str(root / "NUL"), "output_reserved_name"),
                (str(root / "con.txt"), "output_reserved_name"),
                (str(root / "AUX.json"), "output_reserved_name"),
                (str(root / "COM1.log"), "output_reserved_name"),
                (str(root / "report."), "output_reserved_name"),
                (str(root / "report "), "output_reserved_name"),
                (str(root / "stream:name.json"), "output_path_unsafe"),
                (str(root / ".." / "escape.json"), "output_path_unsafe"),
                ("\\\\?\\C:\\temp\\report.json", "output_path_unsafe"),
            ):
                with self.assertRaises(B.BenchError) as ctx:
                    B.output_guard(bad_text)
                self.assertEqual(ctx.exception.code, code, bad_text)
            protected = root / "protected"
            protected.mkdir()
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(protected / "report.json"), [protected])
            self.assertEqual(ctx.exception.code, "output_inside_protected_tree")
            with self.assertRaises(B.BenchError) as ctx:
                B.ensure_private_work_dir(str(protected), [protected])
            self.assertEqual(ctx.exception.code, "output_inside_protected_tree")
            with self.assertRaises(B.BenchError) as ctx:
                B.ensure_private_work_dir(str(root / "missing-work"), [])
            self.assertEqual(ctx.exception.code, "workdir_missing")
            # Symlink leaf, dangling symlink, ancestor symlink (when supported).
            try:
                target = root / "target.json"
                leaf_link = root / "leaf-link.json"
                os.symlink(target, leaf_link)
                with self.assertRaises(B.BenchError) as ctx:
                    B.output_guard(str(leaf_link))
                self.assertEqual(ctx.exception.code, "output_symlink")
                dir_link = root / "dir-link"
                real_dir = root / "real-dir"
                real_dir.mkdir()
                os.symlink(real_dir, dir_link, target_is_directory=True)
                with self.assertRaises(B.BenchError) as ctx:
                    B.output_guard(str(dir_link / "report.json"))
                self.assertEqual(ctx.exception.code, "output_symlink")
            except (OSError, NotImplementedError):
                pass
            # write_json_new never overwrites and private mode is 0600 on POSIX.
            pub = root / "pub.json"
            priv = root / "priv.json"
            B.write_json_new(pub, {"ok": True})
            B.write_json_new(priv, {"ok": True}, private=True)
            if os.name != "nt":
                self.assertEqual(stat.S_IMODE(pub.stat().st_mode), 0o644)
                self.assertEqual(stat.S_IMODE(priv.stat().st_mode), 0o600)
            with self.assertRaises(B.BenchError) as ctx:
                B.write_json_new(pub, {"ok": False})
            self.assertEqual(ctx.exception.code, "output_exists")
            self.assertEqual(json.loads(pub.read_text(encoding="utf-8")), {"ok": True})

    def test_fingerprint_operational_sidecars_wal_current_and_bounds(self) -> None:
        with tempfile.TemporaryDirectory(prefix="openxref-177-fp-") as tmp:
            root = Path(tmp)
            (root / "generations" / "gen-x").mkdir(parents=True)
            (root / "CURRENT").write_text("gen-x\n", encoding="utf-8")
            gen = root / "generations" / "gen-x"
            (gen / "manifest.json").write_text("{}\n", encoding="utf-8")
            (gen / "index.sqlite").write_bytes(b"sqlite")
            (gen / "index.sqlite-wal").write_bytes(b"wal")
            strict_before = B.full_tree_fingerprint(root)
            imm_before = B._fingerprint_digest(B.immutable_tree_fingerprint(root))
            # Operational reader lease and shm are allowed and do not change
            # immutable identity; strict diff reports only operational paths.
            lease_dir = root / ".reader-leases" / "gen-x"
            lease_dir.mkdir(parents=True)
            (lease_dir / "lease").write_text("lease", encoding="utf-8")
            (gen / "index.sqlite-shm").write_bytes(b"shm")
            strict_after = B.full_tree_fingerprint(root)
            imm_after = B._fingerprint_digest(B.immutable_tree_fingerprint(root))
            self.assertEqual(imm_before, imm_after)
            self.assertTrue(B._operational_diff_only(strict_before, strict_after))
            self.assertTrue(B._no_wal_or_current_changed(strict_before, strict_after))
            # WAL and CURRENT changes are never accepted as operational.
            (gen / "index.sqlite-wal").write_bytes(b"wal-changed")
            strict_wal = B.full_tree_fingerprint(root)
            self.assertFalse(B._no_wal_or_current_changed(strict_before, strict_wal))
            self.assertFalse(B._operational_diff_only(strict_before, strict_wal))
            (gen / "index.sqlite-wal").write_bytes(b"wal")
            (root / "CURRENT").write_text("gen-y\n", encoding="utf-8")
            strict_cur = B.full_tree_fingerprint(root)
            self.assertFalse(B._no_wal_or_current_changed(strict_before, strict_cur))
            try:
                os.symlink(gen / "manifest.json", gen / "link.json")
                with self.assertRaises(B.BenchError) as ctx:
                    B.full_tree_fingerprint(root)
                self.assertEqual(ctx.exception.code, "reader_not_independent")
            except (OSError, NotImplementedError):
                pass

    def test_events_bounded_phase_tolerance_line_table_work_helpers(self) -> None:
        wall = 1_000_000
        phase = {field: 0 for field in B.PHASE_FIELDS}
        phase["content_read_ns"] = wall
        event = {
            "group": 0,
            "side": "baseline",
            "class": "search_unique",
            "slot": 0,
            "repeat": 0,
            "wall_ns": wall,
            "normal_wall_ns": wall,
            "phase_ns": phase,
            "phase_sum_ns": wall,
            "residual_ns": 0,
            "counts": {field: 0 for field in B.COUNTER_FIELDS},
            "outcome": {"complete": True, "truncated": False, "degraded": False, "full_scan": False, "hits_returned": 0},
            "line_table_work": {"line_table_builds": 0, "source": B.LEGACY_LINE_TABLE_SOURCE},
            "oracle_ok": True,
            "normal_instrumented_parity_ok": True,
            "parity_ok": True,
        }
        for field in B.FLAG_COUNTER_FIELDS:
            event["counts"][field] = False
        event["counts"]["candidate_files"] = 0
        event["counts"]["scanned_files"] = 0
        event["counts"]["content_read_files"] = 0
        event["counts"]["content_read_bytes"] = 0
        event["counts"]["files_matched"] = 0
        event["counts"]["hits_returned"] = 0
        event["counts"]["non_ascii_files"] = 0
        self.assertTrue(B._phase_sums_within_tolerance([event]))
        bad_tol = copy.deepcopy(event)
        bad_tol["phase_ns"]["content_read_ns"] = wall + B.phase_tolerance_ns(wall) + 1
        self.assertFalse(B._phase_sums_within_tolerance([bad_tol]))
        # Full 54-event grid required by the pair-reduction check.
        full = []
        seq = 0
        for group in range(B.GROUPS):
            for side in B.SCHEDULE[group]:
                for cls, slot in B.QUERY_ORDER:
                    for repeat in range(B.PROBE_REPEATS):
                        ev = copy.deepcopy(event)
                        ev.update({"group": group, "side": side, "class": cls, "slot": slot, "repeat": repeat, "sequence": seq})
                        if side == "baseline":
                            ev["counts"]["content_read_files"] = 1
                            ev["counts"]["scanned_files"] = 1
                            ev["counts"]["candidate_files"] = 1
                            ev["line_table_work"] = {"line_table_builds": 1, "source": B.LEGACY_LINE_TABLE_SOURCE}
                        else:
                            ev["counts"]["files_matched"] = 0
                            ev["line_table_work"] = {"line_table_builds": 0, "source": B.ACTUAL_LINE_TABLE_SOURCE}
                        full.append(ev)
                        seq += 1
        self.assertTrue(B._line_table_work_verified(full))
        bad_work = copy.deepcopy(full)
        bad_work[0]["line_table_work"]["line_table_builds"] = 2
        self.assertFalse(B._line_table_work_verified(bad_work))
        bad_source = copy.deepcopy(full)
        bad_source[0]["line_table_work"]["source"] = B.ACTUAL_LINE_TABLE_SOURCE
        self.assertFalse(B._line_table_work_verified(bad_source))
        bad_candidate = copy.deepcopy(full)
        for ev in bad_candidate:
            if ev["side"] == "candidate":
                ev["counts"]["files_matched"] = 2
                ev["line_table_work"]["line_table_builds"] = 2
                break
        self.assertFalse(B._line_table_work_verified(bad_candidate))

    def test_http_error_partial_timeout_actual_body_bytes(self) -> None:
        def one_shot(response: bytes, *, delay: float = 0.0) -> tuple[int, threading.Thread]:
            server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            server.bind(("127.0.0.1", 0))
            server.listen(1)
            port = int(server.getsockname()[1])

            def worker() -> None:
                try:
                    conn, _ = server.accept()
                    try:
                        conn.recv(4096)
                        conn.sendall(response)
                        if delay:
                            time.sleep(delay)
                    finally:
                        try:
                            conn.close()
                        except Exception:
                            pass
                finally:
                    try:
                        server.close()
                    except Exception:
                        pass

            thread = threading.Thread(target=worker, daemon=True)
            thread.start()
            return port, thread

        q = {
            "class": "search_unique",
            "slot": 0,
            "params": {"q": "x", "limit": 1},
            "endpoint": "/api/v1/search",
        }
        # HTTP 500 with a 5-byte body: actual bytes recorded, error classified.
        body = b"hello"
        port, thread = one_shot(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5\r\nConnection: close\r\n\r\n" + body
        )
        event, private = B.perform_http_request(
            port, q, "pin", timeout=2.0, deadline=time.monotonic() + 3.0, judge=lambda *args: True
        )
        thread.join(timeout=2)
        self.assertEqual(event["http_status"], 500)
        self.assertEqual(event["error_class"], "http_error")
        self.assertEqual(event["outcome"], "error")
        self.assertEqual(event["body_bytes"], 5)
        self.assertIsNone(event["complete"])
        self.assertIsNone(event["truncated"])
        self.assertIsNone(event["result_count"])
        self.assertEqual(event["counts"], {"candidate_files": None, "scanned_files": None, "full_scan": None})
        self.assertFalse(event["oracle_ok"])
        self.assertIsNone(private["response_digest"])

        # Timeout after 4 body bytes with Content-Length 100: actual partial
        # bytes received are counted (never fabricated as 0).
        port, thread = one_shot(
            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nabcd",
            delay=0.6,
        )
        event, private = B.perform_http_request(
            port, q, "pin", timeout=0.15, deadline=time.monotonic() + 0.35, judge=lambda *args: True
        )
        thread.join(timeout=2)
        self.assertEqual(event["error_class"], "timeout")
        self.assertEqual(event["outcome"], "error")
        self.assertEqual(event["body_bytes"], 4)
        self.assertEqual(event["http_status"], 200)
        self.assertFalse(event["oracle_ok"])
        self.assertIsNone(private["response_digest"])

        # Partial success response: complete=false/truncated=true is recorded
        # as outcome=partial with actual body bytes and oracle/judge result.
        payload = {
            "snapshot_id": "pin",
            "hits": [],
            "next_offset": None,
            "complete": False,
            "truncated": True,
            "candidate_files": 1,
            "scanned_files": 1,
            "full_scan": False,
        }
        raw = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        port, thread = one_shot(
            b"HTTP/1.1 200 OK\r\nContent-Length: "
            + str(len(raw)).encode("ascii")
            + b"\r\nConnection: close\r\n\r\n"
            + raw
        )
        event, private = B.perform_http_request(
            port, q, "pin", timeout=2.0, deadline=time.monotonic() + 3.0, judge=lambda *args: True
        )
        thread.join(timeout=2)
        self.assertEqual(event["outcome"], "partial")
        self.assertIs(event["complete"], False)
        self.assertIs(event["truncated"], True)
        self.assertEqual(event["result_count"], 0)
        self.assertEqual(event["body_bytes"], len(raw))
        self.assertEqual(event["counts"], {"candidate_files": 1, "scanned_files": 1, "full_scan": False})
        self.assertTrue(event["oracle_ok"])
        self.assertIsNotNone(private["response_digest"])
        self.assertEqual(private["response"], payload)

        # Invalid JSON on HTTP 200 is classified invalid_json with exact bytes.
        bad = b"{not-json"
        port, thread = one_shot(
            b"HTTP/1.1 200 OK\r\nContent-Length: "
            + str(len(bad)).encode("ascii")
            + b"\r\nConnection: close\r\n\r\n"
            + bad
        )
        event, _ = B.perform_http_request(
            port, q, "pin", timeout=2.0, deadline=time.monotonic() + 3.0, judge=lambda *args: True
        )
        thread.join(timeout=2)
        self.assertEqual(event["error_class"], "invalid_json")
        self.assertEqual(event["outcome"], "error")
        self.assertEqual(event["body_bytes"], len(bad))

    def test_probe_elf_markers_and_provenance_binding(self) -> None:
        with tempfile.TemporaryDirectory(prefix="openxref-177-elf-") as tmp:
            root = Path(tmp)
            musl = root / "probe-musl"
            musl.write_bytes(fake_elf(b"\x00musl\x00"))
            glibc = root / "probe-glibc"
            glibc.write_bytes(fake_elf(b"\x00musl\x00GLIBC_2.2\x00"))
            interp = root / "probe-interp"
            interp.write_bytes(fake_elf(b"\x00musl\x00", interp=True))
            self.assertTrue(B.B171.inspect_probe_elf(musl)["musl_release"])
            self.assertFalse(B.B171.inspect_probe_elf(glibc)["musl_release"])
            self.assertTrue(B.B171.inspect_probe_elf(glibc)["glibc_markers"])
            self.assertFalse(B.B171.inspect_probe_elf(interp)["static_elf"])
            self.assertFalse(B.B171.inspect_probe_elf(interp)["musl_release"])
            ident = B.read_probe_identity(str(musl), "baseline", "authorized_existing_fixed_snapshot", None, B.BASELINE_COMMIT)
            self.assertTrue(ident["static_elf"] and ident["musl_release"])
            with self.assertRaises(B.BenchError) as ctx:
                B.read_probe_identity(str(glibc), "baseline", "authorized_existing_fixed_snapshot", None, B.BASELINE_COMMIT)
            self.assertEqual(ctx.exception.code, "binary_identity_mismatch")
            with self.assertRaises(B.BenchError) as ctx:
                B.read_probe_identity(str(musl), "baseline", "authorized_existing_fixed_snapshot", "0" * 64, B.BASELINE_COMMIT)
            self.assertEqual(ctx.exception.code, "binary_identity_mismatch")
            with self.assertRaises(B.BenchError) as ctx:
                B.read_probe_identity(str(root / "missing"), "baseline", "authorized_existing_fixed_snapshot", None, B.BASELINE_COMMIT)
            self.assertEqual(ctx.exception.code, "binary_not_found")
            with self.assertRaises(B.BenchError) as ctx:
                B.read_xref_identity(str(root / "missing"), "baseline", "authorized_existing_fixed_snapshot", None, B.BASELINE_COMMIT)
            self.assertEqual(ctx.exception.code, "binary_not_found")
            bogus_bin = root / "bogus-bin"
            bogus_bin.write_bytes(fake_elf(b"musl"))
            with self.assertRaises(B.BenchError) as ctx:
                B.read_xref_identity(str(bogus_bin), "baseline", "authorized_existing_fixed_snapshot", None, B.BASELINE_COMMIT)
            self.assertEqual(ctx.exception.code, "binary_identity_mismatch")

        binary_identity = {"sha256": "1" * 64}
        probe_identity = {"sha256": "2" * 64}

        def provenance(commit: str, sha: str, **overrides):
            data = {
                "schema": B.PROVENANCE_SCHEMA,
                "code_commit": commit,
                "version": B.AUTHORIZED_VERSION,
                "index_format": 22,
                "dirty": "false",
                "target": B.AUTHORIZED_MUSL_TARGET,
                "profile": B.AUTHORIZED_PROFILE,
                "cargo_locked": True,
                "binary_sha256": sha,
                "rustc_version": "rustc 1.99.1",
            }
            data.update(overrides)
            return data

        with tempfile.TemporaryDirectory(prefix="openxref-177-prov-") as tmp:
            root = Path(tmp)
            for matched, sha in (("binary", "1" * 64), ("probe", "2" * 64)):
                path = root / f"prov-{matched}.json"
                path.write_text(json.dumps(provenance(B.BASELINE_COMMIT, sha)), encoding="utf-8")
                result = B.bind_authorized_provenance(
                    str(path), "baseline", B.BASELINE_COMMIT, binary_identity, probe_identity
                )
                self.assertEqual(result["matched_artifact"], matched)
            wrong = root / "prov-wrong.json"
            wrong.write_text(json.dumps(provenance(B.BASELINE_COMMIT, "3" * 64)), encoding="utf-8")
            with self.assertRaises(B.BenchError) as ctx:
                B.bind_authorized_provenance(
                    str(wrong), "baseline", B.BASELINE_COMMIT, binary_identity, probe_identity
                )
            self.assertEqual(ctx.exception.code, "build_provenance_invalid")
            for label, overrides in (
                ("dirty", {"dirty": "true"}),
                ("profile", {"profile": "debug"}),
                ("target", {"target": "x86_64-unknown-linux-gnu"}),
                ("locked", {"cargo_locked": False}),
                ("schema", {"schema": "wrong"}),
                ("rustc", {"rustc_version": ""}),
                ("version", {"version": "9.9.9"}),
                ("commit", {"code_commit": "0" * 40}),
            ):
                bad = provenance(B.BASELINE_COMMIT, "1" * 64, **overrides)
                path = root / f"prov-{label}.json"
                path.write_text(json.dumps(bad), encoding="utf-8")
                with self.assertRaises(B.BenchError) as ctx:
                    B.bind_authorized_provenance(
                        str(path), "baseline", B.BASELINE_COMMIT, binary_identity, probe_identity
                    )
                self.assertEqual(ctx.exception.code, "build_provenance_invalid", label)
            missing_key = provenance(B.BASELINE_COMMIT, "1" * 64)
            missing_key.pop("rustc_version")
            path = root / "prov-missing-key.json"
            path.write_text(json.dumps(missing_key), encoding="utf-8")
            with self.assertRaises(B.BenchError) as ctx:
                B.bind_authorized_provenance(
                    str(path), "baseline", B.BASELINE_COMMIT, binary_identity, probe_identity
                )
            self.assertEqual(ctx.exception.code, "build_provenance_invalid")
            with self.assertRaises(B.BenchError) as ctx:
                B.bind_authorized_provenance(
                    str(root / "missing.json"), "baseline", B.BASELINE_COMMIT, binary_identity, probe_identity
                )
            self.assertEqual(ctx.exception.code, "build_provenance_missing")
            good = root / "prov-binary.json"
            extra = root / "prov-probe.json"
            extra.write_text(json.dumps(provenance(B.BASELINE_COMMIT, "2" * 64)), encoding="utf-8")
            result = B.bind_authorized_provenance(
                str(good),
                "baseline",
                B.BASELINE_COMMIT,
                binary_identity,
                probe_identity,
                str(extra),
            )
            self.assertIsNotNone(result["extra_probe_provenance"])

    def test_authorized_workload_config_parse_limits(self) -> None:
        def config() -> dict:
            header = {
                "schema": "openxref-musl-mixed-private-workload-v1",
                "public_workload_id": "musl-146-fixed-3mount-mixed-v1",
                "pin": "pin-x",
                "pin_alias": "pin-current",
                "wrong_pin": "pin-y",
                "mount_aliases": ["repo-a", "repo-b", "repo-c"],
                "repeats": 3,
                "warmup_passes": 1,
                "light_concurrency": 4,
                "heavy_concurrency": 4,
                "light_rounds_per_block": 4,
                "heavy_max_requests_per_worker": 8,
                "phase_timeout_s": 30,
                "http_timeout_s": 30,
            }
            unique_oracle = {
                "kind": "search_unique",
                "path": "src/a.c",
                "start_line": 3,
                "text_sha256": "a" * 64,
                "expected_hits": 1,
                "expected_complete": True,
                "expected_truncated": False,
                "expected_outcome": "success",
            }
            light = [
                {
                    "alias": "L01",
                    "opcode": "file_window",
                    "endpoint": "/api/v1/file",
                    "params": {"path": "src/a.c", "start_line": 1, "end_line": 5},
                    "oracle": {"kind": "file_window", "path": "src/a.c", "start_line": 1, "end_line": 5},
                },
                {
                    "alias": "L02",
                    "opcode": "search_unique",
                    "endpoint": "/api/v1/search",
                    "params": {"q": "needle_a", "limit": 20},
                    "oracle": dict(unique_oracle),
                },
                {
                    "alias": "L03",
                    "opcode": "search_unique",
                    "endpoint": "/api/v1/search",
                    "params": {"q": "needle_b", "limit": 20},
                    "oracle": dict(unique_oracle),
                },
                {
                    "alias": "L04",
                    "opcode": "search_no_hit",
                    "endpoint": "/api/v1/search",
                    "params": {"q": "no_such", "limit": 20},
                    "oracle": {"kind": "search_no_hit", "expected_outcome": "success"},
                },
            ]
            return {**header, "light_queries": light, "heavy_query": {"opcode": "heavy"}}

        cfg = config()
        queries, returned = B.parse_authorized_queries(cfg, "pin-x")
        self.assertIs(returned, cfg)
        self.assertEqual([(q["class"], q["slot"]) for q in queries], list(B.QUERY_ORDER))
        self.assertEqual([q["query"] for q in queries], ["needle_a", "needle_b", "no_such"])
        self.assertEqual([q["limit"] for q in queries], [20, 20, 20])
        self.assertEqual(queries[0]["endpoint"], "/api/v1/search")
        self.assertEqual(queries[0]["params"], {"q": "needle_a", "limit": 20})

        cases = []
        bad = config(); bad["pin"] = "pin-other"; cases.append(("pin", bad, "pin_mismatch"))
        bad = config(); bad["light_queries"][1]["params"]["case_sensitive"] = True; cases.append(("extra param", bad, "probe_unsupported_parameter"))
        bad = config(); bad["light_queries"][1]["params"]["snapshot_id"] = "pin-x"; cases.append(("snapshot param", bad, "config_invalid"))
        bad = config(); bad["light_queries"][1]["oracle"]["expected_hits"] = 2; cases.append(("unique hits", bad, "config_invalid"))
        bad = config(); bad["light_queries"][1]["oracle"]["kind"] = "search_no_hit"; cases.append(("oracle kind", bad, "config_invalid"))
        bad = config(); bad["light_queries"][1]["oracle"]["text_sha256"] = "A" * 64; cases.append(("oracle sha", bad, "config_invalid"))
        bad = config(); bad["light_queries"][1]["oracle"]["expected_complete"] = False; cases.append(("complete", bad, "config_invalid"))
        bad = config(); bad["light_queries"][1]["params"]["q"] = "  "; cases.append(("empty q", bad, "config_invalid"))
        bad = config(); bad["light_queries"][1]["params"]["limit"] = 1001; cases.append(("limit", bad, "config_invalid"))
        bad = config(); bad["light_queries"] = [q for q in bad["light_queries"] if q["opcode"] != "search_no_hit"]; cases.append(("missing nohit", bad, "config_invalid"))
        bad = config(); bad["mount_aliases"] = ["repo-a", "repo-b"]; cases.append(("labels", bad, "config_invalid"))
        bad = config(); bad["schema"] = "wrong-schema"; cases.append(("schema", bad, "config_invalid"))
        for label, cfg_bad, code in cases:
            with self.assertRaises(B.BenchError, msg=label) as ctx:
                B.parse_authorized_queries(cfg_bad, "pin-x")
            self.assertEqual(ctx.exception.code, code, label)

    def test_missing_inputs_cli_typed_errors_and_no_output(self) -> None:
        with tempfile.TemporaryDirectory(prefix="openxref-177-cli-neg-") as tmp:
            root = Path(tmp)
            out = root / "out.json"
            priv = root / "priv.json"
            completed = run_cli(
                "--fixture",
                "synthetic",
                "--baseline-binary",
                str(root / "missing-xref"),
                "--candidate-binary",
                str(root / "missing-xref"),
                "--baseline-probe",
                str(root / "missing-bp"),
                "--candidate-probe",
                str(root / "missing-cp"),
                "--out",
                str(out),
            )
            self.assertEqual(completed.returncode, 2)
            payload = json.loads(completed.stdout)
            self.assertEqual(payload["error"]["code"], "binary_not_found")
            self.assertFalse(out.exists())
            # Authorized required inputs are typed blockers.
            completed = run_cli("--fixture", "authorized", "--out", str(out), "--private-out", str(priv))
            self.assertEqual(completed.returncode, 2)
            payload = json.loads(completed.stdout)
            self.assertEqual(payload["error"]["code"], "config_invalid")
            self.assertFalse(out.exists())
            self.assertFalse(priv.exists())
            # Synthetic size bounds are typed before any work/output.
            completed = run_cli(
                "--fixture",
                "synthetic",
                "--baseline-binary",
                str(root / "missing-xref"),
                "--candidate-binary",
                str(root / "missing-xref"),
                "--baseline-probe",
                str(root / "missing-bp"),
                "--candidate-probe",
                str(root / "missing-cp"),
                "--synthetic-size",
                "3",
                "--out",
                str(out),
            )
            self.assertEqual(completed.returncode, 2)
            self.assertEqual(json.loads(completed.stdout)["error"]["code"], "bad_arguments")
            self.assertFalse(out.exists())
            # Output guards refuse existing/symlink/reserved/protected before run.
            existing = root / "existing.json"
            existing.write_text("keep\n", encoding="utf-8")
            completed = run_cli(
                "--fixture",
                "synthetic",
                "--baseline-binary",
                str(root / "missing-xref"),
                "--candidate-binary",
                str(root / "missing-xref"),
                "--out",
                str(existing),
            )
            self.assertEqual(completed.returncode, 2)
            self.assertEqual(json.loads(completed.stdout)["error"]["code"], "output_exists")
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep\n")
            completed = run_cli(
                "--fixture",
                "synthetic",
                "--baseline-binary",
                str(root / "missing-xref"),
                "--candidate-binary",
                str(root / "missing-xref"),
                "--out",
                str(root / "NUL"),
            )
            self.assertEqual(completed.returncode, 2)
            self.assertEqual(json.loads(completed.stdout)["error"]["code"], "output_reserved_name")
            repo_root = HERE.parent
            protected_out = repo_root / "docs" / "data" / "should-never-exist-177.json"
            completed = run_cli(
                "--fixture",
                "synthetic",
                "--baseline-binary",
                str(root / "missing-xref"),
                "--candidate-binary",
                str(root / "missing-xref"),
                "--out",
                str(protected_out),
            )
            self.assertEqual(completed.returncode, 2)
            self.assertEqual(json.loads(completed.stdout)["error"]["code"], "output_inside_protected_tree")
            self.assertFalse(protected_out.exists())
            # Offline verifier fails closed on missing/invalid/tampered JSON.
            bad = root / "bad.json"
            bad.write_text("{not-json", encoding="utf-8")
            completed = run_cli("--verify-report", str(bad))
            self.assertEqual(completed.returncode, 2)
            self.assertEqual(json.loads(completed.stdout)["error"]["code"], "report_schema_invalid")
            completed = run_cli("--verify-report", str(root / "missing-report.json"))
            self.assertEqual(completed.returncode, 2)
            self.assertEqual(json.loads(completed.stdout)["error"]["code"], "report_schema_invalid")
            # Authorized missing artifact path is a typed blocker before any output.
            cfg = {
                "schema": "openxref-musl-mixed-private-workload-v1",
                "public_workload_id": "musl-146-fixed-3mount-mixed-v1",
                "pin": "pin-x",
                "pin_alias": "pin-current",
                "wrong_pin": "pin-y",
                "mount_aliases": ["repo-a", "repo-b", "repo-c"],
                "repeats": 3,
                "warmup_passes": 1,
                "light_concurrency": 4,
                "heavy_concurrency": 4,
                "light_rounds_per_block": 4,
                "heavy_max_requests_per_worker": 8,
                "phase_timeout_s": 30,
                "http_timeout_s": 30,
                "light_queries": [
                    {
                        "alias": "L01",
                        "opcode": "file_window",
                        "endpoint": "/api/v1/file",
                        "params": {"path": "a.c", "start_line": 1, "end_line": 2},
                        "oracle": {"kind": "file_window"},
                    },
                    {
                        "alias": "L02",
                        "opcode": "search_unique",
                        "endpoint": "/api/v1/search",
                        "params": {"q": "a", "limit": 20},
                        "oracle": {
                            "kind": "search_unique",
                            "path": "a.c",
                            "start_line": 0,
                            "text_sha256": "a" * 64,
                            "expected_hits": 1,
                            "expected_complete": True,
                            "expected_truncated": False,
                            "expected_outcome": "success",
                        },
                    },
                    {
                        "alias": "L03",
                        "opcode": "search_unique",
                        "endpoint": "/api/v1/search",
                        "params": {"q": "b", "limit": 20},
                        "oracle": {
                            "kind": "search_unique",
                            "path": "b.c",
                            "start_line": 0,
                            "text_sha256": "b" * 64,
                            "expected_hits": 1,
                            "expected_complete": True,
                            "expected_truncated": False,
                            "expected_outcome": "success",
                        },
                    },
                    {
                        "alias": "L04",
                        "opcode": "search_no_hit",
                        "endpoint": "/api/v1/search",
                        "params": {"q": "c", "limit": 20},
                        "oracle": {"kind": "search_no_hit", "expected_outcome": "success"},
                    },
                ],
                "heavy_query": {},
            }
            cfg_path = root / "auth-config.json"
            cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
            out_artifact = root / "auth-missing-artifact-report.json"
            placeholder = str(root / "missing-file")
            completed = run_cli(
                "--fixture",
                "authorized",
                "--baseline-binary",
                placeholder,
                "--candidate-binary",
                placeholder,
                "--baseline-probe",
                placeholder,
                "--candidate-probe",
                placeholder,
                "--baseline-provenance",
                placeholder,
                "--candidate-provenance",
                placeholder,
                "--baseline-index",
                str(root / "missing-copy-1"),
                "--candidate-index",
                str(root / "missing-copy-2"),
                "--identity-index",
                str(root / "missing-artifact"),
                "--root",
                str(root / "missing-root"),
                "--snapshot",
                "pin-x",
                "--config",
                str(cfg_path),
                "--reference-report",
                str(B.FROZEN_REFERENCE_169_PATH),
                "--out",
                str(out_artifact),
            )
            self.assertEqual(completed.returncode, 2)
            self.assertEqual(json.loads(completed.stdout)["error"]["code"], "artifact_invalid")
            self.assertFalse(out_artifact.exists())


class SyntheticReportTests(unittest.TestCase):
    """Real public synthetic Git A/B + dirty/future-C end-to-end and validator tests."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.xref = find_clean_xref()
        cls.baseline_probe = find_probe("baseline")
        cls.candidate_probe = find_probe("candidate")
        cls.temp_root = Path(tempfile.mkdtemp(prefix="openxref-177-test-"))
        cls.addClassCleanup(shutil.rmtree, cls.temp_root, ignore_errors=True)
        cls.report_path = cls.temp_root / "synthetic-report.json"
        cls.private_path = cls.temp_root / "synthetic-private.json"
        cls.report_path_2 = cls.temp_root / "synthetic-report-2.json"
        completed = run_cli(
            "--fixture",
            "synthetic",
            "--baseline-binary",
            str(cls.xref),
            "--candidate-binary",
            str(cls.xref),
            "--baseline-probe",
            str(cls.baseline_probe),
            "--candidate-probe",
            str(cls.candidate_probe),
            "--synthetic-size",
            "12",
            "--out",
            str(cls.report_path),
            "--private-out",
            str(cls.private_path),
        )
        if completed.returncode != 0:
            raise AssertionError(
                f"synthetic #177 fixture run failed rc={completed.returncode}: "
                f"stdout={completed.stdout[-3000:]!r} stderr={completed.stderr[-3000:]!r}"
            )
        cls.report = json.loads(cls.report_path.read_text(encoding="utf-8"))
        cls.private = json.loads(cls.private_path.read_text(encoding="utf-8"))

    def test_synthetic_end_to_end_report_verifier_privacy_semantics(self) -> None:
        report = self.report
        B.validate_public_report(report, require_passed=True)
        self.assertEqual(report["schema"], "openxref-android17-line-table-ab-v1")
        self.assertEqual(report["schema_version"], 1)
        self.assertEqual(report["tool"], "tools/bench-android17-line-table-ab.py")
        self.assertEqual(report["tool_sha256"], B.current_tool_sha256())
        self.assertEqual(report["kind"], "public-environment-diagnostic")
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
        self.assertEqual(report["workload"]["http_warmup_passes"], 1)
        self.assertEqual(report["workload"]["http_repeats_per_query_per_side"], 3)
        self.assertEqual(report["workload"]["probe_warmup_runs"], 1)
        self.assertEqual(report["workload"]["probe_repeats_per_probe"], 3)
        self.assertEqual(report["workload"]["probe_timeout_s"], 180)
        self.assertEqual(report["workload"]["measurement_order"], "normal_then_instrumented")
        self.assertEqual(
            report["workload"]["schedule"],
            [["baseline", "candidate"], ["candidate", "baseline"], ["baseline", "candidate"]],
        )
        self.assertEqual(report["baseline"]["probe_schema"], "openxref-search-phase-probe-v2")
        self.assertEqual(report["baseline"]["probe_schema_version"], 2)
        self.assertEqual(report["candidate"]["probe_schema"], "openxref-line-table-probe-v1")
        self.assertEqual(report["candidate"]["probe_schema_version"], 1)
        self.assertFalse(report["baseline"]["provenance_verified"])
        self.assertEqual(len(report["http"]["events"]), 54)
        self.assertEqual(len(report["probe"]["events"]), 54)
        fixture = report["fixture"]
        self.assertEqual(fixture["files"], 12)
        self.assertEqual(fixture["non_ascii_files"], 3)
        self.assertEqual(fixture["seed"], B.DEFAULT_SEED)
        self.assertEqual(fixture["non_ascii_ratio"], B.DEFAULT_NON_ASCII_RATIO)
        manifest_sha, total_bytes, non_ascii = B.B166.fixture_manifest_from_params(
            12, B.DEFAULT_SEED, B.DEFAULT_NON_ASCII_RATIO
        )
        self.assertEqual(fixture["manifest_sha256"], manifest_sha)
        self.assertEqual(fixture["bytes"], total_bytes)
        self.assertEqual(fixture["non_ascii_files"], non_ascii)
        for key in B.SYNTHETIC_FIXTURE_KEYS:
            if key not in ("synthetic_public", "files", "bytes", "non_ascii_files", "seed", "non_ascii_ratio", "manifest_sha256", "git_generations"):
                self.assertTrue(fixture[key], key)
        self.assertEqual(fixture["git_generations"], 2)
        # Ordered events follow groups -> AB/BA/AB side -> query_order -> repeat.
        for section_name in ("http", "probe"):
            events = report[section_name]["events"]
            cursor = 0
            for group in range(3):
                for side in B.SCHEDULE[group]:
                    for cls, slot in B.QUERY_ORDER:
                        for repeat in range(3):
                            event = events[cursor]
                            self.assertEqual(event["sequence"], cursor)
                            self.assertEqual((event["group"], event["side"], event["class"], event["slot"], event["repeat"]), (group, side, cls, slot, repeat))
                            cursor += 1
            self.assertEqual(cursor, 54)
        for event in report["probe"]["events"]:
            self.assertTrue(event["oracle_ok"])
            self.assertTrue(event["normal_instrumented_parity_ok"])
            self.assertTrue(event["parity_ok"])
            self.assertEqual(event["phase_sum_ns"], sum(event["phase_ns"].values()))
            self.assertEqual(event["residual_ns"], event["wall_ns"] - event["phase_sum_ns"])
            self.assertLessEqual(event["phase_sum_ns"], event["wall_ns"] + B.phase_tolerance_ns(event["wall_ns"]))
            if event["side"] == "baseline":
                self.assertEqual(event["line_table_work"]["source"], B.LEGACY_LINE_TABLE_SOURCE)
                self.assertEqual(event["line_table_work"]["line_table_builds"], event["counts"]["content_read_files"])
            else:
                self.assertEqual(event["line_table_work"]["source"], B.ACTUAL_LINE_TABLE_SOURCE)
                self.assertEqual(event["line_table_work"]["line_table_builds"], event["counts"]["files_matched"])
        # Normal/zero-hit/post-limit semantics and line-table work reductions.
        probe_b0 = next(e for e in report["probe"]["events"] if e["side"] == "baseline" and e["class"] == "search_unique" and e["slot"] == 0)
        probe_c0 = next(e for e in report["probe"]["events"] if e["side"] == "candidate" and e["class"] == "search_unique" and e["slot"] == 0)
        probe_b1 = next(e for e in report["probe"]["events"] if e["side"] == "baseline" and e["class"] == "search_unique" and e["slot"] == 1)
        probe_c1 = next(e for e in report["probe"]["events"] if e["side"] == "candidate" and e["class"] == "search_unique" and e["slot"] == 1)
        probe_bn = next(e for e in report["probe"]["events"] if e["side"] == "baseline" and e["class"] == "search_no_hit")
        probe_cn = next(e for e in report["probe"]["events"] if e["side"] == "candidate" and e["class"] == "search_no_hit")
        self.assertEqual(probe_c0["counts"]["files_matched"], 1)
        self.assertEqual(probe_c0["line_table_work"]["line_table_builds"], 1)
        self.assertGreater(probe_b0["line_table_work"]["line_table_builds"], 1)
        self.assertTrue(probe_c1["outcome"]["truncated"])
        self.assertFalse(probe_c1["outcome"]["complete"])
        self.assertEqual(probe_c1["counts"]["files_matched"], 1)
        self.assertEqual(probe_c1["line_table_work"]["line_table_builds"], 1)
        self.assertGreater(probe_b1["line_table_work"]["line_table_builds"], 1)
        self.assertEqual(probe_cn["counts"]["files_matched"], 0)
        self.assertEqual(probe_cn["line_table_work"]["line_table_builds"], 0)
        self.assertGreater(probe_bn["line_table_work"]["line_table_builds"], 0)
        http_c1 = next(e for e in report["http"]["events"] if e["side"] == "candidate" and e["class"] == "search_unique" and e["slot"] == 1)
        http_b1 = next(e for e in report["http"]["events"] if e["side"] == "baseline" and e["class"] == "search_unique" and e["slot"] == 1)
        self.assertEqual(http_c1["outcome"], "partial")
        self.assertIs(http_c1["complete"], False)
        self.assertIs(http_c1["truncated"], True)
        self.assertEqual(http_c1["result_count"], 1)
        self.assertEqual(http_c1["counts"], http_b1["counts"])
        # Recompute derived summary/comparison/ratio/delta/observer/verdict.
        self.assertEqual(report["http"]["summary"], B.build_http_summary(report["http"]["events"]))
        self.assertEqual(report["probe"]["summary"], B.build_probe_summary(report["probe"]["events"]))
        probe_unique = report["probe"]["summary"]["comparison"]["search_unique"]
        self.assertEqual(probe_unique["line_table_builds"]["baseline_source"], B.LEGACY_LINE_TABLE_SOURCE)
        self.assertEqual(probe_unique["line_table_builds"]["candidate_source"], B.ACTUAL_LINE_TABLE_SOURCE)
        self.assertLess(probe_unique["line_table_builds"]["candidate_sum"], probe_unique["line_table_builds"]["baseline_sum"])
        observer = report["probe"]["summary"]["baseline"]["search_unique"]["observer_overhead"]
        normal_p50 = report["probe"]["summary"]["baseline"]["search_unique"]["normal_wall_ns"]["p50"]
        observed_p50 = report["probe"]["summary"]["baseline"]["search_unique"]["wall_ns"]["p50"]
        self.assertEqual(observer["normal_p50_ns"], normal_p50)
        self.assertEqual(observer["instrumented_p50_ns"], observed_p50)
        self.assertEqual(observer["delta_p50_ns"], observed_p50 - normal_p50)
        self.assertEqual(observer["ratio_p50"], B._ratio(observed_p50, normal_p50))
        self.assertTrue(report["verdict"]["measurement_valid"])
        self.assertTrue(report["verdict"]["line_table_work_reduced"])
        self.assertTrue(report["verdict"]["line_table_work_reduced_by_class"]["search_no_hit"])
        self.assertTrue(report["verdict"]["line_table_work_reduced_by_class"]["search_unique"])
        self.assertIn(report["verdict"]["conclusion"], B.CONCLUSIONS)
        for key in B.CONTROL_KEYS:
            self.assertTrue(report["controls"][key], key)
        self.assertTrue(report["redaction"]["self_check_ok"])
        self.assertGreaterEqual(report["redaction"]["private_markers_checked"], 1)
        self.assertEqual(report["limitations"], B.PUBLIC_LIMITATIONS)
        self.assertEqual(report["fixture"]["post_limit_semantics_ok"], True)

        # Privacy boundary: no private pin/query/path/source/response keys in public JSON.
        public_text = json.dumps(report, ensure_ascii=True, sort_keys=True)
        private = self.private
        self.assertEqual(private["schema"], "openxref-android17-line-table-ab-private-evidence-v1")
        self.assertEqual(len(private["probe"]["invocations"]), 18)
        self.assertEqual(len(private["http"]["events"]), 54)
        self.assertEqual(len(private["probe"]["events"]), 54)
        self.assertEqual(len(private["queries"]), 3)
        self.assertTrue(private["pin"])
        self.assertTrue(private["pin_b"])
        for marker in [
            private["pin"],
            private["pin_b"],
            private["wrong_pin"],
            str(self.temp_root),
            str(self.xref.resolve()),
            str(self.baseline_probe.resolve()),
            str(self.candidate_probe.resolve()),
            "zqx166uniquemarker",
            "ZQX166UNIQUEMARKER",
            "no_such_177token",
            "DIRTY177MARKER",
            "FUTURE177MARKER",
            "GENB177MARKER",
            "GENBONLY177MARKER",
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
        self.assertTrue(private["wrong_pin_control"]["probe_rejected"])
        self.assertTrue(private["wrong_pin_control"]["cross_generation_409"])
        self.assertTrue(private["fixture"]["dirty_c_present"])
        self.assertTrue(private["fixture"]["dirty_c_invisible"])
        first_inv = private["probe"]["invocations"][0]
        parsed_raw = json.loads(first_inv["raw_stdout"])
        self.assertIn(parsed_raw["schema"], ("openxref-search-phase-probe-v2", "openxref-line-table-probe-v1"))
        self.assertIn("hits", parsed_raw)
        self.assertIn("query", parsed_raw)
        self.assertTrue(private["queries"][0]["oracle"]["hits"])
        if os.name != "nt":
            self.assertEqual(stat.S_IMODE(self.private_path.stat().st_mode), 0o600)
            self.assertEqual(stat.S_IMODE(self.report_path.stat().st_mode), 0o644)

        # Offline verifier and explicit identity digest binding.
        verify = run_cli("--verify-report", str(self.report_path))
        self.assertEqual(verify.returncode, 0, verify.stdout + verify.stderr)
        payload = json.loads(verify.stdout)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["fixture_kind"], "public_synthetic_git_ab")
        self.assertEqual(payload["http_events"], 54)
        self.assertEqual(payload["probe_events"], 54)
        verify = run_cli(
            "--verify-report",
            str(self.report_path),
            "--expect-baseline-sha256",
            report["baseline"]["binary_sha256"],
            "--expect-candidate-sha256",
            report["candidate"]["binary_sha256"],
            "--expect-baseline-probe-sha256",
            report["baseline"]["probe_binary_sha256"],
            "--expect-candidate-probe-sha256",
            report["candidate"]["probe_binary_sha256"],
        )
        self.assertEqual(verify.returncode, 0, verify.stdout + verify.stderr)
        verify = run_cli(
            "--verify-report",
            str(self.report_path),
            "--expect-baseline-probe-sha256",
            "0" * 64,
        )
        self.assertEqual(verify.returncode, 2)
        self.assertEqual(json.loads(verify.stdout)["error"]["code"], "report_consistency_violation")

    def test_resource_blocker_missing_probe_and_typed_no_output(self) -> None:
        out = self.temp_root / "resource-blocked-177.json"
        priv = self.temp_root / "resource-blocked-177-private.json"
        args = B.parse_args(
            [
                "--fixture",
                "synthetic",
                "--baseline-binary",
                str(self.xref),
                "--candidate-binary",
                str(self.xref),
                "--baseline-probe",
                str(self.baseline_probe),
                "--candidate-probe",
                str(self.candidate_probe),
                "--synthetic-size",
                "6",
                "--out",
                str(out),
                "--private-out",
                str(priv),
            ]
        )
        with mock.patch.object(B.B164, "resource_preflight", return_value={"ok": False}):
            with self.assertRaises(B.BenchError) as ctx:
                B.run_benchmark(args)
        self.assertEqual(ctx.exception.code, "resource_blocker")
        self.assertFalse(out.exists())
        self.assertFalse(priv.exists())
        out2 = self.temp_root / "missing-probe-177.json"
        completed = run_cli(
            "--fixture",
            "synthetic",
            "--baseline-binary",
            str(self.xref),
            "--candidate-binary",
            str(self.xref),
            "--baseline-probe",
            str(self.temp_root / "missing-baseline-probe"),
            "--candidate-probe",
            str(self.candidate_probe),
            "--out",
            str(out2),
        )
        self.assertEqual(completed.returncode, 2)
        self.assertEqual(json.loads(completed.stdout)["error"]["code"], "binary_not_found")
        self.assertFalse(out2.exists())

    def test_probe_payload_schema_work_and_tamper_controls(self) -> None:
        report = self.report
        private = self.private
        pin = private["pin"]
        invocations = private["probe"]["invocations"]

        def find_inv(side: str, cls: str, slot: int):
            return next(
                inv
                for inv in invocations
                if inv["side"] == side and inv["class"] == cls and inv["slot"] == slot and inv["group"] == 0
            )

        base_inv = find_inv("baseline", "search_unique", 0)
        cand_inv = find_inv("candidate", "search_unique", 0)
        base_payload = json.loads(base_inv["raw_stdout"])
        cand_payload = json.loads(cand_inv["raw_stdout"])
        base_tool = {
            "version": report["baseline"]["version"],
            "commit": report["baseline"]["code_commit"],
            "dirty": "false",
            "index_format": 22,
        }
        cand_tool = {
            "version": report["candidate"]["version"],
            "commit": report["candidate"]["code_commit"],
            "dirty": "false",
            "index_format": 22,
        }
        obs_b, meta_b = B.validate_probe_payload(
            base_payload,
            side="baseline",
            probe_sha256=report["baseline"]["probe_binary_sha256"],
            snapshot=pin,
            query=base_inv["query"],
            limit=base_inv["limit"],
            repeats=3,
            warmup=1,
            expected_tool=base_tool,
        )
        self.assertEqual(meta_b["line_table_work"]["source"], B.LEGACY_LINE_TABLE_SOURCE)
        self.assertEqual(meta_b["line_table_work"]["line_table_builds"], meta_b["counts"]["content_read_files"])
        obs_c, meta_c = B.validate_probe_payload(
            cand_payload,
            side="candidate",
            probe_sha256=report["candidate"]["probe_binary_sha256"],
            snapshot=pin,
            query=cand_inv["query"],
            limit=cand_inv["limit"],
            repeats=3,
            warmup=1,
            expected_tool=cand_tool,
        )
        self.assertEqual(meta_c["line_table_work"]["source"], B.ACTUAL_LINE_TABLE_SOURCE)
        self.assertEqual(meta_c["line_table_work"]["line_table_builds"], meta_c["counts"]["files_matched"])
        self.assertEqual(meta_c["line_table_work"]["line_table_builds"], 1)

        def validate_bad(label: str, payload: dict, *, side: str = "baseline", code: str | None = None, **kwargs) -> None:
            inv = base_inv if side == "baseline" else cand_inv
            tool = base_tool if side == "baseline" else cand_tool
            sha = report[side]["probe_binary_sha256"]
            with self.assertRaises(B.BenchError, msg=label) as ctx:
                B.validate_probe_payload(
                    payload,
                    side=side,
                    probe_sha256=kwargs.pop("probe_sha256", sha),
                    snapshot=kwargs.pop("snapshot", pin),
                    query=kwargs.pop("query", inv["query"]),
                    limit=kwargs.pop("limit", inv["limit"]),
                    repeats=kwargs.pop("repeats", 3),
                    warmup=kwargs.pop("warmup", 1),
                    expected_tool=kwargs.pop("expected_tool", tool),
                )
            if code is not None:
                self.assertEqual(ctx.exception.code, code, label)

        bad = copy.deepcopy(base_payload)
        bad["line_table_work"] = {"line_table_builds": 1}
        validate_bad("baseline extra line_table_work", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(cand_payload)
        bad.pop("snapshot_load_ns")
        validate_bad("candidate missing snapshot_load_ns", bad, side="candidate", code="probe_identity_mismatch")
        bad = copy.deepcopy(cand_payload)
        bad["line_table_work"]["line_table_builds"] += 1
        validate_bad("candidate top builds mismatch", bad, side="candidate", code="probe_failed")
        bad = copy.deepcopy(cand_payload)
        bad["runs"][1]["line_table_work"]["line_table_builds"] += 1
        validate_bad("candidate run builds mismatch", bad, side="candidate", code="probe_failed")
        bad = copy.deepcopy(cand_payload)
        bad["runs"][0]["line_table_work"]["line_table_builds"] = 0
        validate_bad("candidate run work non-deterministic", bad, side="candidate", code="probe_failed")
        bad = copy.deepcopy(base_payload)
        bad["counts"]["scanned_files"] = bad["counts"]["candidate_files"] + 1
        validate_bad("scanned exceeds candidate", bad, code="probe_failed")
        bad = copy.deepcopy(base_payload)
        bad["outcome"]["degraded"] = True
        validate_bad("degraded true", bad, code="probe_failed")
        bad = copy.deepcopy(base_payload)
        bad["runs"][0]["phase_ns"]["content_read_ns"] = bad["runs"][0]["wall_ns"] * 2 + 10**9
        validate_bad("phase sum over wall", bad, code="probe_failed")
        bad = copy.deepcopy(base_payload)
        bad["runs"][0]["wall_ns"] = -1
        validate_bad("negative wall", bad, code="probe_failed")
        bad = copy.deepcopy(base_payload)
        bad["hits_sha256"] = "0" * 64
        validate_bad("hits digest", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(base_payload)
        bad["tool"]["dirty"] = "true"
        validate_bad("tool dirty", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(base_payload)
        bad["tool"]["commit"] = "0" * 40
        validate_bad("tool commit", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(base_payload)
        bad["schema"] = B.CANDIDATE_PROBE_SCHEMA
        validate_bad("schema swapped", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(base_payload)
        bad["probe_binary_sha256"] = "0" * 64
        validate_bad("probe sha mismatch", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(base_payload)
        bad["snapshot_id"] = "wrong"
        validate_bad("snapshot echo", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(base_payload)
        bad["limit"] += 1
        validate_bad("limit echo", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(base_payload)
        bad["warmup"] = 2
        validate_bad("warmup echo", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(base_payload)
        bad["repeats"] = 2
        bad["runs"] = bad["runs"][:2]
        validate_bad("repeats echo", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(base_payload)
        bad["measurement_order"] = "instrumented_then_normal"
        validate_bad("measurement order", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(base_payload)
        bad["runs"][0]["run"] = 1
        validate_bad("run order", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(base_payload)
        bad["runs"][0]["counts"]["files_matched"] = 2
        validate_bad("run vs top counts", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(base_payload)
        bad["outcome"]["hits_returned"] = 99
        validate_bad("hits count mismatch", bad, code="probe_failed")
        bad = copy.deepcopy(base_payload)
        bad["extra"] = 1
        validate_bad("extra top key", bad, code="probe_identity_mismatch")
        bad = copy.deepcopy(cand_payload)
        bad["snapshot_load_ns"] = -1
        validate_bad("negative snapshot_load_ns", bad, side="candidate", code="probe_failed")
        bad = copy.deepcopy(cand_payload)
        bad["runs"][0]["line_table_work"]["extra"] = 1
        validate_bad("extra run work key", bad, side="candidate", code="probe_failed")
        validate_bad("wrong expected tool", copy.deepcopy(base_payload), expected_tool={**base_tool, "commit": "1" * 40}, code="probe_identity_mismatch")
        self.assertTrue(obs_b["runs"])
        self.assertTrue(obs_c["runs"])

    def test_validator_tampering_allowlist_privacy_ratio_and_forgery(self) -> None:
        base = self.report
        B.validate_public_report(base, require_passed=True)
        mutations = []

        def add(label: str, fn) -> None:
            mutations.append((label, fn))

        add("schema", lambda r: r.update({"schema": "wrong"}))
        add("version", lambda r: r.update({"schema_version": 2}))
        add("tool", lambda r: r.update({"tool": "tools/other.py"}))
        add("tool_sha_zero", lambda r: r.update({"tool_sha256": "0" * 64}))
        add("kind", lambda r: r.update({"kind": "wrong"}))
        add("status failed", lambda r: r.update({"status": "failed"}))
        add("top extra key", lambda r: r.update({"extra": 1}))
        add("forbidden query key", lambda r: r.update({"query": "x"}))
        add("fixture extra key", lambda r: r["fixture"].update({"extra": 1}))
        add("fixture false flag", lambda r: r["fixture"].update({"dirty_c_invisible": False}))
        add("fixture seed", lambda r: r["fixture"].update({"seed": 1}))
        add("fixture ratio", lambda r: r["fixture"].update({"non_ascii_ratio": 0.5}))
        add("fixture manifest", lambda r: r["fixture"].update({"manifest_sha256": "0" * 64}))
        add("fixture files out of range", lambda r: r["fixture"].update({"files": 2}))
        add("identity commit", lambda r: r["baseline"].update({"code_commit": "not-a-sha"}))
        add("identity sha", lambda r: r["baseline"].update({"binary_sha256": "z" * 64}))
        add("identity probe sha", lambda r: r["candidate"].update({"probe_binary_sha256": "z" * 64}))
        add("identity dirty", lambda r: r["baseline"].update({"dirty": "true"}))
        add("identity format", lambda r: r["baseline"].update({"index_format": 21}))
        add("identity version", lambda r: r["baseline"].update({"version": "x"}))
        add("identity probe schema", lambda r: r["baseline"].update({"probe_schema": B.CANDIDATE_PROBE_SCHEMA}))
        add("identity probe schema version", lambda r: r["candidate"].update({"probe_schema_version": 2}))
        add("identity musl implies static", lambda r: r["baseline"].update({"musl_release": True}))
        add("synthetic provenance true", lambda r: r["baseline"].update({"provenance_verified": True}))
        add("environment os", lambda r: r["environment"].update({"os_family": "Plan9"}))
        add("environment cpu", lambda r: r["environment"].update({"cpu_logical": 0}))
        add("environment python", lambda r: r["environment"].update({"python": "bad"}))
        add("workload label", lambda r: r["workload"].update({"public_workload_id": "other"}))
        add("workload pin alias", lambda r: r["workload"].update({"pin_alias": "other"}))
        add("workload mounts", lambda r: r["workload"].update({"mount_aliases": ["x"]}))
        add("workload classes", lambda r: r["workload"].update({"selected_classes": ["search_unique"]}))
        add("workload counts", lambda r: r["workload"]["class_counts"].update({"search_no_hit": 2}))
        add("workload query order", lambda r: r["workload"].update({"query_order": list(reversed(r["workload"]["query_order"]))}))
        add("workload groups", lambda r: r["workload"].update({"groups": 4}))
        add("workload http warmup", lambda r: r["workload"].update({"http_warmup_passes": 2}))
        add("workload http repeats", lambda r: r["workload"].update({"http_repeats_per_query_per_side": 4}))
        add("workload probe warmup", lambda r: r["workload"].update({"probe_warmup_runs": 2}))
        add("workload probe repeats", lambda r: r["workload"].update({"probe_repeats_per_probe": 4}))
        add("workload schedule", lambda r: r["workload"].update({"schedule": [["baseline", "candidate"]] * 3}))
        add("workload measurement order", lambda r: r["workload"].update({"measurement_order": "x"}))
        add("workload timeout", lambda r: r["workload"].update({"http_timeout_s": 0.0}))
        add("workload probe timeout", lambda r: r["workload"].update({"probe_timeout_s": 1}))
        add("workload mixed", lambda r: r["workload"].update({"mixed_heavy_included": True}))
        add("http count", lambda r: r["http"]["events"].pop())
        add("http extra event key", lambda r: r["http"]["events"][0].update({"extra": 1}))
        add("http sequence", lambda r: r["http"]["events"][0].update({"sequence": 1}))
        add("http side order", lambda r: r["http"]["events"][0].update({"side": "candidate"}))
        add("http slot", lambda r: r["http"]["events"][0].update({"slot": 1}))
        add("http repeat", lambda r: r["http"]["events"][0].update({"repeat": 1}))
        add("http wall negative", lambda r: r["http"]["events"][0].update({"wall_ns": -1}))
        add("http status", lambda r: r["http"]["events"][0].update({"http_status": 500}))
        add("http body", lambda r: r["http"]["events"][0].update({"body_bytes": -1}))
        add("http outcome", lambda r: r["http"]["events"][0].update({"outcome": "busy"}))
        add("http complete null", lambda r: r["http"]["events"][0].update({"complete": None}))
        add("http result count", lambda r: r["http"]["events"][0].update({"result_count": 2}))
        add("http counts", lambda r: r["http"]["events"][0]["counts"].update({"candidate_files": 999}))
        add("http oracle false", lambda r: r["http"]["events"][0].update({"oracle_ok": False}))
        add("http parity false", lambda r: r["http"]["events"][0].update({"parity_ok": False}))
        add("http summary extra", lambda r: r["http"]["summary"].update({"extra": 1}))
        add("http summary ratio", lambda r: r["http"]["summary"]["comparison"]["search_unique"].update({"ratio_p50": 0.00001}))
        add("http summary delta", lambda r: r["http"]["summary"]["comparison"]["search_unique"].update({"delta_p50": 1}))
        add("http summary p50", lambda r: r["http"]["summary"]["baseline"]["search_unique"]["wall_ns"].update({"p50": 1}))
        add("http summary p95", lambda r: r["http"]["summary"]["candidate"]["search_no_hit"]["wall_ns"].update({"p95": 1}))
        add("http summary outcome count", lambda r: r["http"]["summary"]["baseline"]["search_unique"]["outcomes"].update({"success": 99}))
        add("http summary body total", lambda r: r["http"]["summary"]["baseline"]["search_unique"].update({"total_body_bytes": 1}))
        add("http summary pair delta", lambda r: r["http"]["summary"]["pair_deltas"]["search_unique"]["wall_ns"].update({"median_delta_ns": 1}))
        add("http summary group delta", lambda r: r["http"]["summary"]["pair_deltas"]["search_no_hit"]["by_group"]["0"]["wall_ns"].update({"min_delta_ns": 1}))
        add("http summary parity", lambda r: r["http"]["summary"]["parity"].update({"all_classes_parity_ok": False}))
        add("http summary by_group", lambda r: r["http"]["summary"]["by_group"]["0"]["baseline"]["search_unique"]["wall_ns"].update({"p50": 1}))
        add("probe count", lambda r: r["probe"]["events"].pop())
        add("probe extra event key", lambda r: r["probe"]["events"][0].update({"extra": 1}))
        add("probe sequence", lambda r: r["probe"]["events"][0].update({"sequence": 1}))
        add("probe side order", lambda r: r["probe"]["events"][0].update({"side": "candidate"}))
        add("probe wall negative", lambda r: r["probe"]["events"][0].update({"wall_ns": -1}))
        add("probe normal wall negative", lambda r: r["probe"]["events"][0].update({"normal_wall_ns": -1}))
        add("probe phase sum mismatch", lambda r: r["probe"]["events"][0].update({"phase_sum_ns": r["probe"]["events"][0]["phase_sum_ns"] + 1}))
        add("probe residual mismatch", lambda r: r["probe"]["events"][0].update({"residual_ns": r["probe"]["events"][0]["residual_ns"] + 1}))
        add("probe phase tolerance", lambda r: r["probe"]["events"][0]["phase_ns"].update({"content_read_ns": r["probe"]["events"][0]["wall_ns"] * 2 + 10**9}))
        add("probe counts negative", lambda r: r["probe"]["events"][0]["counts"].update({"candidate_files": -1}))
        add("probe scanned exceeds candidate", lambda r: r["probe"]["events"][0]["counts"].update({"scanned_files": 999}))
        add("probe outcome mismatch", lambda r: r["probe"]["events"][0].update({"complete": False}))
        add("probe degraded", lambda r: r["probe"]["events"][0]["outcome"].update({"degraded": True}))
        add("probe line source", lambda r: r["probe"]["events"][0]["line_table_work"].update({"source": B.ACTUAL_LINE_TABLE_SOURCE}))
        add("probe baseline builds", lambda r: r["probe"]["events"][0]["line_table_work"].update({"line_table_builds": r["probe"]["events"][0]["line_table_work"]["line_table_builds"] + 1}))
        cand_idx = next(i for i, e in enumerate(base["probe"]["events"]) if e["side"] == "candidate")
        add("probe candidate builds", lambda r, ci=cand_idx: r["probe"]["events"][ci]["line_table_work"].update({"line_table_builds": r["probe"]["events"][ci]["line_table_work"]["line_table_builds"] + 1}))
        add("probe oracle false", lambda r: r["probe"]["events"][0].update({"oracle_ok": False}))
        add("probe normal parity false", lambda r: r["probe"]["events"][0].update({"normal_instrumented_parity_ok": False}))
        add("probe parity false", lambda r: r["probe"]["events"][0].update({"parity_ok": False}))
        add("probe summary extra", lambda r: r["probe"]["summary"].update({"extra": 1}))
        add("probe summary phase p50", lambda r: r["probe"]["summary"]["baseline"]["search_unique"]["phase_ns"]["content_read_ns"].update({"p50": 1}))
        add("probe summary wall p50", lambda r: r["probe"]["summary"]["candidate"]["search_no_hit"]["wall_ns"].update({"p50": 1}))
        add("probe observer ratio", lambda r: r["probe"]["summary"]["baseline"]["search_unique"]["observer_overhead"].update({"ratio_p50": 0.123}))
        add("probe observer delta", lambda r: r["probe"]["summary"]["baseline"]["search_unique"]["observer_overhead"].update({"delta_p50_ns": 1}))
        add("probe line compare ratio", lambda r: r["probe"]["summary"]["comparison"]["search_unique"]["line_table_builds"].update({"ratio_p50": 0.00001}))
        add("probe line compare sum ratio", lambda r: r["probe"]["summary"]["comparison"]["search_unique"]["line_table_builds"].update({"ratio_sum": 0.00001}))
        add("probe line compare sum", lambda r: r["probe"]["summary"]["comparison"]["search_unique"]["line_table_builds"].update({"candidate_sum": 1}))
        add("probe phase compare ratio", lambda r: r["probe"]["summary"]["comparison"]["search_unique"]["phase_ns"]["hit_collect_ns"].update({"ratio_p50": 0.1}))
        add("probe pair delta", lambda r: r["probe"]["summary"]["pair_deltas"]["search_unique"]["metrics"]["line_table_builds"].update({"median_delta_ns": 1}))
        add("probe group pair delta", lambda r: r["probe"]["summary"]["pair_deltas"]["search_no_hit"]["by_group"]["0"]["metrics"]["wall_ns"].update({"max_delta_ns": 1}))
        add("probe summary line source", lambda r: r["probe"]["summary"]["baseline"]["search_unique"]["line_table_work"].update({"source": B.ACTUAL_LINE_TABLE_SOURCE}))
        add("controls missing", lambda r: r["controls"].pop("oracle_all_ok"))
        add("controls false", lambda r: r["controls"].update({"wrong_pin_rejected": False}))
        add("controls binary", lambda r: r["controls"].update({"binary_identity_ok": False}))
        add("redaction false", lambda r: r["redaction"].update({"self_check_ok": False}))
        add("redaction markers", lambda r: r["redaction"].update({"private_markers_checked": 0}))
        add("limitations", lambda r: r["limitations"].append("extra"))
        add("verdict extra", lambda r: r["verdict"].update({"extra": 1}))
        add("verdict measurement", lambda r: r["verdict"].update({"measurement_valid": False}))
        add("verdict p50 flag", lambda r: r["verdict"].update({"http_search_unique_p50_improved": not r["verdict"]["http_search_unique_p50_improved"]}))
        add("verdict work flag", lambda r: r["verdict"]["line_table_work_reduced_by_class"].update({"search_no_hit": False}))
        add("verdict conclusion", lambda r: r["verdict"].update({"conclusion": "measurement_invalid"}))
        for label, mutate in mutations:
            bad = copy.deepcopy(base)
            mutate(bad)
            expect_reject(bad, label)

        # Symmetric event forgery with all derived summaries/controls/verdict
        # recomputed must still fail independent raw Git oracle constraints.
        sym = copy.deepcopy(base)
        for e in sym["http"]["events"]:
            if e["class"] == "search_unique" and e["slot"] == 0:
                e["counts"]["candidate_files"] = 999
                e["counts"]["scanned_files"] = 999
        rederive_synthetic(sym)
        expect_reject(sym, "symmetric HTTP counts forgery")
        sym = copy.deepcopy(base)
        for e in sym["http"]["events"]:
            if e["class"] == "search_unique" and e["slot"] == 1:
                e["outcome"] = "success"
                e["complete"] = True
                e["truncated"] = False
        rederive_synthetic(sym)
        expect_reject(sym, "symmetric HTTP outcome forgery")
        sym = copy.deepcopy(base)
        for e in sym["probe"]["events"]:
            if e["class"] == "search_unique" and e["slot"] == 1:
                e["outcome"]["truncated"] = False
                e["outcome"]["complete"] = True
                e["counts"]["truncated"] = False
        rederive_synthetic(sym)
        expect_reject(sym, "symmetric probe outcome forgery")
        sym = copy.deepcopy(base)
        for e in sym["probe"]["events"]:
            if e["class"] == "search_no_hit" and e["side"] == "candidate":
                e["counts"]["files_matched"] = 1
                e["line_table_work"]["line_table_builds"] = 1
        rederive_synthetic(sym)
        expect_reject(sym, "symmetric probe no-hit build forgery")
        sym = copy.deepcopy(base)
        for e in sym["probe"]["events"]:
            if e["class"] == "search_unique" and e["slot"] == 0:
                e["counts"]["content_read_bytes"] += 1
        rederive_synthetic(sym)
        expect_reject(sym, "symmetric probe counts forgery")
        # Tampered copy on disk is rejected by CLI verifier.
        bad = copy.deepcopy(base)
        bad["http"]["summary"]["comparison"]["search_unique"]["ratio_p50"] = 0.00001
        bad_path = self.temp_root / "tampered-report.json"
        bad_path.write_text(json.dumps(bad, ensure_ascii=True, indent=2) + "\n", encoding="utf-8")
        verify = run_cli("--verify-report", str(bad_path))
        self.assertEqual(verify.returncode, 2)
        self.assertEqual(json.loads(verify.stdout)["error"]["code"], "report_consistency_violation")
        # Original report remains valid.
        B.validate_public_report(base, require_passed=True)

    def test_authorized_validator_reference_identity_scale_and_ratio_controls(self) -> None:
        refs = B.load_reference_169_counts(str(B.FROZEN_REFERENCE_169_PATH))
        probe_refs = B.load_reference_171_counts(B.FROZEN_REFERENCE_171_PATH)
        report = copy.deepcopy(self.report)
        report["fixture_kind"] = "authorized_existing_fixed_snapshot"
        report.pop("fixture")
        report["artifact"] = {
            "reused_existing_immutable_artifact": True,
            "index_rebuilt": False,
            "capture_performed": False,
            "read_only_reader_started": True,
            "probe_immutable_read_only": True,
            "reader_used_temporary_copy": True,
            "reader_copies_independent": True,
            "reader_copies_realpath_distinct": True,
            "reader_no_shared_hardlinks": True,
            "reader_matches_source_artifact": True,
            "artifact_identity_unchanged": True,
            "full_tree_fingerprint_unchanged": True,
            "no_wal_or_current_changed": True,
            "reader_operational_sidecars_only": True,
            "stats_identity_bound": True,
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
        for side, commit in (("baseline", B.BASELINE_COMMIT), ("candidate", B.CANDIDATE_COMMIT)):
            report[side]["code_commit"] = commit
            report[side]["version"] = B.AUTHORIZED_VERSION
            report[side]["static_elf"] = True
            report[side]["musl_release"] = True
            report[side]["probe_static_elf"] = True
            report[side]["probe_musl_release"] = True
            report[side]["provenance_verified"] = True
        report["workload"]["public_workload_id"] = "musl-146-fixed-3mount-mixed-v1"
        report["workload"]["pin_alias"] = "pin-current"
        report["workload"]["mount_aliases"] = ["repo-a", "repo-b", "repo-c"]
        for e in report["http"]["events"]:
            ref = refs[(e["side"], e["class"], e["slot"])]
            e["outcome"] = "success"
            e["complete"] = True
            e["truncated"] = False
            e["result_count"] = ref["result_count"]
            e["body_bytes"] = ref["body_bytes"]
            e["counts"] = {
                "candidate_files": ref["candidate_files"],
                "scanned_files": ref["scanned_files"],
                "full_scan": ref["full_scan"],
            }
            e["oracle_ok"] = True
            e["parity_ok"] = True
        for e in report["probe"]["events"]:
            ref = refs[(e["side"], e["class"], e["slot"])]
            probe_ref = probe_refs[(e["class"], e["slot"])]
            matched = 1 if e["class"] == "search_unique" else 0
            e["counts"] = copy.deepcopy(probe_ref["counts"])
            e["outcome"] = copy.deepcopy(probe_ref["outcome"])
            if e["side"] == "baseline":
                e["line_table_work"] = {
                    "line_table_builds": ref["scanned_files"],
                    "source": B.LEGACY_LINE_TABLE_SOURCE,
                }
            else:
                e["line_table_work"] = {
                    "line_table_builds": matched,
                    "source": B.ACTUAL_LINE_TABLE_SOURCE,
                }
            e["oracle_ok"] = True
            e["normal_instrumented_parity_ok"] = True
            e["parity_ok"] = True
        report["http"]["summary"] = B.build_http_summary(report["http"]["events"])
        report["probe"]["summary"] = B.build_probe_summary(report["probe"]["events"])
        controls = report["controls"]
        controls["oracle_all_ok"] = True
        controls["result_parity_ok"] = True
        controls["line_table_work_verified"] = B._line_table_work_verified(report["probe"]["events"])
        self.assertTrue(controls["line_table_work_verified"])
        report["verdict"] = B.build_verdict(
            fixture_kind="authorized_existing_fixed_snapshot",
            baseline=report["baseline"],
            candidate=report["candidate"],
            http_summary=report["http"]["summary"],
            probe_summary=report["probe"]["summary"],
            http_events=report["http"]["events"],
            probe_events=report["probe"]["events"],
            controls=controls,
            redaction_ok=True,
        )
        report["status"] = "passed" if report["verdict"]["measurement_valid"] else "failed"
        self.assertEqual(report["status"], "passed")
        B.validate_public_report(report, require_passed=True)
        B.validate_public_report(
            report,
            require_passed=True,
            expected_baseline_binary_sha256=report["baseline"]["binary_sha256"],
            expected_candidate_binary_sha256=report["candidate"]["binary_sha256"],
            expected_baseline_probe_sha256=report["baseline"]["probe_binary_sha256"],
            expected_candidate_probe_sha256=report["candidate"]["probe_binary_sha256"],
        )
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_public_report(
                report,
                require_passed=True,
                expected_candidate_probe_sha256="0" * 64,
            )
        self.assertEqual(ctx.exception.code, "report_consistency_violation")

        mutations = []

        def add(label: str, fn) -> None:
            mutations.append((label, fn))

        add("baseline commit", lambda r: r["baseline"].update({"code_commit": "0" * 40}))
        add("candidate commit", lambda r: r["candidate"].update({"code_commit": "1" * 40}))
        add("version", lambda r: r["baseline"].update({"version": "0.2.0"}))
        add("static false", lambda r: r["baseline"].update({"static_elf": False}))
        add("musl false", lambda r: r["baseline"].update({"musl_release": False}))
        add("probe static false", lambda r: r["candidate"].update({"probe_static_elf": False}))
        add("probe musl false", lambda r: r["candidate"].update({"probe_musl_release": False}))
        add("provenance false", lambda r: r["baseline"].update({"provenance_verified": False}))
        add("probe schema baseline", lambda r: r["baseline"].update({"probe_schema": B.CANDIDATE_PROBE_SCHEMA}))
        add("probe schema version", lambda r: r["candidate"].update({"probe_schema_version": 2}))
        add("snapshot files", lambda r: r["snapshot_aggregate"].update({"files": 103032}))
        add("snapshot symbols", lambda r: r["snapshot_aggregate"].update({"symbols": 1}))
        add("snapshot refs", lambda r: r["snapshot_aggregate"].update({"refs": 1}))
        add("snapshot mounts", lambda r: r["snapshot_aggregate"].update({"mounts": 2}))
        add("snapshot extra", lambda r: r["snapshot_aggregate"].update({"extra": 1}))
        add("artifact rebuilt", lambda r: r["artifact"].update({"index_rebuilt": True}))
        add("artifact capture", lambda r: r["artifact"].update({"capture_performed": True}))
        add("artifact missing", lambda r: r["artifact"].pop("probe_immutable_read_only"))
        add("artifact extra", lambda r: r["artifact"].update({"extra": True}))
        add("artifact false", lambda r: r["artifact"].update({"reader_no_shared_hardlinks": False}))
        add("authorized reference extra key", lambda r: r["workload"].update({"selected_classes": ["search_unique"]}))
        add("authorized tool sha", lambda r: r.update({"tool_sha256": "0" * 64}))
        http_first = next(i for i, e in enumerate(report["http"]["events"]) if e["side"] == "candidate" and e["class"] == "search_unique" and e["slot"] == 0)
        add("http ref candidate_files", lambda r, i=http_first: r["http"]["events"][i]["counts"].update({"candidate_files": 8186}))
        add("http ref result_count", lambda r, i=http_first: r["http"]["events"][i].update({"result_count": 2}))
        add("http ref body_bytes", lambda r, i=http_first: r["http"]["events"][i].update({"body_bytes": 472}))
        add("http complete false", lambda r, i=http_first: r["http"]["events"][i].update({"outcome": "partial", "complete": False}))
        add("http truncated true", lambda r, i=http_first: r["http"]["events"][i].update({"truncated": True}))
        add("http full_scan true", lambda r, i=http_first: r["http"]["events"][i]["counts"].update({"full_scan": True}))
        probe_first = next(i for i, e in enumerate(report["probe"]["events"]) if e["side"] == "baseline" and e["class"] == "search_unique" and e["slot"] == 0)
        add("probe read files mismatch", lambda r, i=probe_first: r["probe"]["events"][i]["counts"].update({"content_read_files": 8186}))
        add("probe non_ascii", lambda r, i=probe_first: r["probe"]["events"][i]["counts"].update({"non_ascii_files": 8183}))
        add("probe bytes zero", lambda r, i=probe_first: r["probe"]["events"][i]["counts"].update({"content_read_bytes": 0}))
        add("probe ref bytes mismatch", lambda r, i=probe_first: r["probe"]["events"][i]["counts"].update({"content_read_bytes": 1}))
        add("probe files matched", lambda r, i=probe_first: r["probe"]["events"][i]["counts"].update({"files_matched": 2}))
        add("probe legacy builds", lambda r, i=probe_first: r["probe"]["events"][i]["line_table_work"].update({"line_table_builds": 8186}))
        cand_probe = next(i for i, e in enumerate(report["probe"]["events"]) if e["side"] == "candidate" and e["class"] == "search_unique" and e["slot"] == 0)
        add("probe actual builds", lambda r, i=cand_probe: r["probe"]["events"][i]["line_table_work"].update({"line_table_builds": 2}))
        add("probe outcome truncated", lambda r, i=probe_first: r["probe"]["events"][i]["outcome"].update({"truncated": True, "complete": False}))
        add("probe summary ratio", lambda r: r["probe"]["summary"]["comparison"]["search_unique"]["line_table_builds"].update({"ratio_p50": 0.00001}))
        add("http summary ratio", lambda r: r["http"]["summary"]["comparison"]["search_no_hit"].update({"ratio_p50": 0.00001}))
        add("http summary delta", lambda r: r["http"]["summary"]["comparison"]["search_no_hit"].update({"delta_p50": 1}))
        for label, mutate in mutations:
            bad = copy.deepcopy(report)
            mutate(bad)
            expect_reject(bad, label)

        # Symmetric reference-count forgery with derived fields recomputed.
        sym = copy.deepcopy(report)
        for e in sym["probe"]["events"]:
            if e["class"] == "search_unique" and e["slot"] == 1 and e["side"] == "candidate":
                e["counts"]["candidate_files"] += 1
                e["counts"]["scanned_files"] += 1
                e["counts"]["content_read_files"] += 1
                e["line_table_work"]["line_table_builds"] = e["counts"]["files_matched"]
        ctrl = sym["controls"]
        ctrl["oracle_all_ok"] = True
        ctrl["result_parity_ok"] = True
        ctrl["line_table_work_verified"] = B._line_table_work_verified(sym["probe"]["events"])
        sym["probe"]["summary"] = B.build_probe_summary(sym["probe"]["events"])
        sym["verdict"] = B.build_verdict(
            fixture_kind="authorized_existing_fixed_snapshot",
            baseline=sym["baseline"],
            candidate=sym["candidate"],
            http_summary=sym["http"]["summary"],
            probe_summary=sym["probe"]["summary"],
            http_events=sym["http"]["events"],
            probe_events=sym["probe"]["events"],
            controls=ctrl,
            redaction_ok=True,
        )
        sym["status"] = "passed" if sym["verdict"]["measurement_valid"] else "failed"
        expect_reject(sym, "authorized symmetric reference counts forgery")

        # Symmetric no-hit probe content_read_bytes=1 forgery with recomputed
        # summary + verdict must still be rejected by the frozen #171 binding.
        sym_probe_bytes = copy.deepcopy(report)
        no_hit_probe = [
            e for e in sym_probe_bytes["probe"]["events"] if e["class"] == "search_no_hit"
        ]
        self.assertEqual(len(no_hit_probe), 18)
        for e in no_hit_probe:
            e["counts"]["content_read_bytes"] = 1
        sym_probe_bytes["probe"]["summary"] = B.build_probe_summary(
            sym_probe_bytes["probe"]["events"]
        )
        sym_probe_bytes["verdict"] = B.build_verdict(
            fixture_kind="authorized_existing_fixed_snapshot",
            baseline=sym_probe_bytes["baseline"],
            candidate=sym_probe_bytes["candidate"],
            http_summary=sym_probe_bytes["http"]["summary"],
            probe_summary=sym_probe_bytes["probe"]["summary"],
            http_events=sym_probe_bytes["http"]["events"],
            probe_events=sym_probe_bytes["probe"]["events"],
            controls=sym_probe_bytes["controls"],
            redaction_ok=True,
        )
        sym_probe_bytes["status"] = "passed"
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_public_report(sym_probe_bytes, require_passed=True)
        self.assertEqual(ctx.exception.code, "report_consistency_violation")

        # Symmetric all-54-success HTTP body_bytes=0 forgery with recomputed
        # summary + verdict must still be rejected (positive JSON body bytes +
        # frozen #169 per-slot 473/440/160 binding).
        sym_http_body = copy.deepcopy(report)
        self.assertEqual(len(sym_http_body["http"]["events"]), 54)
        for e in sym_http_body["http"]["events"]:
            e["body_bytes"] = 0
        sym_http_body["http"]["summary"] = B.build_http_summary(
            sym_http_body["http"]["events"]
        )
        sym_http_body["verdict"] = B.build_verdict(
            fixture_kind="authorized_existing_fixed_snapshot",
            baseline=sym_http_body["baseline"],
            candidate=sym_http_body["candidate"],
            http_summary=sym_http_body["http"]["summary"],
            probe_summary=sym_http_body["probe"]["summary"],
            http_events=sym_http_body["http"]["events"],
            probe_events=sym_http_body["probe"]["events"],
            controls=sym_http_body["controls"],
            redaction_ok=True,
        )
        sym_http_body["status"] = "passed"
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_public_report(sym_http_body, require_passed=True)
        self.assertEqual(ctx.exception.code, "report_consistency_violation")

        # Synthetic success events require positive body_bytes too.
        sym_synthetic_body = copy.deepcopy(self.report)
        for e in sym_synthetic_body["http"]["events"]:
            if e["outcome"] in ("success", "partial"):
                e["body_bytes"] = 0
        rederive_synthetic(sym_synthetic_body)
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_public_report(sym_synthetic_body, require_passed=True)
        self.assertEqual(ctx.exception.code, "report_consistency_violation")

        # Frozen #169/#171 reference archive binding: wrong bytes / missing path.
        with tempfile.TemporaryDirectory(prefix="openxref-177-ref-") as tmp:
            tmp_ref = Path(tmp) / "ref-169.json"
            data = bytearray(B.FROZEN_REFERENCE_169_PATH.read_bytes())
            data.append(0x0A)
            tmp_ref.write_bytes(bytes(data))
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_public_report(report, require_passed=True, reference_report_path=tmp_ref)
            self.assertEqual(ctx.exception.code, "reference_report_invalid")
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_public_report(
                    report,
                    require_passed=True,
                    reference_report_path=Path(tmp) / "missing.json",
                )
            self.assertEqual(ctx.exception.code, "reference_report_missing")

            # Authorized production validation must bind the explicit
            # --reference-report path instead of a script-relative repo path
            # (the tool may be copied to an authorized work directory without
            # a sibling docs/data tree).
            good_ref = Path(tmp) / "good-ref-169.json"
            good_ref.write_bytes(B.FROZEN_REFERENCE_169_PATH.read_bytes())
            original_fallback = B.FROZEN_REFERENCE_169_PATH
            with mock.patch.object(
                B,
                "FROZEN_REFERENCE_169_PATH",
                Path(tmp) / "missing-script-relative-fallback.json",
            ):
                B.validate_authorized_public_report(report, good_ref)
                with self.assertRaises(B.BenchError) as ctx:
                    B.validate_authorized_public_report(report, Path(tmp) / "missing.json")
                self.assertEqual(ctx.exception.code, "reference_report_missing")
            self.assertEqual(B.FROZEN_REFERENCE_169_PATH, original_fallback)

            tmp_ref_171 = Path(tmp) / "ref-171.json"
            data171 = bytearray(B.FROZEN_REFERENCE_171_PATH.read_bytes())
            data171.append(0x0A)
            tmp_ref_171.write_bytes(bytes(data171))
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_public_report(
                    report,
                    require_passed=True,
                    probe_reference_report_path=tmp_ref_171,
                )
            self.assertEqual(ctx.exception.code, "reference_report_invalid")
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_public_report(
                    report,
                    require_passed=True,
                    probe_reference_report_path=Path(tmp) / "missing-171.json",
                )
            self.assertEqual(ctx.exception.code, "reference_report_missing")

        # Synthetic must not masquerade as authorized.
        fake_auth = copy.deepcopy(self.report)
        fake_auth["fixture_kind"] = "authorized_existing_fixed_snapshot"
        expect_reject(fake_auth, "synthetic with authorized fixture kind")

    def test_archived_report_legacy_digest_binding_and_cli(self) -> None:
        archive_path = B.HERE.parent / "docs" / "data" / "android17-line-table-ab-177.results.json"
        raw = archive_path.read_bytes()
        raw_sha = hashlib.sha256(raw).hexdigest()
        self.assertEqual(raw_sha, B.LEGACY_ARCHIVED_REPORT_SHA256)
        report = json.loads(raw.decode("utf-8"))
        self.assertEqual(report["tool_sha256"], B.LEGACY_ARCHIVED_TOOL_SHA256)
        self.assertNotEqual(B.current_tool_sha256(), B.LEGACY_ARCHIVED_TOOL_SHA256)
        # Exact archived bytes + exact legacy digest are the only legacy path.
        B.validate_public_report(report, require_passed=True, raw_bytes=raw)

        # Same report object without raw_bytes cannot use the legacy digest.
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_public_report(report, require_passed=True)
        self.assertEqual(ctx.exception.code, "report_consistency_violation")

        # Any byte change (even a trailing newline) invalidates legacy digest.
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_public_report(report, require_passed=True, raw_bytes=raw + b"\n")
        self.assertEqual(ctx.exception.code, "report_consistency_violation")

        # Arbitrary / unknown tool digest is never accepted, even with raw bytes.
        for bogus in ("0" * 64, "f" * 64):
            bad = copy.deepcopy(report)
            bad["tool_sha256"] = bogus
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_public_report(bad, require_passed=True, raw_bytes=raw)
            self.assertEqual(ctx.exception.code, "report_consistency_violation")

        # CLI verifier accepts the immutable archive with explicit expected SHAs.
        completed = run_cli(
            "--verify-report",
            str(archive_path),
            "--expect-baseline-sha256",
            "06c404cc381881e0b59794551ca6d0865a072956e9e9bf8036f76e8f3672a7f3",
            "--expect-candidate-sha256",
            "7c21df94759a021d8c096ee032f3783f1c8cd13aa067d545a0b655ba78f25e67",
            "--expect-baseline-probe-sha256",
            "cc08e88d4799b22ab3dbda9d165f133a18c2bbc4c60b4349818e223b7b46c5f9",
            "--expect-candidate-probe-sha256",
            "db135e3a95abb7416aefdd9016ec2eec6b6cf0267546331a6f8aea87e58239f2",
        )
        self.assertEqual(completed.returncode, 0, completed.stdout + "\n" + completed.stderr)
        payload = json.loads(completed.stdout)
        self.assertIs(payload["ok"], True)
        self.assertEqual(payload["status"], "passed")
        self.assertEqual(payload["http_events"], 54)
        self.assertEqual(payload["probe_events"], 54)
        self.assertEqual(payload["tool_sha256"], B.LEGACY_ARCHIVED_TOOL_SHA256)
        self.assertIs(payload["identity_digests_bound"], True)


if __name__ == "__main__":
    unittest.main(verbosity=2)
