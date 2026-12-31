#!/usr/bin/env python3
"""Regression tests for tools/bench-symbol-navigation-scale.py (#257).

Covers the deterministic indexed-symbol ladder generator and 1M preflight-only
guard, real Git/TCP A/B smoke, offline verifier recomputation, negative
controls (frozen query matrix, raw-oracle/order/UTF-16/representative,
partial/outcome/no-hit/work/recall/summary/scale/identity/allowlist/leak),
output-marker/atomic-write safety, and byte-preservation of pre-existing tools
and docs/data archives.
"""

from __future__ import annotations

import base64
import copy
import gzip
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

ROOT = Path(__file__).resolve().parent.parent
TOOL = Path(__file__).with_name("bench-symbol-navigation-scale.py")
SPEC = importlib.util.spec_from_file_location("bench_symbol_navigation_scale", TOOL)
MODULE = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(MODULE)

ARCHIVE_DIR = ROOT / "docs" / "data"
ARCHIVE_10K = ARCHIVE_DIR / "symbol-navigation-scale-10k-5ff64bb.results.json"
ARCHIVE_100K = ARCHIVE_DIR / "symbol-navigation-scale-100k-5ff64bb.results.json"
ARCHIVE_LINUX = ARCHIVE_DIR / "symbol-navigation-scale-linux-v6.12-sched-5ff64bb.results.json"
ARCHIVE_SMOKE = ARCHIVE_DIR / "symbol-navigation-scale-git-smoke-5ff64bb.results.json"
ARCHIVE_PREFLIGHT = ARCHIVE_DIR / "symbol-navigation-scale-1m-5ff64bb.preflight.json"

BINARY_SHA256 = "d285ebcb5dfcbd7f23e7a6ab54d647b61942f6222f688b4f706d315bf97a2a0d"
REPO_COMMIT = "5ff64bba277dca20ed3847d1d3c3d84f027dcacc"


def find_binary() -> str | None:
    env = os.environ.get("XREF_BIN")
    if env and Path(env).is_file():
        return str(Path(env).resolve())
    for rel in (
        "target/release/xref.exe",
        "target/release/xref",
        "target/debug/xref.exe",
        "target/debug/xref",
    ):
        p = ROOT / rel
        if p.is_file():
            return str(p)
    return None


def find_query_result(report: dict, qid: str) -> dict:
    for q in report["queries"]:
        if q["query_id"] == qid:
            return q
    raise AssertionError(f"query result {qid} not found")


def find_manifest_query(report: dict, qid: str) -> dict:
    for q in report["query_manifest"]["queries"]:
        if q["query_id"] == qid:
            return q
    raise AssertionError(f"manifest query {qid} not found")


def find_control(report: dict, cid: str) -> dict:
    for c in report["controls"]:
        if c["control_id"] == cid:
            return c
    raise AssertionError(f"control {cid} not found")


def recompute_summaries(report: dict) -> None:
    for q in report["queries"]:
        for phase in ("warmup", "warm", "reopened"):
            events = [r for r in q["requests"] if r["phase"] == phase]
            q["summary"][phase] = {
                "n": len(events),
                "errors": sum(1 for e in events if e["outcome"] == "error"),
                "partial": sum(1 for e in events if e["partial"]),
                "empty": sum(1 for e in events if e["empty"]),
                **MODULE.NAV.percentile_summary([e["latency_ms"] for e in events]),
            }


def recompute_manifest_digest(report: dict) -> None:
    qm = report["query_manifest"]
    qm["digest_sha256"] = MODULE.NAV.canonical_digest(
        {
            "schema_version": qm["schema_version"],
            "queries": qm["queries"],
            "bindings": qm["bindings"],
        }
    )


def recompute_raw_oracle_digest(report: dict) -> None:
    generations = report["corpus"]["generations"]
    report["raw_oracle_digest"] = MODULE.NAV.canonical_digest(
        {
            "generations": [
                {
                    "label": g["label"],
                    "pin": g["pin"],
                    "files": g["files"],
                    "source_digest": g["source_digest"],
                    "raw_sqlite": g["raw_sqlite"],
                    "raw_targets": g["raw_targets"],
                }
                for g in generations
            ],
            "oracle_facts_digest": MODULE.oracle_facts_digest(generations),
            "queries": {
                r["query_id"]: r["raw_oracle"] for r in report["queries"]
            },
        }
    )


def recompute_recall_summary(report: dict) -> None:
    by_id = {q["query_id"]: q for q in report["query_manifest"]["queries"]}
    items = [
        (by_id[r["query_id"]], r["recall"]) for r in report["queries"]
    ]
    report["recall_summary"] = MODULE._make_recall_summary(items)


def json_clone(report: dict) -> dict:
    return copy.deepcopy(report)


class GeneratorAndGuardTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="sym-scale-guard-"))

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_synthetic_symbol_target_layout_determinism_and_bounds(self):
        layout10 = MODULE.synthetic_layout(10_000)
        layout100 = MODULE.synthetic_layout(100_000)
        self.assertEqual(layout10["target_symbols"], 10_000)
        self.assertEqual(layout10["special_symbols"], 8614)
        self.assertEqual(layout10["bulk_files"], 346)
        self.assertEqual(layout10["fill_symbols"], 2)
        self.assertEqual(layout10["files"], 357)
        self.assertEqual(layout100["bulk_files"], 22846)
        self.assertEqual(layout100["fill_symbols"], 2)
        self.assertEqual(layout100["files"], 22857)
        # Files are derived from symbols; they must not be equal to the symbol
        # target or be used as a substitute for it.
        self.assertNotEqual(layout10["files"], 10_000)
        self.assertNotEqual(layout100["files"], 100_000)
        for target, layout in ((10_000, layout10), (100_000, layout100)):
            reconstructed = (
                layout["special_symbols"]
                + layout["bulk_files"] * layout["bulk_symbols_per_file"]
                + layout["fill_symbols"]
            )
            self.assertEqual(reconstructed, target)
        d1 = MODULE.synthetic_source_digest(10_000, MODULE.DEFAULT_SEED)
        d2 = MODULE.synthetic_source_digest(10_000, MODULE.DEFAULT_SEED)
        d3 = MODULE.synthetic_source_digest(10_000, MODULE.DEFAULT_SEED + 1)
        self.assertEqual(d1, d2)
        self.assertNotEqual(d1, d3)
        special = MODULE.synthetic_special_files()
        for path in MODULE.SPECIAL_ORDER:
            self.assertEqual(
                MODULE.synthetic_source_lookup(path, 10_000, MODULE.DEFAULT_SEED),
                special[path],
            )
        bulk = "bulk/d0000/f000000.c"
        self.assertIn("AaaHotCommon", MODULE.synthetic_source_lookup(bulk, 10_000, 7))
        fill = "bulk/fill/fill_2.py"
        self.assertEqual(
            MODULE.synthetic_source_lookup(fill, 10_000, 7).count("def fill_symbol_"),
            2,
        )
        with self.assertRaises(KeyError):
            MODULE.synthetic_source_lookup("bulk/d0000/f000346.c", 10_000, 7)
        with self.assertRaises(KeyError):
            MODULE.synthetic_source_lookup("bulk/fill/fill_1.py", 10_000, 7)
        with self.assertRaises(ValueError):
            MODULE.synthetic_layout(9_999)
        with self.assertRaises(ValueError):
            MODULE.synthetic_layout(8613)

    def test_1m_preflight_only_without_opt_in_no_fabricated_report(self):
        out = self.tmp / "preflight-out"
        proc = subprocess.run(
            [
                sys.executable,
                str(TOOL),
                "run",
                "--fixture",
                "synthetic",
                "--symbols",
                "1000000",
                "--out",
                str(out),
                "--binary",
                str(self.tmp / "does-not-need-to-exist"),
                "--force",
            ],
            capture_output=True,
            text=True,
            check=False,
            timeout=120,
        )
        self.assertEqual(proc.returncode, 2, proc.stderr)
        preflight = json.loads((out / "preflight.json").read_text(encoding="utf-8"))
        self.assertEqual(preflight["kind"], "openxref-symbol-navigation-scale-preflight")
        self.assertEqual(preflight["status"], "preflight_only")
        self.assertIs(preflight["executed"], False)
        self.assertIs(preflight["allow_1m"], False)
        self.assertEqual(preflight["symbols_requested"], 1_000_000)
        self.assertGreater(preflight["files_estimated"], 0)
        self.assertTrue(
            any("--allow-1m" in b for b in preflight["blockers"]),
            preflight["blockers"],
        )
        self.assertTrue(
            any("no 1M symbol corpus" in b or "no 1M" in b for b in preflight["blockers"])
            or any("no 1M" in x for x in preflight["limitations"])
        )
        self.assertFalse((out / "report.json").exists())
        marker = json.loads(
            (out / MODULE.OUTPUT_MARKER_NAME).read_text(encoding="utf-8")
        )
        self.assertEqual(marker["kind"], MODULE.OUTPUT_MARKER_KIND)
        MODULE.check_public_allowlist_and_redaction(preflight, [str(self.tmp)])

        cli = subprocess.run(
            [sys.executable, str(TOOL), "preflight", "--symbols", "1000000"],
            capture_output=True,
            text=True,
            check=False,
            timeout=60,
        )
        self.assertIn(cli.returncode, (0, 1))
        parsed = json.loads(cli.stdout)
        self.assertEqual(parsed["status"], "preflight_only")
        self.assertIs(parsed["executed"], False)
        self.assertEqual(parsed["schema_version"], 1)
        self.assertNotIn("queries", parsed)

    def test_output_guard_rejects_repo_ancestors_root_home_and_non_dir(self):
        cases = [
            (ROOT / "tmp-symbol-scale-should-not-exist", "output_inside_repository"),
            (ROOT.parent, "output_repo_ancestor"),
            (Path.home(), "output_home_directory"),
            (Path(Path.home().anchor), "output_filesystem_root"),
            (self.tmp / "plain-file", "output_not_directory"),
        ]
        (self.tmp / "plain-file").write_text("sentinel", encoding="utf-8")
        for path, code in cases:
            with self.subTest(path=str(path), code=code):
                with self.assertRaises(MODULE.BenchError) as ctx:
                    MODULE.prepare_output_directory(
                        path, ROOT, "0" * 64, force=False
                    )
                self.assertEqual(ctx.exception.code, code)
        ancestor = Path.home().anchor
        # Home ancestor: pick a real existing ancestor above home if available.
        p = Path.home().parent
        if p != Path(p.anchor):
            with self.assertRaises(MODULE.BenchError) as ctx:
                MODULE.prepare_output_directory(p, ROOT, "0" * 64, force=False)
            self.assertIn(ctx.exception.code, {"output_home_ancestor", "output_repo_ancestor"})
        self.assertEqual((self.tmp / "plain-file").read_text(encoding="utf-8"), "sentinel")

    def test_output_marker_positive_rerun_force_and_negative_protection(self):
        harness = "a" * 64
        out = self.tmp / "marked"
        got = MODULE.prepare_output_directory(out, ROOT, harness, force=False)
        self.assertEqual(got, out.resolve())
        marker = json.loads((out / MODULE.OUTPUT_MARKER_NAME).read_text(encoding="utf-8"))
        self.assertEqual(
            marker,
            {
                "kind": MODULE.OUTPUT_MARKER_KIND,
                "schema_version": MODULE.OUTPUT_MARKER_SCHEMA_VERSION,
                "harness_sha256": harness,
            },
        )
        # Non-force rerun on marked output refuses; allow_existing_marked reuses;
        # force revalidates and clears only marked output.
        with self.assertRaises(MODULE.BenchError) as ctx:
            MODULE.prepare_output_directory(out, ROOT, harness, force=False)
        self.assertEqual(ctx.exception.code, "output_exists")
        sentinel = out / "sentinel.txt"
        sentinel.write_text("old", encoding="utf-8")
        self.assertEqual(
            MODULE.prepare_output_directory(
                out, ROOT, harness, allow_existing_marked=True
            ),
            out.resolve(),
        )
        self.assertTrue(sentinel.exists())
        MODULE.prepare_output_directory(out, ROOT, harness, force=True)
        self.assertFalse(sentinel.exists())
        self.assertTrue((out / MODULE.OUTPUT_MARKER_NAME).is_file())

        # Existing dir without marker: never reuse/delete.
        bare = self.tmp / "bare"
        bare.mkdir()
        (bare / "keep.txt").write_text("keep", encoding="utf-8")
        with self.assertRaises(MODULE.BenchError) as ctx:
            MODULE.prepare_output_directory(bare, ROOT, harness, force=True)
        self.assertEqual(ctx.exception.code, "output_marker_missing")
        self.assertEqual((bare / "keep.txt").read_text(encoding="utf-8"), "keep")

        # Bad marker variants.
        for mutate, expected in (
            (lambda p: p.write_text("{bad json", encoding="utf-8"), "output_marker_invalid"),
            (
                lambda p: p.write_text(
                    json.dumps(
                        {
                            "kind": "other",
                            "schema_version": 1,
                            "harness_sha256": harness,
                        }
                    ),
                    encoding="utf-8",
                ),
                "output_marker_mismatch",
            ),
            (
                lambda p: p.write_text(
                    json.dumps(
                        {
                            "kind": MODULE.OUTPUT_MARKER_KIND,
                            "schema_version": 1,
                            "harness_sha256": "b" * 64,
                        }
                    ),
                    encoding="utf-8",
                ),
                "output_marker_mismatch",
            ),
            (
                lambda p: p.write_text(
                    json.dumps(
                        {
                            "kind": MODULE.OUTPUT_MARKER_KIND,
                            "schema_version": 1,
                            "harness_sha256": harness,
                            "extra": 1,
                        }
                    ),
                    encoding="utf-8",
                ),
                "output_marker_mismatch",
            ),
        ):
            bad = self.tmp / "bad-marker"
            if bad.exists():
                shutil.rmtree(bad)
            bad.mkdir()
            p = bad / MODULE.OUTPUT_MARKER_NAME
            p.write_text("placeholder", encoding="utf-8")
            mutate(p)
            with self.assertRaises(MODULE.BenchError) as ctx:
                MODULE.prepare_output_directory(bad, ROOT, harness, force=True)
            self.assertEqual(ctx.exception.code, expected)
            self.assertTrue(bad.exists())

        # Hardlinked marker is rejected and the external sentinel is untouched.
        sentinel_file = self.tmp / "external-sentinel.txt"
        sentinel_file.write_text("do-not-touch", encoding="utf-8")
        hard = self.tmp / "hard-marker"
        hard.mkdir()
        try:
            os.link(sentinel_file, hard / MODULE.OUTPUT_MARKER_NAME)
        except OSError:
            pass
        else:
            with self.assertRaises(MODULE.BenchError) as ctx:
                MODULE.prepare_output_directory(hard, ROOT, harness, force=True)
            self.assertEqual(ctx.exception.code, "output_marker_invalid")
            self.assertEqual(sentinel_file.read_text(encoding="utf-8"), "do-not-touch")

        # Symlink output path and symlinked marker are rejected when supported.
        real_dir = self.tmp / "real-dir"
        real_dir.mkdir()
        link = self.tmp / "link-dir"
        try:
            link.symlink_to(real_dir, target_is_directory=True)
        except (OSError, NotImplementedError):
            pass
        else:
            with self.assertRaises(MODULE.BenchError) as ctx:
                MODULE.prepare_output_directory(link, ROOT, harness, force=True)
            self.assertEqual(ctx.exception.code, "output_symlink")
            self.assertTrue(real_dir.exists())
            sym_marker_dir = self.tmp / "sym-marker"
            sym_marker_dir.mkdir()
            target = self.tmp / "marker-target.json"
            target.write_text("{}", encoding="utf-8")
            try:
                (sym_marker_dir / MODULE.OUTPUT_MARKER_NAME).symlink_to(target)
            except (OSError, NotImplementedError):
                pass
            else:
                with self.assertRaises(MODULE.BenchError) as ctx:
                    MODULE.prepare_output_directory(sym_marker_dir, ROOT, harness, force=True)
                self.assertEqual(ctx.exception.code, "output_marker_invalid")
                self.assertEqual(target.read_text(encoding="utf-8"), "{}")

        # Atomic write refuses symlink/hardlink target and leaves sentinel bytes.
        write_dir = self.tmp / "writes"
        write_dir.mkdir()
        target_file = write_dir / "report.json"
        target_file.write_text("original", encoding="utf-8")
        os.link(target_file, write_dir / "report-hardlink.json")
        with self.assertRaises(MODULE.BenchError) as ctx:
            MODULE.write_json_atomic(target_file, {"x": 1})
        self.assertEqual(ctx.exception.code, "output_target_hardlink")
        self.assertEqual(target_file.read_text(encoding="utf-8"), "original")
        symlink_target = write_dir / "report-link.json"
        try:
            symlink_target.symlink_to(target_file)
        except (OSError, NotImplementedError):
            pass
        else:
            with self.assertRaises(MODULE.BenchError) as ctx:
                MODULE.write_json_atomic(symlink_target, {"x": 1})
            self.assertEqual(ctx.exception.code, "output_target_symlink")
            self.assertEqual(target_file.read_text(encoding="utf-8"), "original")
        # Positive atomic write creates valid JSON in a fresh regular file.
        positive = write_dir / "positive.json"
        MODULE.write_json_atomic(positive, {"ok": True})
        self.assertEqual(json.loads(positive.read_text(encoding="utf-8")), {"ok": True})

    def test_protected_existing_files_bytes_unchanged(self):
        # Every pre-existing tracked file under docs/data plus the reused #256
        # and #111 tools must keep exact HEAD blob bytes in the working tree.
        proc = subprocess.run(
            [
                "git", "-C", str(ROOT), "ls-tree", "-r", "--name-only", "HEAD",
                "docs/data", "tools/bench-navigation-scale.py",
                "tools/bench-symbol-substring-recall.py",
                "tools/test_bench_navigation_scale.py",
            ],
            capture_output=True,
            check=False,
            timeout=60,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr.decode("utf-8", "replace"))
        paths = [
            line for line in proc.stdout.decode("utf-8").splitlines() if line
        ]
        self.assertIn("tools/bench-navigation-scale.py", paths)
        self.assertIn("tools/bench-symbol-substring-recall.py", paths)
        self.assertTrue(any(p.startswith("docs/data/") for p in paths))
        for rel in paths:
            blob = subprocess.run(
                ["git", "-C", str(ROOT), "cat-file", "blob", f"HEAD:{rel}"],
                capture_output=True,
                check=False,
                timeout=60,
            )
            self.assertEqual(blob.returncode, 0, rel)
            checkout = (ROOT / rel).read_bytes()
            self.assertIn(
                checkout,
                (blob.stdout, blob.stdout.replace(b"\n", b"\r\n")),
                f"pre-existing protected file bytes changed: {rel}",
            )

    def test_oracle_facts_streaming_decode_cap_boundary(self):
        smoke = json.loads(ARCHIVE_SMOKE.read_text(encoding="utf-8"))
        facts_a = smoke["corpus"]["generations"][0]["oracle_facts"]
        facts_b = smoke["corpus"]["generations"][1]["oracle_facts"]
        raw_a = gzip.decompress(base64.b64decode(facts_a["payload_gzip_base64"]))
        raw_b = gzip.decompress(base64.b64decode(facts_b["payload_gzip_base64"]))
        self.assertEqual(len(raw_a), 3048)
        self.assertEqual(len(raw_b), 3258)
        with mock.patch.object(
            MODULE, "ORACLE_FACTS_MAX_DECOMPRESSED_BYTES", 3048
        ):
            raw, tables = MODULE._decode_facts_public(facts_a, "A")
            self.assertEqual(len(raw.symbols), 27)
        with mock.patch.object(
            MODULE, "ORACLE_FACTS_MAX_DECOMPRESSED_BYTES", 3047
        ):
            with self.assertRaises(MODULE.VerificationError) as ctx:
                MODULE._decode_facts_public(facts_a, "A")
            self.assertEqual(ctx.exception.code, "raw_oracle_mismatch")
        with mock.patch.object(
            MODULE, "ORACLE_FACTS_MAX_DECOMPRESSED_BYTES", 3258
        ):
            MODULE._decode_facts_public(facts_b, "B")
        with mock.patch.object(
            MODULE, "ORACLE_FACTS_MAX_DECOMPRESSED_BYTES", 3257
        ):
            with self.assertRaises(MODULE.VerificationError) as ctx:
                MODULE._decode_facts_public(facts_b, "B")
            self.assertEqual(ctx.exception.code, "raw_oracle_mismatch")
        # A small compressed bomb must be rejected by the streaming cap
        # without being fully materialized into the verifier process.
        payload = b"0" * 1_000_000
        compressed = gzip.compress(payload, compresslevel=9, mtime=0)
        bomb = {
            "encoding": MODULE.ORACLE_FACTS_ENCODING,
            "payload_gzip_base64": base64.b64encode(compressed).decode("ascii"),
            "payload_sha256": hashlib.sha256(payload).hexdigest(),
            "files_count": 1,
            "symbols_count": 1,
            "locations_count": 1,
            "raw_symbols_digest": "0" * 64,
            "raw_locations_digest": "0" * 64,
        }
        with mock.patch.object(
            MODULE, "ORACLE_FACTS_MAX_DECOMPRESSED_BYTES", 4096
        ):
            with self.assertRaises(MODULE.VerificationError) as ctx:
                MODULE._decode_facts_public(bomb, "bomb")
            self.assertEqual(ctx.exception.code, "raw_oracle_mismatch")

    def test_archived_reports_verify_and_identity_scale(self):
        self.assertTrue(ARCHIVE_10K.is_file(), ARCHIVE_10K)
        self.assertTrue(ARCHIVE_100K.is_file(), ARCHIVE_100K)
        self.assertTrue(ARCHIVE_LINUX.is_file(), ARCHIVE_LINUX)
        self.assertTrue(ARCHIVE_SMOKE.is_file(), ARCHIVE_SMOKE)
        self.assertTrue(ARCHIVE_PREFLIGHT.is_file(), ARCHIVE_PREFLIGHT)
        expected = [
            (ARCHIVE_10K, "synthetic", 1, 71),
            (ARCHIVE_100K, "synthetic", 1, 71),
            (ARCHIVE_LINUX, "linux", 1, 32),
            (ARCHIVE_SMOKE, "smoke", 2, 44),
        ]
        for path, fixture, gens, qcount in expected:
            with self.subTest(path=path.name):
                report = json.loads(path.read_text(encoding="utf-8"))
                summary = MODULE.verify_report(
                    report,
                    expect_binary_sha256=BINARY_SHA256,
                    expect_commit=REPO_COMMIT,
                )
                self.assertTrue(summary["ok"])
                self.assertEqual(summary["fixture"], fixture)
                self.assertEqual(summary["generations"], gens)
                self.assertEqual(summary["queries_checked"], qcount)
                self.assertGreaterEqual(report["measurement"]["measured_warm_requests"], 20)
                self.assertIs(report["measurement"]["reopened_sequential_pass"], True)
                self.assertIs(report["measurement"]["warm_reopened_separated"], True)
                for q in report["queries"]:
                    phases = [e["phase"] for e in q["requests"]]
                    self.assertIn("warmup", phases)
                    self.assertIn("warm", phases)
                    self.assertIn("reopened", phases)
                    self.assertGreaterEqual(phases.count("warm"), 20)
                    for phase in ("warmup", "warm", "reopened"):
                        self.assertIn(phase, q["summary"])
        report10 = json.loads(ARCHIVE_10K.read_text(encoding="utf-8"))
        report100 = json.loads(ARCHIVE_100K.read_text(encoding="utf-8"))
        self.assertEqual(report10["corpus"]["symbols"], 10_000)
        self.assertEqual(report10["corpus"]["generations"][0]["raw_sqlite"]["symbols"], 10_000)
        self.assertEqual(report100["corpus"]["symbols"], 100_000)
        self.assertEqual(report100["corpus"]["generations"][0]["raw_sqlite"]["symbols"], 100_000)
        self.assertNotEqual(report10["corpus"]["files"], report10["corpus"]["symbols"])
        self.assertNotEqual(report100["corpus"]["files"], report100["corpus"]["symbols"])
        self.assertLess(report10["corpus"]["files"], report100["corpus"]["files"])
        linux = json.loads(ARCHIVE_LINUX.read_text(encoding="utf-8"))
        self.assertEqual(linux["corpus"]["files"], 7)
        self.assertEqual(linux["corpus"]["upstream"]["repository"], MODULE.NAV.LINUX_SLICE_REPOSITORY)
        self.assertEqual(linux["corpus"]["upstream"]["commit"], MODULE.NAV.LINUX_SLICE_COMMIT)
        smoke = json.loads(ARCHIVE_SMOKE.read_text(encoding="utf-8"))
        self.assertEqual([g["label"] for g in smoke["corpus"]["generations"]], ["A", "B"])
        self.assertEqual(len(smoke["controls"]), 10)
        self.assertIsNot(smoke["corpus"]["generations"][0]["pin"], smoke["corpus"]["generations"][1]["pin"])

        preflight = json.loads(ARCHIVE_PREFLIGHT.read_text(encoding="utf-8"))
        self.assertEqual(preflight["kind"], "openxref-symbol-navigation-scale-preflight")
        self.assertEqual(preflight["status"], "preflight_only")
        self.assertIs(preflight["executed"], False)
        self.assertEqual(preflight["symbols_requested"], 1_000_000)
        self.assertIs(preflight["allow_1m"], False)
        self.assertNotIn("queries", preflight)
        self.assertNotIn("results", preflight)
        MODULE.check_public_allowlist_and_redaction(preflight, [])
        MODULE.check_public_allowlist_and_redaction(smoke, [])

    def test_archived_scale_tamper_rejected(self):
        report = json.loads(ARCHIVE_10K.read_text(encoding="utf-8"))
        tampered = json_clone(report)
        tampered["corpus"]["symbols"] = 100_000
        with self.assertRaises(MODULE.VerificationError) as ctx:
            MODULE.verify_report(tampered)
        self.assertEqual(ctx.exception.code, "scale_mismatch")

        tampered2 = json_clone(report)
        tampered2["corpus"]["generations"][0]["raw_sqlite"]["symbols"] = 10_001
        # Keep the distribution sums consistent to prove the target binding
        # still rejects a coordinated symbols-count change.
        prev = tampered2["corpus"]["generations"][0]["raw_sqlite"]
        kind = "variable"
        p = 0
        while p < len(prev["symbols_by_kind"]):
            if prev["symbols_by_kind"][p]["name"] == kind:
                prev["symbols_by_kind"][p]["count"] += 1
                break
            p += 1
        with self.assertRaises(MODULE.VerificationError) as ctx:
            MODULE.verify_report(tampered2)
        self.assertEqual(ctx.exception.code, "scale_mismatch")


class VerifierSmokeTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.binary = find_binary()
        if cls.binary is None:
            raise unittest.SkipTest(
                "XREF_BIN / target/release/xref not found for real Git/TCP smoke"
            )
        git_probe = subprocess.run(
            ["git", "--version"], capture_output=True, check=False, timeout=30
        )
        if git_probe.returncode != 0:
            raise unittest.SkipTest("git not found for real Git/TCP smoke")
        cls.tmp = Path(tempfile.mkdtemp(prefix="sym-scale-test-"))
        cls.smoke_out = cls.tmp / "smoke-out"
        proc = subprocess.run(
            [
                sys.executable,
                str(TOOL),
                "run",
                "--fixture",
                "smoke",
                "--out",
                str(cls.smoke_out),
                "--binary",
                cls.binary,
                "--samples",
                "20",
                "--warmup",
                "1",
                "--reopened",
                "1",
                "--http-timeout",
                "30",
                "--server-timeout",
                "120",
                "--command-timeout",
                "300",
                "--force",
            ],
            capture_output=True,
            text=True,
            check=False,
            timeout=360,
        )
        if proc.returncode != 0:
            raise AssertionError(f"smoke run failed: {proc.stderr}\n{proc.stdout}")
        cls.smoke_report = json.loads(
            (cls.smoke_out / "report.json").read_text(encoding="utf-8")
        )
        cls.verify_smoke = MODULE.verify_report(cls.smoke_report)
        cls.synth_report = json.loads(ARCHIVE_10K.read_text(encoding="utf-8"))
        cls.synth_verify = MODULE.verify_report(
            cls.synth_report,
            expect_binary_sha256=BINARY_SHA256,
            expect_commit=REPO_COMMIT,
        )

    @classmethod
    def tearDownClass(cls):
        if hasattr(cls, "tmp"):
            shutil.rmtree(cls.tmp, ignore_errors=True)

    def assert_invalid(self, report, codes, **kwargs):
        with self.assertRaises(MODULE.VerificationError) as ctx:
            MODULE.verify_report(report, **kwargs)
        self.assertIn(ctx.exception.code, set(codes), ctx.exception.message)
        return ctx.exception

    def test_public_real_git_tcp_smoke_and_independent_verify(self):
        self.assertTrue(self.verify_smoke["ok"])
        self.assertEqual(self.verify_smoke["fixture"], "smoke")
        self.assertEqual(self.verify_smoke["generations"], 2)
        report = self.smoke_report
        self.assertEqual(report["status"], "success")
        self.assertEqual(report["identity"]["repo_dirty"], "false")
        self.assertEqual(report["corpus"]["files"], 6)
        self.assertEqual(report["corpus"]["symbols"], 27)
        gens = {g["label"]: g for g in report["corpus"]["generations"]}
        self.assertEqual(set(gens), {"A", "B"})
        self.assertNotEqual(gens["A"]["pin"], gens["B"]["pin"])
        self.assertEqual(gens["A"]["files"], 6)
        self.assertEqual(gens["B"]["files"], 7)
        # Git blob hashes are recorded for the public smoke fixture via commit
        # and source text; the independent verifier re-derived them.
        self.assertEqual(
            {e["path"] for e in gens["A"]["entries"]},
            set(MODULE.smoke_files("A")),
        )
        self.assertEqual(
            {e["path"] for e in gens["B"]["entries"]},
            set(MODULE.smoke_files("B")),
        )
        # Reopened is exactly one sequential pass per generation, never mixed.
        self.assertIs(report["measurement"]["reopened_sequential_pass"], True)
        self.assertEqual(report["measurement"]["reopened_requests"], 1)
        for srv in report["servers"]:
            self.assertIs(srv["reopened_sequential_pass"], True)
            self.assertIn("reopened_sequential_pass_metrics", srv)
            self.assertGreater(srv["start_wall_s"], 0)
            self.assertGreater(
                srv["reopened_sequential_pass_metrics"]["start_wall_s"], 0
            )
        # Same-name/container + declaration/definition representative location.
        a_loc = find_query_result(report, "a-loc-shared")
        self.assertEqual(a_loc["raw_oracle"]["candidate_total"], 2)
        self.assertEqual(a_loc["capture"]["payload"]["status"], "located")
        self.assertEqual(a_loc["capture"]["payload"]["location"]["role"], "definition")
        self.assertEqual(a_loc["capture"]["payload"]["location"]["path"], "lib/cpp_shared.cpp")
        # Rename old path in A, new path in B; same shared_position shifts line
        # because B adds known prefix padding, and stale pins never fall back.
        a_rename = find_query_result(report, "a-symbols-rename")
        b_rename = find_query_result(report, "b-symbols-rename")
        self.assertEqual(a_rename["capture"]["payload"]["symbols"][0]["path"], "lib/rename_old.py")
        self.assertEqual(b_rename["capture"]["payload"]["symbols"][0]["path"], "lib/rename_new.py")
        a_pos = find_query_result(report, "a-loc-shared-position")["capture"]["payload"]["location"]
        b_pos = find_query_result(report, "b-loc-shared-position")["capture"]["payload"]["location"]
        self.assertEqual(a_pos["path"], b_pos["path"])
        self.assertEqual((a_pos["line"], b_pos["line"]), (7, 10))
        # Cross-generation numeric symbol id ownership: A id 1 was decl_method,
        # B id 1 is added_beta and must not silently return A's symbol.
        a_id = find_query_result(report, "a-loc-shared")["raw_oracle"]["symbol_id"]
        b_cross = find_query_result(report, "b-loc-cross-gen-a-id")
        self.assertEqual(b_cross["raw_oracle"]["symbol_id"], a_id)
        self.assertEqual(b_cross["capture"]["payload"]["name"], "added_beta")
        self.assertEqual(b_cross["capture"]["payload"]["location"]["path"], "lib/added_b.py")
        # Wrong pin on each route and cross-generation pin reject with 409.
        for cid in (
            "wrong_pin_symbols_legacy",
            "wrong_pin_symbols_prefix",
            "wrong_pin_symbols_substring",
            "wrong_pin_symbols_qualified",
            "wrong_pin_symbols_location",
            "cross_generation_pin",
            "cross_generation_location_pin",
        ):
            ctrl = find_control(report, cid)
            self.assertEqual(ctrl["expected_status"], 409)
            self.assertEqual(ctrl["observed"]["status"], 409)
            self.assertEqual(ctrl["observed"]["code"], "snapshot_mismatch")
        for cid in ("name_substring_disabled", "name_qualified_disabled"):
            ctrl = find_control(report, cid)
            self.assertEqual(ctrl["observed"]["status"], 409)
            self.assertIn("unavailable", ctrl["observed"]["code"])
        self.assertEqual(
            find_query_result(report, "a-loc-unknown")["capture"]["payload"]["code"],
            "not_found",
        )
        # Manifest is frozen and includes every route for both generations.
        routes = {q["route"] for q in report["query_manifest"]["queries"]}
        self.assertEqual(routes, set(MODULE.REQUIRED_ROUTES))
        for q in report["queries"]:
            self.assertTrue(q["requests"])
            for ev in q["requests"]:
                self.assertIn("request_id", ev)
                self.assertIn("body_bytes", ev)
                self.assertGreater(ev["body_bytes"], 0)
                self.assertIn("latency_ms", ev)
                self.assertIn("work", ev)
                self.assertIn("partial", ev)
                self.assertIn("result_count", ev)

    def test_verifier_recomputes_summary_manifest_raw_oracle_and_recall(self):
        report = self.synth_report
        self.assertTrue(self.synth_verify["ok"])
        self.assertEqual(self.synth_verify["fixture"], "synthetic")
        self.assertEqual(self.synth_verify["queries_checked"], 71)
        self.assertEqual(self.synth_verify["controls_checked"], 8)
        # Per-query p50/p95/max are independently recomputed from events.
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-prefix-rare")
        q["summary"]["warm"]["p50_ms"] += 1.0
        self.assert_invalid(tampered, {"summary_mismatch"})
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-prefix-rare")
        q["summary"]["warm"]["partial"] += 1
        self.assert_invalid(tampered, {"summary_mismatch"})
        # Stored oracle fields are re-derived from raw facts + source text.
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-qual-density-first")
        q["oracle"]["oracle_work"]["scanned_rows"] = 1
        self.assert_invalid(tampered, {"oracle_mismatch"})
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-prefix-rare")
        q["oracle"]["expected_payload_sha256"] = "0" * 64
        self.assert_invalid(tampered, {"oracle_mismatch"})
        # Recall fields and aggregate recall summary are independently derived.
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-substr-space")
        q["recall"]["top_k_recall"] = 1.0
        self.assert_invalid(tampered, {"recall_mismatch"})
        tampered = json_clone(report)
        report_summary = tampered["recall_summary"]["overall"]
        report_summary["top_k_numerator"] += 1
        self.assert_invalid(tampered, {"recall_mismatch"})
        # Raw oracle digest binds generations, raw targets and per-query facts.
        tampered = json_clone(report)
        tampered["raw_oracle_digest"] = "0" * 64
        self.assert_invalid(tampered, {"raw_oracle_mismatch"})
        # Query manifest digest and frozen matrix are checked.
        tampered = json_clone(report)
        tampered["query_manifest"]["queries"][0]["params"]["limit"] = 999
        self.assert_invalid(tampered, {"manifest_digest_mismatch"})
        tampered = json_clone(report)
        tampered["query_manifest"]["digest_sha256"] = "0" * 64
        self.assert_invalid(tampered, {"manifest_digest_mismatch"})

    def test_negative_full_oracle_facts_bind_partial_empty_and_total_symbols(self):
        archive = json.loads(ARCHIVE_10K.read_text(encoding="utf-8"))
        tampered = json_clone(archive)
        for qid in (
            "s-substr-space",
            "s-substr-percent",
            "s-substr-plus",
            "s-substr-density",
            "s-substr-late",
            "s-qual-density-outside",
            "s-qual-density-late",
        ):
            q = find_query_result(tampered, qid)
            raw = q["raw_oracle"]
            if "total_matches" in raw:
                raw["total_matches"] = 0
                raw["first_match_ordinal"] = None
                raw["k_plus_1_match_ordinal"] = None
                raw["top_matches"] = []
            else:
                raw["exact_matches_total"] = 0
                raw["ordered_exact_matches"] = []
                raw["oracle_top_k_matches"] = []
        recompute_raw_oracle_digest(tampered)
        recompute_recall_summary(tampered)
        self.assert_invalid(tampered, {"raw_oracle_mismatch"})

        # total_symbols must match the shared generation raw SQLite symbol
        # table, not be a self-reported per-query local number.
        tampered2 = json_clone(archive)
        q2 = find_query_result(tampered2, "s-prefix-rare")
        if "total_symbols" not in q2["raw_oracle"]:
            q2 = find_query_result(tampered2, "s-substr-space")
        q2["raw_oracle"]["total_symbols"] = 1
        recompute_raw_oracle_digest(tampered2)
        self.assert_invalid(tampered2, {"raw_oracle_mismatch"})

        # Frozen facts payload/count tampering is rejected (payload sha/count
        # and generation raw_sqlite cross-check).
        tampered3 = json_clone(archive)
        tampered3["corpus"]["generations"][0]["oracle_facts"][
            "payload_gzip_base64"
        ] = "AAAA" + tampered3["corpus"]["generations"][0]["oracle_facts"][
            "payload_gzip_base64"
        ][4:]
        self.assert_invalid(
            tampered3,
            {"raw_oracle_mismatch", "manifest_digest_mismatch", "scale_mismatch"},
        )
        tampered4 = json_clone(archive)
        tampered4["corpus"]["generations"][0]["oracle_facts"][
            "symbols_count"
        ] += 1
        self.assert_invalid(
            tampered4,
            {"raw_oracle_mismatch", "manifest_digest_mismatch", "scale_mismatch"},
        )

    def test_negative_frozen_matrix_group_deletion_and_replacement(self):
        report = self.synth_report
        # Delete the entire name-prefix route group from manifest + results and
        # recompute all report-side digests/summaries; the frozen matrix must
        # still reject it.
        tampered = json_clone(report)
        removed_ids = {
            q["query_id"]
            for q in tampered["query_manifest"]["queries"]
            if q["route"] == MODULE.ROUTE_PREFIX
        }
        self.assertTrue(removed_ids)
        tampered["query_manifest"]["queries"] = [
            q
            for q in tampered["query_manifest"]["queries"]
            if q["query_id"] not in removed_ids
        ]
        tampered["queries"] = [
            q for q in tampered["queries"] if q["query_id"] not in removed_ids
        ]
        recompute_manifest_digest(tampered)
        recompute_raw_oracle_digest(tampered)
        recompute_recall_summary(tampered)
        self.assert_invalid(tampered, {"manifest_mismatch"})

        # Replace one whole route query with another query's frozen record and
        # recompute manifest/raw oracle digests.
        tampered = json_clone(report)
        mq = find_manifest_query(tampered, "s-prefix-rare")
        old = find_manifest_query(tampered, "s-prefix-case-upper")
        mq["params"] = copy.deepcopy(old["params"])
        mq["variant"] = old["variant"]
        mq["category"] = old["category"]
        mq["tags"] = copy.deepcopy(old["tags"])
        recompute_manifest_digest(tampered)
        recompute_raw_oracle_digest(tampered)
        self.assert_invalid(tampered, {"manifest_mismatch"})

        # Drop one route from the manifest bindings/generation but keep all
        # queries: bindings are bound to the actual corpus identity/scale.
        tampered = json_clone(report)
        tampered["query_manifest"]["bindings"]["corpus_symbols"] = 100_000
        recompute_manifest_digest(tampered)
        self.assert_invalid(tampered, {"scale_mismatch"})

    def test_negative_raw_oracle_sort_representative_utf16_and_work(self):
        report = self.synth_report
        # Legacy rows must be in SQL order; swapping two rows is rejected even
        # with a recomputed raw_oracle_digest.
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-symbols-hot")
        rows = q["raw_oracle"]["rows"]
        rows[0], rows[1] = rows[1], rows[0]
        recompute_raw_oracle_digest(tampered)
        self.assert_invalid(tampered, {"raw_oracle_mismatch"})

        # Legacy representative location must be definition-first/lowest id.
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-symbols-overload-decl")
        row = q["raw_oracle"]["rows"][0]
        row["role"] = "definition"
        recompute_raw_oracle_digest(tampered)
        self.assert_invalid(tampered, {"raw_oracle_mismatch"})

        # UTF-16 line/character positions are re-derived from source bytes.
        tampered = json_clone(report)
        cap = find_query_result(tampered, "s-symbols-unicode")["capture"]
        cap["payload"]["symbols"][0]["start_character"] += 1
        self.assert_invalid(tampered, {"payload_mismatch"})

        # Substring budget ordinal/counter inconsistency rejected.
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-substr-density")
        q["raw_oracle"]["matches_within_scan_budget"] = 1
        recompute_raw_oracle_digest(tampered)
        self.assert_invalid(tampered, {"raw_oracle_mismatch"})

        # Qualified raw oracle ordering / top-k / work.
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-qual-density-first")
        q["raw_oracle"]["ordered_exact_matches"][0]["ordinal"] = 999999
        recompute_raw_oracle_digest(tampered)
        self.assert_invalid(tampered, {"raw_oracle_mismatch"})

        tampered = json_clone(report)
        q = find_query_result(tampered, "s-qual-overload-k100")
        q["oracle"]["oracle_work"]["matches_seen"] = 1
        self.assert_invalid(tampered, {"oracle_mismatch"})

        tampered = json_clone(report)
        q = find_query_result(tampered, "s-qual-overload-k20")
        work = q["capture"]["payload"]["work"]
        work["entries_returned"] = 1
        self.assert_invalid(tampered, {"payload_mismatch"})

        tampered = json_clone(report)
        q = find_query_result(tampered, "s-qual-overload-k20")
        for ev in q["requests"]:
            ev["work"]["scanned_rows"] = 1
        recompute_summaries(tampered)
        self.assert_invalid(tampered, {"work_mismatch"})

        # Location candidate ordering / line-col validation.
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-loc-overload")
        if q["raw_oracle"]["candidates"]:
            q["raw_oracle"]["candidates"][0]["line"] += 1
            recompute_raw_oracle_digest(tampered)
            self.assert_invalid(
                tampered,
                {"payload_mismatch", "raw_oracle_mismatch", "oracle_mismatch"},
            )

    def test_negative_partial_outcome_result_count_and_summary_tamper(self):
        report = self.synth_report
        cases = [
            ("s-symbols-hot", "partial", False, {"outcome_mismatch"}),
            ("s-substr-hot-k20", "complete", True, {"outcome_mismatch"}),
            ("s-substr-hot-k20", "truncated", False, {"outcome_mismatch"}),
            ("s-substr-space", "empty", False, {"outcome_mismatch"}),
            ("s-qual-density-outside", "outcome", "complete", {"outcome_mismatch"}),
            ("s-qual-missing-unqualified", "outcome", "complete", {"outcome_mismatch"}),
            ("s-symbols-rare", "result_count", 0, {"payload_mismatch"}),
            ("s-loc-unknown", "result_count", 1, {"payload_mismatch"}),
        ]
        for qid, field, value, codes in cases:
            with self.subTest(qid=qid, field=field):
                tampered = json_clone(report)
                q = find_query_result(tampered, qid)
                for ev in q["requests"]:
                    ev[field] = value
                recompute_summaries(tampered)
                self.assert_invalid(tampered, codes)

        # No-hit vs partial-empty with oracle matches are kept distinct.
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-substr-space")
        self.assertTrue(q["recall"]["partial_empty_with_oracle_matches"])
        tampered_q = q
        tampered_q["oracle"]["expected_outcome"] = "complete"
        self.assert_invalid(tampered, {"oracle_mismatch"})

        # Body=0, oversized/negative latency, and over-deadline rejected even
        # after recomputed summaries.
        for mutate, code in (
            (lambda ev: ev.__setitem__("body_bytes", 0), "event_invalid"),
            (lambda ev: ev.__setitem__("body_bytes", -1), "event_invalid"),
            (lambda ev: ev.__setitem__("latency_ms", 9_999_999.0), "event_invalid"),
            (lambda ev: ev.__setitem__("latency_ms", -1.0), "event_invalid"),
            (lambda ev: ev.__setitem__("latency_ms", float("nan")), "event_invalid"),
        ):
            with self.subTest(mutate=mutate):
                tampered = json_clone(report)
                q = find_query_result(tampered, "s-symbols-rare")
                mutate(q["requests"][0])
                try:
                    recompute_summaries(tampered)
                except Exception:
                    pass
                self.assert_invalid(tampered, {code})

        # Error response body=0 also rejected (all accepted JSON terminal states).
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-loc-unknown")
        q["requests"][0]["body_bytes"] = 0
        recompute_summaries(tampered)
        self.assert_invalid(tampered, {"event_invalid"})

        # Missing/duplicate/cloned requests and cross-query response clone.
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-symbols-rare")
        q["requests"].pop()
        recompute_summaries(tampered)
        self.assert_invalid(tampered, {"request_count_mismatch", "request_missing", "manifest_mismatch"})

        tampered = json_clone(report)
        q = find_query_result(tampered, "s-symbols-rare")
        dup = copy.deepcopy(q["requests"][0])
        q["requests"].append(dup)
        recompute_summaries(tampered)
        self.assert_invalid(tampered, {"request_duplicate"})

        tampered = json_clone(report)
        q1 = find_query_result(tampered, "s-symbols-rare")
        q2 = find_query_result(tampered, "s-symbols-case")
        q1["requests"][1]["response_sha256"] = q2["requests"][1]["response_sha256"]
        recompute_summaries(tampered)
        self.assert_invalid(tampered, {"payload_mismatch"})

        # Out-of-order / missing seq and invalid phase.
        tampered = json_clone(report)
        q = find_query_result(tampered, "s-symbols-rare")
        q["requests"][0]["seq"] = 99
        recompute_summaries(tampered)
        self.assert_invalid(tampered, {"request_missing", "request_duplicate"})

        tampered = json_clone(report)
        q = find_query_result(tampered, "s-symbols-rare")
        q["requests"][0]["phase"] = "cold"
        self.assert_invalid(tampered, {"outcome_mismatch"})

    def test_negative_controls_clone_pin_anchor_and_digest(self):
        report = self.smoke_report
        # Missing/extra control id.
        tampered = json_clone(report)
        tampered["controls"].pop()
        self.assert_invalid(tampered, {"control_mismatch"})
        tampered = json_clone(report)
        dup = copy.deepcopy(tampered["controls"][0])
        tampered["controls"].append(dup)
        self.assert_invalid(tampered, {"control_mismatch"})
        # Clone a control under another id while retaining its canonical content.
        tampered = json_clone(report)
        src = find_control(tampered, "wrong_pin_symbols_legacy")
        clone = copy.deepcopy(src)
        clone["control_id"] = "wrong_pin_symbols_prefix"
        tampered["controls"] = [
            c for c in tampered["controls"] if c["control_id"] != clone["control_id"]
        ]
        tampered["controls"].append(clone)
        self.assert_invalid(tampered, {"control_mismatch"})
        # Wrong pin/route/params anchor.
        tampered = json_clone(report)
        ctrl = find_control(tampered, "wrong_pin_symbols_legacy")
        ctrl["params"]["snapshot_id"] = MODULE.WRONG_PIN + "-changed"
        self.assert_invalid(tampered, {"control_mismatch"})
        tampered = json_clone(report)
        ctrl = find_control(tampered, "location_unknown")
        ctrl["params"]["symbol_id"] = "1"
        self.assert_invalid(tampered, {"control_mismatch"})
        tampered = json_clone(report)
        ctrl = find_control(tampered, "cross_generation_location_pin")
        ctrl["params"]["symbol_id"] = "999999"
        self.assert_invalid(tampered, {"control_mismatch"})
        tampered = json_clone(report)
        ctrl = find_control(tampered, "wrong_pin_symbols_legacy")
        ctrl["generation"] = "B"
        self.assert_invalid(tampered, {"control_mismatch"})
        # Observed body=0 / over deadline / digest detached from payload / code.
        for mutate, code in (
            (lambda c: c["observed"].__setitem__("body_bytes", 0), "control_mismatch"),
            (lambda c: c["observed"].__setitem__("latency_ms", 9_999_999.0), "control_mismatch"),
            (lambda c: c["observed"].__setitem__("latency_ms", -1.0), "control_mismatch"),
            (lambda c: c["observed"].__setitem__("response_sha256", "0" * 64), "control_mismatch"),
            (lambda c: c["observed"]["payload"].__setitem__("code", "other"), "control_mismatch"),
            (lambda c: c["observed"]["payload"].__setitem__("retryable", True), "control_mismatch"),
            (lambda c: c["observed"].pop("payload"), "control_mismatch"),
        ):
            tampered = json_clone(report)
            ctrl = find_control(tampered, "location_unknown")
            mutate(ctrl)
            self.assert_invalid(tampered, {code})

    def test_negative_identity_index_environment_allowlist_and_leak(self):
        report = self.smoke_report
        # Identity fields and fingerprint/rebinding.
        tampered = json_clone(report)
        tampered["identity"]["repo_dirty"] = "true"
        self.assert_invalid(tampered, {"identity_mismatch"})
        tampered = json_clone(report)
        tampered["identity"]["binary_sha256"] = "0" * 64
        self.assert_invalid(tampered, {"identity_mismatch"})
        tampered = json_clone(report)
        tampered["identity"]["binary_sha256"] = "0" * 64
        body = {
            k: v
            for k, v in tampered["identity"].items()
            if k != "build_fingerprint_sha256"
        }
        tampered["identity"]["build_fingerprint_sha256"] = MODULE.NAV.canonical_digest(body)
        self.assert_invalid(
            tampered,
            {"binary_mismatch"},
            expect_binary_sha256=BINARY_SHA256,
        )
        tampered = json_clone(report)
        tampered["identity"]["repo_commit"] = "0" * 40
        # Rebind fingerprint too: explicit commit pin still rejects.
        body = {
            k: v
            for k, v in tampered["identity"].items()
            if k != "build_fingerprint_sha256"
        }
        tampered["identity"]["build_fingerprint_sha256"] = MODULE.NAV.canonical_digest(body)
        self.assert_invalid(
            tampered,
            {"commit_mismatch"},
            expect_commit=REPO_COMMIT,
        )
        tampered = json_clone(report)
        tampered["identity"]["harness_sha256"] = "0" * 64
        self.assert_invalid(tampered, {"harness_hash_mismatch"})
        tampered = json_clone(report)
        tampered["identity"]["index_format"] += 1
        self.assert_invalid(tampered, {"identity_mismatch"})
        # Index/build/server resource & scale consistency.
        tampered = json_clone(report)
        tampered["indexes"][0]["read_only_unchanged"] = False
        self.assert_invalid(tampered, {"index_invalid"})
        tampered = json_clone(report)
        tampered["indexes"][0]["index_dir_bytes"] += 1
        self.assert_invalid(tampered, {"index_size_mismatch"})
        tampered = json_clone(report)
        tampered["indexes"][0]["raw_sqlite_symbols"] += 1
        self.assert_invalid(tampered, {"scale_mismatch"})
        tampered = json_clone(report)
        tampered["builds"][0]["facts"]["misses"] += 1
        self.assert_invalid(tampered, {"build_invalid"})
        tampered = json_clone(report)
        tampered["builds"][0]["wall_s"] = 0
        self.assert_invalid(tampered, {"build_invalid"})
        tampered = json_clone(report)
        tampered["servers"][0]["reopened_sequential_pass"] = False
        self.assert_invalid(tampered, {"server_resource_invalid"})
        tampered = json_clone(report)
        rss = tampered["servers"][0]["warm_rss"]
        if rss["sampled"]:
            rss["rss_peak_kb"] += 1
        else:
            rss["sample_count"] = 1
        self.assert_invalid(tampered, {"server_resource_invalid"})
        # Environment shape/type validation.
        tampered = json_clone(report)
        tampered["environment"].pop("kernel")
        self.assert_invalid(tampered, {"schema_error"})
        tampered = json_clone(report)
        tampered["environment"]["cpu_count"] = 0
        self.assert_invalid(tampered, {"schema_error"})
        # Allowlist/private path/custom marker/redaction self-check.
        tampered = json_clone(report)
        tampered["extra_field"] = 1
        self.assert_invalid(tampered, {"unknown_public_field"})
        tampered = json_clone(report)
        tampered["environment"]["platform"] = r"C:\Users\alice\secret"
        self.assert_invalid(tampered, {"private_marker_leak"})
        tampered = json_clone(report)
        tampered["environment"]["platform"] = "/home/alice/secret"
        self.assert_invalid(tampered, {"private_marker_leak"})
        tampered = json_clone(report)
        tampered["limitations"].append("TOP-SECRET-SYM-SCALE-MARKER")
        self.assert_invalid(
            tampered,
            {"private_marker_leak"},
            forbidden_markers=["TOP-SECRET-SYM-SCALE-MARKER"],
        )
        tampered = json_clone(report)
        tampered["redaction"]["self_check"] = "failed"
        self.assert_invalid(tampered, {"allowlist_violation"})
        # Smoke A/B generation pin/cross generation mismatch.
        tampered = json_clone(report)
        tampered["corpus"]["generations"][0]["pin"] = tampered["corpus"]["generations"][1]["pin"]
        self.assert_invalid(tampered, {"identity_mismatch", "corpus_invalid", "corpus_digest_mismatch"})

    def test_negative_synthetic_coordinated_scale_and_1m_fabrication(self):
        report = self.synth_report
        # Coordinated corpus+raw+index+bindings symbols tamper without changing
        # the declared symbol target: still rejected.
        tampered = json_clone(report)
        for gen in tampered["corpus"]["generations"]:
            raw = gen["raw_sqlite"]
            raw["symbols"] += 1
            if raw["symbols_by_kind"]:
                raw["symbols_by_kind"][0]["count"] += 1
            gen["files"] = gen["files"]
        tampered["corpus"]["symbols"] += 1
        for idx in tampered["indexes"]:
            idx["symbols"] += 1
            idx["manifest_symbols"] += 1
            idx["raw_sqlite_symbols"] += 1
        for b in tampered["query_manifest"]["bindings"]["generations"]:
            b["symbols"] += 1
        tampered["query_manifest"]["bindings"]["corpus_symbols"] += 1
        recompute_manifest_digest(tampered)
        recompute_raw_oracle_digest(tampered)
        self.assert_invalid(tampered, {"scale_mismatch"})

        # Pretend the 10k archive is a 1M result by rewriting generator target
        # metadata: verifier must reject scale mismatch, never accept a
        # fabricated 1M measurement.
        tampered = json_clone(report)
        layout1m = MODULE.synthetic_layout(1_000_000)
        tampered["corpus"]["generator"].update(
            {
                "target_symbols": 1_000_000,
                "files_requested": layout1m["files"],
                "special_files": layout1m["special_files"],
                "special_symbols": layout1m["special_symbols"],
                "bulk_files": layout1m["bulk_files"],
                "bulk_symbols_per_file": layout1m["bulk_symbols_per_file"],
                "fill_symbols": layout1m["fill_symbols"],
            }
        )
        self.assert_invalid(tampered, {"scale_mismatch", "corpus_invalid", "corpus_digest_mismatch"})

        # Linux archive provenance/file tamper rejected.
        linux = json.loads(ARCHIVE_LINUX.read_text(encoding="utf-8"))
        tampered = json_clone(linux)
        tampered["corpus"]["upstream"]["files"][0]["sha256"] = "0" * 64
        self.assert_invalid(tampered, {"corpus_invalid"})
        tampered = json_clone(linux)
        tampered["corpus"]["generations"][0]["entries"][0]["text"] += "# tamper"
        self.assert_invalid(tampered, {"corpus_invalid"})


if __name__ == "__main__":
    unittest.main()
