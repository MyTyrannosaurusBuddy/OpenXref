#!/usr/bin/env python3
"""Regression tests for tools/bench-file-path-substring-candidates.py (#259)."""

from __future__ import annotations

import copy
import hashlib
import importlib.util
import json
import math
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOOL = Path(__file__).with_name("bench-file-path-substring-candidates.py")
SPEC = importlib.util.spec_from_file_location("bench_file_path_candidates", TOOL)
MODULE = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(MODULE)

ARCHIVE_DIR = ROOT / "docs" / "data"
ARCHIVE_10K = ARCHIVE_DIR / "file-path-substring-candidates-10k-5ff64bb.results.json"
ARCHIVE_100K = ARCHIVE_DIR / "file-path-substring-candidates-100k-5ff64bb.results.json"
ARCHIVE_LINUX = ARCHIVE_DIR / "file-path-substring-candidates-linux-v6.12-sched-5ff64bb.results.json"
ARCHIVE_SPECIAL = ARCHIVE_DIR / "file-path-substring-candidates-git-special-5ff64bb.results.json"
ARCHIVE_PREFLIGHT = ARCHIVE_DIR / "file-path-substring-candidates-1m-5ff64bb.preflight.json"
BINARY_SHA256 = "d285ebcb5dfcbd7f23e7a6ab54d647b61942f6222f688b4f706d315bf97a2a0d"
BINARY_COMMIT = "5ff64bba277dca20ed3847d1d3c3d84f027dcacc"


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


def find_query(report: dict, qid: str) -> dict:
    for q in report["queries"]:
        if q["query_id"] == qid:
            return q
    raise AssertionError(qid)


def find_manifest_query(report: dict, qid: str) -> dict:
    for q in report["query_manifest"]["queries"]:
        if q["query_id"] == qid:
            return q
    raise AssertionError(qid)


def find_control(report: dict, cid: str) -> dict:
    for c in report["controls"]:
        if c["control_id"] == cid:
            return c
    raise AssertionError(cid)


def json_clone(obj):
    return copy.deepcopy(obj)


def recompute_manifest_digest(report: dict) -> None:
    qm = report["query_manifest"]
    qm["digest_sha256"] = MODULE.canonical_digest(
        {
            "schema_version": qm["schema_version"],
            "queries": qm["queries"],
            "bindings": qm["bindings"],
        }
    )


def recompute_summaries(report: dict) -> None:
    for q in report["queries"]:
        for phase in ("warmup", "warm", "reopened"):
            events = [e for e in q["requests"] if e["phase"] == phase]
            q["summary"][phase] = {
                "n": len(events),
                "errors": sum(1 for e in events if e["outcome"] == "error"),
                "partial": sum(1 for e in events if e["partial"]),
                "empty": sum(1 for e in events if e["empty"]),
                **MODULE.percentile_summary([e["latency_ms"] for e in events]),
            }


def recompute_recall_summary(report: dict) -> None:
    mqs = report["query_manifest"]["queries"]
    by_id = {q["query_id"]: q for q in mqs}

    def agg(items):
        status200 = [x for x in items if x[1]["oracle"]["expected_status"] == 200]
        denom = sum(int(x[1]["oracle"]["candidate_count"]) for x in status200)
        num = sum(int(x[1]["candidate"]["candidate_after_filter"]) for x in status200)
        return {
            "query_count": len(items),
            "queries_status_200": len(status200),
            "queries_error": len(items) - len(status200),
            "queries_with_positive_denominator": sum(
                1 for x in status200 if x[1]["oracle"]["candidate_count"] > 0
            ),
            "oracle_candidate_denominator": denom,
            "candidate_after_filter_numerator": num,
            "candidate_recall_rate": (num / denom) if denom else None,
            "queries_full_recall": sum(
                1 for x in status200 if x[1]["candidate"]["full_recall"] is True
            ),
            "budget_exhausted_count": sum(
                1 for x in items if x[1]["candidate"]["budget_exhausted"] is True
            ),
            "partial_queries": sum(
                1 for x in status200 if x[1]["oracle"]["expected_complete"] is False
            ),
            "empty_queries": sum(
                1 for x in status200 if x[1]["oracle"]["expected_empty"] is True
            ),
        }

    items = [(by_id[r["query_id"]], r) for r in report["queries"]]
    cats = sorted({mq["category"] for mq in mqs})
    report["recall_summary"] = {
        "overall": agg(items),
        "categories": [
            {"category": c, **agg([x for x in items if x[0]["category"] == c])}
            for c in cats
        ],
    }


def sample_row(path: str, lang: str = "c", size: int = 10, mtime: int = 1) -> dict:
    return {"path": path, "lang": lang, "size": size, "mtime": mtime}


class OracleCandidateUnitTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="file-candidates-unit-"))

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_ascii_literal_like_parity_against_sqlite_and_candidate_full_recall(self):
        paths = [
            "root.c",
            "same/a/dup.c",
            "same/b/dup.c",
            "same/deep/x/y/dup.c",
            "case/File.c",
            "case/lower/file.c",
            "special/space dir/a b.c",
            "special/space dir/a  b.c",
            "special/plus/a+b.c",
            "special/plus/a b.c",
            "special/pct/100%_x.c",
            "special/wild/a_b.c",
            "special/wild/aXb.c",
            "special/back\\slash/a\\b.c",
            "unicode/nfc/caf\u00e9.c",
            "unicode/nfd/cafe\u0301.c",
            "unicode/case/\u00e9clair.c",
            "unicode/\u4e2d\u6587/\u6587\u4ef6.c",
            "unicode/emoji/\U0001F680/rocket\U0001F680.c",
        ]
        rows = sorted(
            [sample_row(p, "other" if p.endswith(".txt") else "c", len(p.encode()), 1000 + i)
             for i, p in enumerate(paths)],
            key=lambda r: r["path"].encode("utf-8"),
        )
        db = self.tmp / "unit.sqlite"
        conn = sqlite3.connect(db)
        conn.execute(
            "CREATE TABLE files(id INTEGER PRIMARY KEY, path TEXT, lang TEXT, size INTEGER, mtime INTEGER, path_key TEXT UNIQUE)"
        )
        conn.executemany(
            "INSERT INTO files(path,lang,size,mtime,path_key) VALUES(?,?,?,?,?)",
            [(r["path"], r["lang"], r["size"], r["mtime"], r["path"]) for r in rows],
        )
        conn.commit()
        queries = [
            "", "a", "Q", "dup.c", "FILE.C", "file.c", "space dir", "a b",
            "a  b", "a+b", "100%_", "a_b", "a\\b", "back\\slash",
            "same/a/dup", "caf\u00e9", "cafe\u0301", "CAF\u00c9", "\u00e9clair",
            "\u00c9clair", "\u4e2d\u6587", "\U0001F680", "zzz_absent",
            "alpha\x00suffix", "\x00",
        ]
        for qid, q in enumerate(queries):
            expected = MODULE.oracle_files_query(rows, {"path": q, "limit": 50}, "pin-1")
            like = MODULE.sql_like_pattern_for_path(q)
            sql_rows = [
                {"path": r[0], "lang": r[1], "size": int(r[2]), "mtime": int(r[3])}
                for r in conn.execute(
                    MODULE.SQL_FILES_LEGACY, (like, 51)
                ).fetchall()
            ]
            self.assertEqual(
                expected["payload"]["files"],
                sql_rows[:50],
                f"oracle != sqlite for query {q!r}",
            )
            self.assertEqual(expected["candidate_count"], len(sql_rows))
            # Empty/offset checks against direct SQL total count omitted here.
            cand = MODULE.CandidatePathIndex(rows)
            payload, work, matches = cand.query({"path": q, "limit": 50}, "pin-1")
            self.assertEqual(payload, expected["payload"])
            self.assertEqual(matches, expected["candidate_count"])
            self.assertEqual(work["candidate_after_filter"], expected["candidate_count"])
            self.assertFalse(work["budget_exhausted"])
            if q == "" or "\x00" in q or len(q.encode("utf-8")) < 3:
                self.assertEqual(work["strategy"], "full_path_fallback")
                self.assertIsNotNone(work["fallback_reason"])
            elif q.startswith("zzz"):
                self.assertEqual(work["strategy"], "trigram_candidate")
                self.assertEqual(work["candidate_before_filter"], 0)
        conn.close()

    def test_deep_offset_limit_clamp_order_and_hard_cap(self):
        rows = [
            sample_row(f"dir{i % 10}/file_{i:05d}.c", "c", i, i)
            for i in range(10002)
        ]
        rows.sort(key=lambda r: r["path"].encode("utf-8"))
        # offset 9998 limit 1 -> next_offset 9999, more rows remain.
        e = MODULE.oracle_files_query(rows, {"path": "", "limit": 1, "offset": 9998}, "p")
        self.assertEqual(e["status"], 200)
        self.assertEqual(len(e["payload"]["files"]), 1)
        self.assertEqual(e["payload"]["next_offset"], 9999)
        self.assertIs(e["payload"]["complete"], False)
        # offset 10000 limit 20 -> two remaining, complete true, next_offset null.
        e = MODULE.oracle_files_query(rows, {"path": "", "limit": 20, "offset": 10000}, "p")
        self.assertEqual(len(e["payload"]["files"]), 2)
        self.assertIs(e["payload"]["complete"], True)
        self.assertIsNone(e["payload"]["next_offset"])
        # offset 10001 -> typed 400 before SQL.
        e = MODULE.oracle_files_query(rows, {"path": "", "limit": 20, "offset": 10001}, "p")
        self.assertEqual((e["status"], e["error_code"], e["candidate_count"]), (400, "bad_request", 0))
        # Hard cap: has_more but offset+returned > 10000 -> next_offset null,
        # complete=false.
        e = MODULE.oracle_files_query(rows, {"path": "", "limit": 1, "offset": 10000}, "p")
        self.assertEqual(e["status"], 200)
        self.assertEqual(len(e["payload"]["files"]), 1)
        self.assertIs(e["payload"]["complete"], False)
        self.assertIsNone(e["payload"]["next_offset"])
        # Default limit 100 and clamp 0 -> 1 / 999 -> 500.
        self.assertEqual(len(MODULE.oracle_files_query(rows, {"path": ""}, "p")["payload"]["files"]), 100)
        self.assertEqual(len(MODULE.oracle_files_query(rows, {"path": "", "limit": 0}, "p")["payload"]["files"]), 1)
        self.assertEqual(len(MODULE.oracle_files_query(rows, {"path": "", "limit": 999}, "p")["payload"]["files"]), 500)
        # ORDER BY path is UTF-8 byte order.
        got = [f["path"] for f in MODULE.oracle_files_query(rows, {"path": "file_", "limit": 500}, "p")["payload"]["files"]]
        self.assertEqual(got, sorted(got, key=lambda x: x.encode("utf-8")))

    def test_query_matrix_coverage_required_categories(self):
        for name, specs in (
            ("synthetic", MODULE.synthetic_query_specs()),
            ("linux", MODULE.linux_query_specs()),
            ("special", MODULE.special_query_specs("A")),
        ):
            self.assertTrue(specs, name)
            self.assertEqual(len({s["query_id"] for s in specs}), len(specs))
            self.assertTrue(all(s["params"].get("path") is not None for s in specs))
        syn = {s["query_id"] for s in MODULE.synthetic_query_specs()}
        for required in (
            "s-files-empty-all", "s-files-short-a", "s-files-short-nohit",
            "s-files-long-deep", "s-files-dense-src", "s-files-no-hit-long",
            "s-files-case-upper-query", "s-files-nfc", "s-files-nfd",
            "s-files-space", "s-files-plus", "s-files-pct", "s-files-underscore",
            "s-files-backslash-nohit", "s-files-cross-slash", "s-files-emoji-nohit",
            "s-files-empty-deep-9998-k1", "s-files-empty-offset-10000",
            "s-files-offset-10001-error", "s-files-default-limit",
            "s-files-clamp-limit-0", "s-files-clamp-limit-999",
            "s-files-hardcap-next-offset",
        ):
            self.assertIn(required, syn)
        sp = {s["query_id"] for s in MODULE.special_query_specs("A")}
        for required in (
            "a-files-space", "a-files-double-space", "a-files-plus",
            "a-files-pct", "a-files-underscore", "a-files-backslash",
            "a-files-backslash-a-b", "a-files-nfc", "a-files-nfd",
            "a-files-unicode-case-lower", "a-files-unicode-case-upper",
            "a-files-chinese", "a-files-emoji", "a-files-rename-old",
            "a-files-rename-new", "a-files-same-path", "a-files-added-extra",
        ):
            self.assertIn(required, sp)

    def test_preflight_1m_only_no_fabricated_report(self):
        out = self.tmp / "preflight-out"
        fake_bin = self.tmp / "missing-binary"
        proc = subprocess.run(
            [
                sys.executable, str(TOOL), "run", "--fixture", "synthetic",
                "--files", "1000000", "--out", str(out), "--binary", str(fake_bin),
                "--force",
            ],
            capture_output=True, text=True, check=False, timeout=120,
        )
        self.assertEqual(proc.returncode, 2, proc.stderr)
        preflight = json.loads((out / "preflight.json").read_text(encoding="utf-8"))
        self.assertEqual(preflight["kind"], "openxref-file-path-candidates-preflight")
        self.assertEqual(preflight["status"], "preflight_only")
        self.assertIs(preflight["executed"], False)
        self.assertIs(preflight["allow_1m"], False)
        self.assertEqual(preflight["files_requested"], 1_000_000)
        self.assertTrue(any("--allow-1m" in b for b in preflight["blockers"]))
        self.assertFalse((out / "report.json").exists())
        MODULE.check_public_allowlist_and_redaction(preflight, [str(self.tmp)])
        cli = subprocess.run(
            [sys.executable, str(TOOL), "preflight", "--files", "1000000"],
            capture_output=True, text=True, check=False, timeout=60,
        )
        self.assertIn(cli.returncode, (0, 1))
        parsed = json.loads(cli.stdout)
        self.assertEqual(parsed["status"], "preflight_only")
        self.assertIs(parsed["executed"], False)
        self.assertNotIn("queries", parsed)


class GuardAndProtectedFileTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="file-candidates-guard-"))

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_output_guard_marker_force_and_atomic_write(self):
        harness = "a" * 64
        for path, code in (
            (ROOT / "should-not-exist-file-candidates", "output_inside_repository"),
            (ROOT.parent, "output_repo_ancestor"),
            (Path.home(), "output_home_directory"),
            (Path(Path.home().anchor), "output_filesystem_root"),
        ):
            with self.assertRaises(MODULE.BenchError) as ctx:
                MODULE.prepare_output_directory(path, ROOT, harness)
            self.assertEqual(ctx.exception.code, code)
        plain = self.tmp / "file"
        plain.write_text("x", encoding="utf-8")
        with self.assertRaises(MODULE.BenchError) as ctx:
            MODULE.prepare_output_directory(plain, ROOT, harness)
        self.assertEqual(ctx.exception.code, "output_not_directory")

        out = self.tmp / "marked"
        MODULE.prepare_output_directory(out, ROOT, harness)
        marker = json.loads((out / MODULE.OUTPUT_MARKER_NAME).read_text(encoding="utf-8"))
        self.assertEqual(marker["kind"], MODULE.OUTPUT_MARKER_KIND)
        (out / "sentinel").write_text("keep", encoding="utf-8")
        with self.assertRaises(MODULE.BenchError) as ctx:
            MODULE.prepare_output_directory(out, ROOT, harness)
        self.assertEqual(ctx.exception.code, "output_exists")
        MODULE.prepare_output_directory(out, ROOT, harness, allow_existing_marked=True)
        self.assertTrue((out / "sentinel").exists())
        MODULE.prepare_output_directory(out, ROOT, harness, force=True)
        self.assertFalse((out / "sentinel").exists())

        bare = self.tmp / "bare"
        bare.mkdir()
        (bare / "keep").write_text("keep", encoding="utf-8")
        with self.assertRaises(MODULE.BenchError) as ctx:
            MODULE.prepare_output_directory(bare, ROOT, harness, force=True)
        self.assertEqual(ctx.exception.code, "output_marker_missing")
        self.assertEqual((bare / "keep").read_text(encoding="utf-8"), "keep")

        # Hardlink marker rejected, external sentinel untouched.
        sentinel = self.tmp / "external"
        sentinel.write_text("do-not-touch", encoding="utf-8")
        hard = self.tmp / "hard"
        hard.mkdir()
        try:
            os.link(sentinel, hard / MODULE.OUTPUT_MARKER_NAME)
        except OSError:
            pass
        else:
            with self.assertRaises(MODULE.BenchError) as ctx:
                MODULE.prepare_output_directory(hard, ROOT, harness, force=True)
            self.assertEqual(ctx.exception.code, "output_marker_invalid")
            self.assertEqual(sentinel.read_text(encoding="utf-8"), "do-not-touch")

        # Atomic write rejects hardlink target and preserves bytes.
        wd = self.tmp / "writes"
        wd.mkdir()
        target = wd / "report.json"
        target.write_text("original", encoding="utf-8")
        os.link(target, wd / "report-link.json")
        with self.assertRaises(MODULE.BenchError) as ctx:
            MODULE.write_json_atomic(target, {"x": 1})
        self.assertEqual(ctx.exception.code, "output_target_hardlink")
        self.assertEqual(target.read_text(encoding="utf-8"), "original")
        positive = wd / "positive.json"
        MODULE.write_json_atomic(positive, {"ok": True})
        self.assertEqual(json.loads(positive.read_text(encoding="utf-8")), {"ok": True})
        # Symlink output path when supported.
        real = self.tmp / "real-dir"
        real.mkdir()
        link = self.tmp / "link-dir"
        try:
            link.symlink_to(real, target_is_directory=True)
        except (OSError, NotImplementedError):
            pass
        else:
            with self.assertRaises(MODULE.BenchError) as ctx:
                MODULE.prepare_output_directory(link, ROOT, harness, force=True)
            self.assertEqual(ctx.exception.code, "output_symlink")

    def test_existing_tools_and_docs_data_bytes_unchanged(self):
        proc = subprocess.run(
            [
                "git", "-C", str(ROOT), "ls-tree", "-r", "--name-only", "HEAD",
                "docs/data",
            ],
            capture_output=True, check=False, timeout=60,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr.decode("utf-8", "replace"))
        paths = [p for p in proc.stdout.decode("utf-8").splitlines() if p]
        tools_proc = subprocess.run(
            [
                "git", "-C", str(ROOT), "ls-tree", "-r", "--name-only", "HEAD",
                "tools",
            ],
            capture_output=True, check=False, timeout=60,
        )
        self.assertEqual(tools_proc.returncode, 0)
        for rel in tools_proc.stdout.decode("utf-8").splitlines():
            name = rel.rsplit("/", 1)[-1]
            if rel.startswith("tools/") and (
                name.startswith("bench-") or name.startswith("test_bench_")
            ) and name.endswith(".py"):
                paths.append(rel)
        self.assertTrue(any(p.startswith("docs/data/") for p in paths))
        self.assertIn("tools/bench-navigation-scale.py", paths)
        self.assertIn("tools/bench-symbol-navigation-scale.py", paths)
        self.assertIn("tools/bench-candidate-order.py", paths)
        for rel in paths:
            blob = subprocess.run(
                ["git", "-C", str(ROOT), "cat-file", "blob", f"HEAD:{rel}"],
                capture_output=True, check=False, timeout=60,
            )
            self.assertEqual(blob.returncode, 0, rel)
            checkout = (ROOT / rel).read_bytes()
            self.assertIn(
                checkout,
                (blob.stdout, blob.stdout.replace(b"\n", b"\r\n")),
                f"existing protected file bytes changed: {rel}",
            )


class ArchiveTests(unittest.TestCase):
    def test_archived_reports_verify_all_and_scale(self):
        for path in (ARCHIVE_10K, ARCHIVE_100K, ARCHIVE_LINUX, ARCHIVE_SPECIAL, ARCHIVE_PREFLIGHT):
            self.assertTrue(path.is_file(), path)
        expected = [
            (ARCHIVE_10K, "synthetic", 1, 33, 726),
            (ARCHIVE_100K, "synthetic", 1, 33, 726),
            (ARCHIVE_LINUX, "linux", 1, 10, 220),
            (ARCHIVE_SPECIAL, "special", 2, 52, 1144),
        ]
        for path, fixture, gens, qcount, reqs in expected:
            with self.subTest(name=path.name):
                report = json.loads(path.read_text(encoding="utf-8"))
                summary = MODULE.verify_report(
                    report,
                    expect_binary_sha256=BINARY_SHA256,
                    expect_commit=BINARY_COMMIT,
                )
                self.assertTrue(summary["ok"])
                self.assertEqual(summary["fixture"], fixture)
                self.assertEqual(summary["generations"], gens)
                self.assertEqual(summary["queries_checked"], qcount)
                self.assertEqual(summary["requests_checked"], reqs)
                self.assertGreaterEqual(report["measurement"]["measured_warm_requests"], 20)
                self.assertGreaterEqual(report["measurement"]["offline_measured_repeats"], 20)
                self.assertIs(report["measurement"]["reopened_sequential_pass"], True)
                self.assertEqual(report["recall_summary"]["overall"]["candidate_recall_rate"], 1.0)
                self.assertEqual(report["recall_summary"]["overall"]["budget_exhausted_count"], 0)
                self.assertEqual(
                    report["recall_summary"]["overall"]["queries_full_recall"],
                    report["recall_summary"]["overall"]["queries_status_200"],
                )
                for g in report["corpus"]["generations"]:
                    ci = g["candidate_index"]
                    self.assertGreater(ci["init_ms"], 0)
                    self.assertEqual(ci["persistent_extra_bytes"], 0)
        r10 = json.loads(ARCHIVE_10K.read_text(encoding="utf-8"))
        r100 = json.loads(ARCHIVE_100K.read_text(encoding="utf-8"))
        self.assertEqual(r10["corpus"]["files"], 10_000)
        self.assertEqual(r100["corpus"]["files"], 100_000)
        self.assertEqual(r10["indexes"][0]["files"], 10_000)
        self.assertEqual(r100["indexes"][0]["files"], 100_000)
        linux = json.loads(ARCHIVE_LINUX.read_text(encoding="utf-8"))
        self.assertEqual(linux["corpus"]["files"], 7)
        self.assertEqual(linux["corpus"]["upstream"]["file_count"], 7)
        special = json.loads(ARCHIVE_SPECIAL.read_text(encoding="utf-8"))
        self.assertEqual(special["corpus"]["special_variant"], "posix-backslash")
        self.assertEqual(
            special["corpus"]["generations"][0]["files"],
            34,
        )
        hit = find_query(special, "a-files-backslash-a-b")
        self.assertEqual(hit["oracle"]["expected_result_count"], 1)
        self.assertEqual(
            hit["capture"]["payload"]["files"][0]["path"],
            "special/back\\slash/a\\b.c",
        )
        self.assertEqual(find_query(special, "a-files-unicode-case-upper")["oracle"]["expected_result_count"], 0)
        self.assertEqual(find_query(special, "a-files-nfd")["oracle"]["expected_result_count"], 1)
        self.assertEqual(find_query(special, "a-files-nfc")["oracle"]["expected_result_count"], 1)
        preflight = json.loads(ARCHIVE_PREFLIGHT.read_text(encoding="utf-8"))
        self.assertEqual(preflight["status"], "preflight_only")
        self.assertIs(preflight["executed"], False)
        self.assertIs(preflight["allow_1m"], False)
        self.assertEqual(preflight["files_requested"], 1_000_000)
        self.assertNotIn("queries", preflight)
        MODULE.check_public_allowlist_and_redaction(preflight, [])

    def test_archived_coordinated_scale_and_1m_fabrication_rejected(self):
        report = json.loads(ARCHIVE_10K.read_text(encoding="utf-8"))
        tampered = json_clone(report)
        tampered["corpus"]["files"] = 100_000
        with self.assertRaises(MODULE.VerificationError) as ctx:
            MODULE.verify_report(tampered)
        self.assertEqual(ctx.exception.code, "scale_mismatch")

        tampered = json_clone(report)
        tampered["corpus"]["generator"]["files_requested"] = 1_000_000
        with self.assertRaises(MODULE.VerificationError) as ctx:
            MODULE.verify_report(tampered)
        self.assertIn(ctx.exception.code, {"scale_mismatch", "corpus_invalid"})

    def test_archived_real_scale_positive_fake_work_counts_rejected(self):
        for path in (ARCHIVE_10K, ARCHIVE_100K):
            report = json.loads(path.read_text(encoding="utf-8"))
            qid = "s-files-no-hit-long"
            actual = find_query(report, qid)["baseline_sql"]
            self.assertGreater(actual["progress_ticks"], 1)
            self.assertGreater(actual["vm_steps"], 1)
            for field in ("progress_ticks", "vm_steps"):
                tampered = json_clone(report)
                find_query(tampered, qid)["baseline_sql"][field] = 1
                with self.subTest(name=path.name, field=field):
                    with self.assertRaises(MODULE.VerificationError) as ctx:
                        MODULE.verify_report(tampered)
                    self.assertEqual(ctx.exception.code, "baseline_sql_invalid")
            tampered = json_clone(report)
            q = find_query(tampered, qid)
            q["baseline_sql"]["progress_ticks"] = 1
            q["baseline_sql"]["vm_steps"] = 1
            with self.assertRaises(MODULE.VerificationError) as ctx:
                MODULE.verify_report(tampered)
            self.assertEqual(ctx.exception.code, "baseline_sql_invalid")
            # A value above rows_returned (0) but below the frozen full-scan
            # row lower bound must also be rejected.
            tampered = json_clone(report)
            q = find_query(tampered, qid)
            q["baseline_sql"]["progress_ticks"] = 100
            q["baseline_sql"]["vm_steps"] = 100
            with self.assertRaises(MODULE.VerificationError) as ctx:
                MODULE.verify_report(tampered)
            self.assertEqual(ctx.exception.code, "baseline_sql_invalid")

    def test_archived_scan_plan_requires_plain_full_table_scan(self):
        report = json.loads(ARCHIVE_10K.read_text(encoding="utf-8"))
        for plan in (
            ["SCAN files USING INDEX idx", "USE TEMP B-TREE FOR ORDER BY"],
            ["SEARCH files USING INDEX idx", "USE TEMP B-TREE FOR ORDER BY"],
            ["SCAN files", "USE TEMP B-TREE FOR ORDER BY extra"],
        ):
            tampered = json_clone(report)
            find_query(tampered, "s-files-no-hit-long")["baseline_sql"]["plan"] = plan
            with self.subTest(plan=plan):
                with self.assertRaises(MODULE.VerificationError) as ctx:
                    MODULE.verify_report(tampered)
                self.assertEqual(ctx.exception.code, "baseline_sql_invalid")


class RealGitVerifierTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.binary = find_binary()
        if cls.binary is None:
            raise unittest.SkipTest("XREF_BIN / release binary not found for real Git/TCP test")
        if subprocess.run(["git", "--version"], capture_output=True, check=False, timeout=30).returncode != 0:
            raise unittest.SkipTest("git not found")
        cls.tmp = Path(tempfile.mkdtemp(prefix="file-candidates-real-"))
        cls.out = cls.tmp / "special-out"
        proc = subprocess.run(
            [
                sys.executable, str(TOOL), "run", "--fixture", "special",
                "--out", str(cls.out), "--binary", cls.binary,
                "--samples", "20", "--warmup", "1", "--reopened", "1",
                "--offline-samples", "20", "--offline-warmup", "1",
                "--http-timeout", "30", "--server-timeout", "120",
                "--command-timeout", "300", "--force", "--keep",
            ],
            capture_output=True, text=True, check=False, timeout=360,
        )
        if proc.returncode != 0:
            raise AssertionError(f"special run failed: {proc.stderr}\n{proc.stdout}")
        cls.report = json.loads((cls.out / "report.json").read_text(encoding="utf-8"))
        cls.verify_summary = MODULE.verify_report(cls.report)

    @classmethod
    def tearDownClass(cls):
        if hasattr(cls, "tmp"):
            shutil.rmtree(cls.tmp, ignore_errors=True)

    def assert_invalid(self, report, codes, **kwargs):
        with self.assertRaises(MODULE.VerificationError) as ctx:
            MODULE.verify_report(report, **kwargs)
        self.assertIn(ctx.exception.code, set(codes), ctx.exception.message)
        return ctx.exception

    def test_real_git_tcp_special_verify_git_isolation_and_http_core(self):
        self.assertTrue(self.verify_summary["ok"])
        report = self.report
        self.assertEqual(report["status"], "success")
        self.assertEqual(report["identity"]["repo_dirty"], "false")
        variant = report["corpus"]["special_variant"]
        self.assertIn(variant, MODULE.SPECIAL_VARIANTS)
        gens = {g["label"]: g for g in report["corpus"]["generations"]}
        self.assertEqual(set(gens), {"A", "B"})
        self.assertNotEqual(gens["A"]["pin"], gens["B"]["pin"])
        self.assertEqual(gens["A"]["commit"], MODULE.SPECIAL_EXPECTED_COMMITS[variant]["A"])
        self.assertEqual(gens["B"]["commit"], MODULE.SPECIAL_EXPECTED_COMMITS[variant]["B"])
        for g in gens.values():
            self.assertIs(g["git_dirty_before"], False)
            self.assertIs(g["git_dirty_after"], False)
            self.assertIs(g["worktree_unchanged"], True)
            self.assertEqual(g["raw_sqlite"]["files"], g["files"])
        # Real Git repo in scratch stays clean and worktree digest unchanged.
        repo = self.out / "scratch" / "git-repo"
        self.assertEqual(MODULE.git_status_porcelain(repo), "")
        # Backslash path actual hit only on posix variant; windows-safe variant
        # still tests literal backslash query has zero matches.
        if variant == MODULE.SPECIAL_VARIANT_POSIX:
            q = find_query(report, "a-files-backslash-a-b")
            self.assertEqual(q["oracle"]["expected_result_count"], 1)
            self.assertEqual(q["candidate"]["strategy"], "trigram_candidate")
        else:
            q = find_query(report, "a-files-backslash-a-b")
            self.assertEqual(q["oracle"]["expected_result_count"], 0)
            self.assertEqual(gens["A"]["raw_sqlite"]["literal_backslash_paths"], 0)
        # Unicode normalization/case sensitivity, adjacent special paths, rename.
        self.assertEqual(find_query(report, "a-files-nfc")["capture"]["payload"]["files"][0]["path"],
                         "unicode/nfc/caf\u00e9.c")
        self.assertEqual(find_query(report, "a-files-nfd")["capture"]["payload"]["files"][0]["path"],
                         "unicode/nfd/cafe\u0301.c")
        self.assertEqual(find_query(report, "a-files-unicode-case-upper")["oracle"]["expected_result_count"], 0)
        self.assertEqual(find_query(report, "a-files-unicode-case-lower")["oracle"]["expected_result_count"], 1)
        self.assertEqual(find_query(report, "a-files-double-space")["oracle"]["expected_result_count"], 1)
        self.assertEqual(find_query(report, "a-files-rename-old")["capture"]["payload"]["files"][0]["path"],
                         "rename/old_name.c")
        self.assertEqual(find_query(report, "b-files-rename-old")["oracle"]["expected_result_count"], 0)
        self.assertEqual(find_query(report, "b-files-rename-new")["capture"]["payload"]["files"][0]["path"],
                         "rename/new_name.c")
        a_same = find_query(report, "a-files-same-path")["capture"]["payload"]["files"][0]
        b_same = find_query(report, "b-files-same-path")["capture"]["payload"]["files"][0]
        self.assertEqual(a_same["path"], b_same["path"])
        self.assertNotEqual(a_same["size"], b_same["size"])
        self.assertNotEqual(a_same["mtime"], b_same["mtime"])
        # HTTP capture == independent oracle == offline SQL == candidate; full recall.
        for q in report["queries"]:
            self.assertFalse(q["candidate"]["budget_exhausted"])
            if q["oracle"]["expected_status"] == 200:
                self.assertEqual(q["capture"]["payload"]["snapshot_id"], gens[
                    find_manifest_query(report, q["query_id"])["generation"]
                ]["pin"])
                if q["oracle"]["candidate_count"] > 0:
                    self.assertEqual(q["candidate"]["candidate_recall"], 1.0)
                else:
                    self.assertIsNone(q["candidate"]["candidate_recall"])
                self.assertTrue(q["candidate"]["full_recall"])
                self.assertEqual(
                    q["candidate"]["rows_sha256"],
                    q["oracle"]["expected_payload_sha256"],
                )
                self.assertEqual(
                    q["baseline_sql"]["rows_sha256"],
                    q["oracle"]["expected_payload_sha256"],
                )
                self.assertGreater(q["baseline_sql"]["vm_steps"], 0)
                self.assertGreater(q["baseline_sql"]["progress_ticks"], 0)
            for phase in ("warmup", "warm", "reopened"):
                events = [e for e in q["requests"] if e["phase"] == phase]
                self.assertGreater(len(events), 0)
        self.assertEqual(report["servers"][0]["reopened_sequential_pass"], True)
        for cid in ("wrong_pin_A", "wrong_pin_B", "empty_pin_A", "empty_pin_B",
                    "cross_pin_A_on_B", "cross_pin_B_on_A"):
            ctrl = find_control(report, cid)
            self.assertEqual(ctrl["observed"]["status"], 409)
            self.assertEqual(ctrl["observed"]["code"], "snapshot_mismatch")
            self.assertGreater(ctrl["observed"]["body_bytes"], 0)

    def test_real_git_tcp_nul_truncation_and_literal_neighbors(self):
        base = self.tmp / "nul-fixture"
        repo = base / "repo"
        paths = [
            "a/alpha.txt",
            "b/alpha.txt",
            "c/alpha.txt.bak",
            "pct/end%",
            "pct/x%y.c",
            "under/end_",
            "under/a_b",
            "mix/aXb",
        ]
        posix_only = os.name != "nt"
        if posix_only:
            paths.extend(["back/end\\", "tab/end\t", "space/end "])
        files = {path: f"nul fixture content for {path!r}\n" for path in paths}
        commits, _tree = MODULE.NAV.create_git_fixture(
            repo,
            [{
                "label": "N",
                "files": files,
                "date": "2026-01-07T00:00:00 +0000",
                "message": "nul truncation and literal neighbor fixture",
            }],
        )
        mtimes = {
            path: 1_700_009_000_000 + idx * 1000
            for idx, path in enumerate(sorted(paths, key=lambda p: p.encode("utf-8")))
        }
        src = base / "src"
        MODULE.NAV.materialize_git_tree(repo, commits["N"], src, mtimes)
        self.assertEqual(MODULE.git_status_porcelain(repo), "")
        index_dir = base / "index"
        proc = subprocess.run(
            [self.binary, "index", str(src), "-o", str(index_dir)],
            capture_output=True, check=False, timeout=120,
        )
        self.assertEqual(
            proc.returncode, 0, proc.stderr.decode("utf-8", "replace")[:500]
        )
        pin = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
        sqlite_path = index_dir / "generations" / pin / "index.sqlite"
        rows = MODULE.read_sqlite_files(sqlite_path)
        self.assertEqual(
            [r["path"] for r in rows],
            sorted(paths, key=lambda p: p.encode("utf-8")),
        )
        self.assertEqual({r["path"]: r["mtime"] for r in rows}, mtimes)
        cand = MODULE.CandidatePathIndex(rows)
        expected_counts = [
            ("\x00", len(paths)),
            ("\x00alpha", len(paths)),
            ("alpha.txt\x00suffix", 2),
            ("alpha.txt", 3),
            ("%\x00suffix", 1),
            ("_\x00suffix", 1),
            ("a_b\x00suffix", 1),
            ("x%y.c\x00suffix", 1),
            ("\\\x00suffix", 1 if posix_only else 0),
            ("\t\x00suffix", 1 if posix_only else 0),
            (" \x00suffix", 1 if posix_only else 0),
        ]
        server, port, _health, _started = MODULE.start_server(
            self.binary, index_dir, src, pin,
            timeout=60.0, log_path=base / "serve.log",
        )
        sql_session = MODULE.SqliteReadSession(sqlite_path)
        try:
            for path_query, want_count in expected_counts:
                params = {"path": path_query, "limit": 50, "snapshot_id": pin}
                expected = MODULE.oracle_files_query(rows, params, pin)
                self.assertEqual(expected["status"], 200, repr(path_query))
                self.assertEqual(
                    expected["candidate_count"], want_count, repr(path_query)
                )
                http = MODULE.NAV.http_json_request(
                    port, MODULE.ROUTE, params, timeout=15.0
                )
                self.assertEqual(http["status"], 200, (repr(path_query), http))
                self.assertEqual(http["payload"], expected["payload"], repr(path_query))
                self.assertEqual(
                    MODULE.build_sql_payload(sql_session.conn, params, pin),
                    expected["payload"],
                    repr(path_query),
                )
                payload, work, matches = cand.query(params, pin)
                self.assertEqual(payload, expected["payload"], repr(path_query))
                self.assertEqual(matches, want_count, repr(path_query))
                self.assertEqual(work["candidate_after_filter"], want_count)
                if "\x00" in path_query:
                    self.assertEqual(work["strategy"], "full_path_fallback")
                    self.assertEqual(work["fallback_reason"], "nul_query_byte")
                self.assertFalse(work["budget_exhausted"])
        finally:
            sql_session.close()
            MODULE.NAV.stop_server(server)
        self.assertEqual(MODULE.git_status_porcelain(repo), "")

    def test_no_current_fallback_and_fixed_pin_ignores_current_file(self):
        report = self.report
        scratch = self.out / "scratch"
        index_a = scratch / "index-a"
        pin_a = report["corpus"]["generations"][0]["pin"]
        current = index_a / "CURRENT"
        original = current.read_bytes()
        current.write_bytes(b"bogus-current-pointer-not-loaded\n")
        try:
            proc, port, _h, _s = MODULE.start_server(
                self.binary, index_a, scratch / "src-a", pin_a,
                timeout=60.0, log_path=self.tmp / "tamper-current.log",
            )
            try:
                good = MODULE.NAV.http_json_request(
                    port, MODULE.ROUTE,
                    {"path": "root.c", "snapshot_id": pin_a, "limit": 20},
                    timeout=15.0,
                )
                self.assertEqual(good["status"], 200, good)
                self.assertEqual(good["payload"]["snapshot_id"], pin_a)
                self.assertEqual(good["payload"]["files"][0]["path"], "root.c")
                bad = MODULE.NAV.http_json_request(
                    port, MODULE.ROUTE,
                    {"path": "root.c", "snapshot_id": MODULE.WRONG_PIN, "limit": 20},
                    timeout=15.0,
                )
                self.assertEqual(bad["status"], 409)
                self.assertEqual(bad["payload"]["code"], "snapshot_mismatch")
            finally:
                MODULE.NAV.stop_server(proc)
        finally:
            current.write_bytes(original)

    def test_negative_frozen_matrix_deletion_replacement_and_recall(self):
        report = self.report
        # Delete an entire category group and recompute manifest digest + recall.
        tampered = json_clone(report)
        removed = {
            q["query_id"]
            for q in tampered["query_manifest"]["queries"]
            if q["category"] == "literal_space"
        }
        self.assertTrue(removed)
        tampered["query_manifest"]["queries"] = [
            q for q in tampered["query_manifest"]["queries"]
            if q["query_id"] not in removed
        ]
        tampered["queries"] = [
            q for q in tampered["queries"] if q["query_id"] not in removed
        ]
        recompute_manifest_digest(tampered)
        recompute_recall_summary(tampered)
        self.assert_invalid(tampered, {"manifest_mismatch"})

        tampered = json_clone(report)
        mq = find_manifest_query(tampered, "a-files-nohit")
        mq["params"]["path"] = "root.c"
        recompute_manifest_digest(tampered)
        self.assert_invalid(tampered, {"manifest_mismatch"})

        tampered = json_clone(report)
        tampered["queries"].pop()
        recompute_recall_summary(tampered)
        self.assert_invalid(tampered, {"query_missing", "manifest_mismatch"})

        # Reduced candidate recall / forbidden budget outcome / fake denominator.
        qid = "a-files-dup-basename"
        for mutate, code in (
            (lambda q: q["candidate"].__setitem__("candidate_after_filter", 1), "candidate_invalid"),
            (lambda q: q["candidate"].__setitem__("full_recall", False), "recall_mismatch"),
            (lambda q: q["candidate"].__setitem__("candidate_recall", 0.5), "recall_mismatch"),
            (lambda q: q["candidate"].__setitem__("budget_exhausted", True), "recall_mismatch"),
            (lambda q: q["candidate"].__setitem__("oracle_candidate_count", 99), "recall_mismatch"),
            (lambda q: q["candidate"].__setitem__("rows_sha256", "0" * 64), "recall_mismatch"),
            (lambda q: q["oracle"].__setitem__("candidate_count", 99), "oracle_mismatch"),
        ):
            tampered = json_clone(report)
            q = find_query(tampered, qid)
            mutate(q)
            if "candidate" in q and code == "candidate_invalid":
                recompute_recall_summary(tampered)
            with self.assertRaises(MODULE.VerificationError) as ctx:
                MODULE.verify_report(tampered)
            self.assertIn(ctx.exception.code, {code, "candidate_invalid", "recall_mismatch", "candidate_mismatch"}, ctx.exception.message)

        # Wrong Unicode fold: replace empty upper-case query with lower-case hit.
        tampered = json_clone(report)
        upper = find_query(tampered, "a-files-unicode-case-upper")
        lower = find_query(tampered, "a-files-unicode-case-lower")
        upper["capture"]["payload"] = copy.deepcopy(lower["capture"]["payload"])
        upper["oracle"]["expected_payload_sha256"] = lower["oracle"]["expected_payload_sha256"]
        upper["oracle"]["expected_result_count"] = 1
        upper["oracle"]["expected_empty"] = False
        upper["oracle"]["candidate_count"] = 1
        recompute_recall_summary(tampered)
        self.assert_invalid(tampered, {"oracle_mismatch", "payload_mismatch", "recall_mismatch"})

    def test_negative_sort_metadata_page_utf16_and_events(self):
        report = self.report
        # Reversed/unsorted rows in capture.
        tampered = json_clone(report)
        q = find_query(tampered, "a-files-dup-basename")
        rows = q["capture"]["payload"]["files"]
        if len(rows) >= 2:
            rows[0], rows[1] = rows[1], rows[0]
        self.assert_invalid(tampered, {"payload_mismatch"})
        # Metadata mismatch (mtime/lang/size).
        for key, val in (("mtime", 1), ("lang", "wrong"), ("size", 0)):
            tampered = json_clone(report)
            q = find_query(tampered, "a-files-empty-all")
            q["capture"]["payload"]["files"][0][key] = val
            self.assert_invalid(tampered, {"payload_mismatch"})
        # Wrong page next_offset/complete.
        tampered = json_clone(report)
        q = find_query(tampered, "a-files-empty-all")
        q["capture"]["payload"]["next_offset"] = 100
        q["capture"]["payload"]["complete"] = True
        self.assert_invalid(tampered, {"payload_mismatch"})
        # Body=0 / over deadline / negative latency / summary tamper.
        for mutate in (
            lambda ev: ev.__setitem__("body_bytes", 0),
            lambda ev: ev.__setitem__("body_bytes", -1),
            lambda ev: ev.__setitem__("latency_ms", 9_999_999.0),
            lambda ev: ev.__setitem__("latency_ms", -1.0),
            lambda ev: ev.__setitem__("latency_ms", float("nan")),
        ):
            tampered = json_clone(report)
            q = find_query(tampered, "a-files-empty-all")
            mutate(q["requests"][0])
            try:
                recompute_summaries(tampered)
            except Exception:
                pass
            self.assert_invalid(tampered, {"event_invalid"})
        tampered = json_clone(report)
        find_query(tampered, "a-files-empty-all")["summary"]["warm"]["p50_ms"] += 1
        self.assert_invalid(tampered, {"summary_mismatch"})
        tampered = json_clone(report)
        find_query(tampered, "a-files-empty-all")["summary"]["warm"]["partial"] += 1
        self.assert_invalid(tampered, {"summary_mismatch"})
        # Duplicate/missing/cross-query event clone.
        tampered = json_clone(report)
        q = find_query(tampered, "a-files-empty-all")
        q["requests"].append(copy.deepcopy(q["requests"][0]))
        recompute_summaries(tampered)
        self.assert_invalid(tampered, {"request_duplicate"})
        tampered = json_clone(report)
        q = find_query(tampered, "a-files-empty-all")
        q["requests"].pop()
        recompute_summaries(tampered)
        self.assert_invalid(tampered, {"request_count_mismatch", "request_missing"})
        tampered = json_clone(report)
        q1 = find_query(tampered, "a-files-empty-all")
        q2 = find_query(tampered, "a-files-nfc")
        q1["requests"][1]["response_sha256"] = q2["requests"][1]["response_sha256"]
        recompute_summaries(tampered)
        self.assert_invalid(tampered, {"payload_mismatch"})
        tampered = json_clone(report)
        find_query(tampered, "a-files-empty-all")["requests"][0]["phase"] = "cold"
        self.assert_invalid(tampered, {"outcome_mismatch"})

    def test_negative_baseline_work_candidate_work_and_controls(self):
        report = self.report
        qid = "a-files-dup-basename"
        for mutate, code in (
            (lambda q: q["baseline_sql"].__setitem__("rows_returned", 999), "baseline_sql_invalid"),
            (lambda q: q["baseline_sql"].__setitem__("rows_sha256", "0" * 64), "baseline_sql_invalid"),
            (lambda q: q["baseline_sql"].__setitem__("sql_limit", 1), "baseline_sql_invalid"),
            (lambda q: q["baseline_sql"].__setitem__("vm_steps", 0), "baseline_sql_invalid"),
            (lambda q: q["baseline_sql"].__setitem__("progress_ticks", 0), "baseline_sql_invalid"),
            (lambda q: q["baseline_sql"]["plan"].__setitem__(0, "NO PLAN"), "baseline_sql_invalid"),
            (lambda q: q["baseline_sql"]["summary"].__setitem__("p50_ms", 999.0), "baseline_sql_invalid"),
            (lambda q: q["candidate"].__setitem__("postings_length_sum", 0), "candidate_invalid"),
            (lambda q: q["candidate"].__setitem__("candidate_before_filter", 0), "candidate_invalid"),
            (lambda q: q["candidate"].__setitem__("strategy", "full_path_fallback"), "candidate_invalid"),
            (lambda q: q["candidate"].__setitem__("query_trigram_count", 0), "candidate_invalid"),
            (lambda q: q["candidate"]["summary"].__setitem__("p95_ms", 0.0), "candidate_invalid"),
        ):
            tampered = json_clone(report)
            q = find_query(tampered, qid)
            mutate(q)
            with self.assertRaises(MODULE.VerificationError) as ctx:
                MODULE.verify_report(tampered)
            self.assertIn(ctx.exception.code, {code, "recall_mismatch", "candidate_invalid", "baseline_sql_invalid"}, ctx.exception.message)
        # Unavailable baseline/candidate cannot carry fabricated counts.
        tampered = json_clone(report)
        # Special has no error query; mutate a 200 query to unavailable and verify rejects.
        q = find_query(tampered, qid)
        q["baseline_sql"]["available"] = False
        q["baseline_sql"]["rows_returned"] = 5
        self.assert_invalid(tampered, {"baseline_sql_invalid"})
        tampered = json_clone(report)
        q = find_query(tampered, qid)
        q["candidate"]["available"] = False
        q["candidate"]["candidate_after_filter"] = 100
        self.assert_invalid(tampered, {"candidate_invalid"})

        # Controls clone/pin/anchor/body/latency/digest.
        tampered = json_clone(report)
        tampered["controls"].pop()
        self.assert_invalid(tampered, {"control_mismatch"})
        tampered = json_clone(report)
        src = find_control(tampered, "wrong_pin_A")
        clone = copy.deepcopy(src)
        clone["control_id"] = "wrong_pin_B"
        tampered["controls"] = [c for c in tampered["controls"] if c["control_id"] != "wrong_pin_B"] + [clone]
        self.assert_invalid(tampered, {"control_mismatch"})
        for mutate in (
            lambda c: c["params"].__setitem__("snapshot_id", MODULE.WRONG_PIN + "x"),
            lambda c: c.__setitem__("generation", "B"),
        ):
            tampered = json_clone(report)
            mutate(find_control(tampered, "wrong_pin_A"))
            self.assert_invalid(tampered, {"control_mismatch"})
        for mutate in (
            lambda c: c["observed"].__setitem__("body_bytes", 0),
            lambda c: c["observed"].__setitem__("latency_ms", 9_999_999.0),
            lambda c: c["observed"].__setitem__("latency_ms", -1.0),
            lambda c: c["observed"].__setitem__("response_sha256", "0" * 64),
            lambda c: c["observed"]["payload"].__setitem__("code", "other"),
            lambda c: c["observed"]["payload"].__setitem__("retryable", True),
        ):
            tampered = json_clone(report)
            mutate(find_control(tampered, "wrong_pin_A"))
            self.assert_invalid(tampered, {"control_mismatch"})

    def test_negative_identity_index_env_allowlist_and_git_tamper(self):
        report = self.report
        tampered = json_clone(report)
        tampered["identity"]["repo_dirty"] = "true"
        self.assert_invalid(tampered, {"identity_mismatch"})
        tampered = json_clone(report)
        tampered["identity"]["binary_sha256"] = "0" * 64
        self.assert_invalid(tampered, {"identity_mismatch"})
        tampered = json_clone(report)
        tampered["identity"]["harness_sha256"] = "0" * 64
        self.assert_invalid(tampered, {"harness_hash_mismatch"})
        tampered = json_clone(report)
        tampered["identity"]["binary_sha256"] = "0" * 64
        body = {k: v for k, v in tampered["identity"].items() if k != "build_fingerprint_sha256"}
        tampered["identity"]["build_fingerprint_sha256"] = MODULE.canonical_digest(body)
        self.assert_invalid(tampered, {"binary_mismatch"}, expect_binary_sha256=BINARY_SHA256)
        tampered = json_clone(report)
        tampered["identity"]["repo_commit"] = "0" * 40
        body = {k: v for k, v in tampered["identity"].items() if k != "build_fingerprint_sha256"}
        tampered["identity"]["build_fingerprint_sha256"] = MODULE.canonical_digest(body)
        self.assert_invalid(tampered, {"commit_mismatch"}, expect_commit=BINARY_COMMIT)

        tampered = json_clone(report)
        tampered["indexes"][0]["read_only_unchanged"] = False
        self.assert_invalid(tampered, {"index_invalid"})
        tampered = json_clone(report)
        tampered["indexes"][0]["index_dir_bytes"] += 1
        self.assert_invalid(tampered, {"index_size_mismatch"})
        tampered = json_clone(report)
        tampered["builds"][0]["facts"]["misses"] = 0
        self.assert_invalid(tampered, {"build_invalid"})
        tampered = json_clone(report)
        rss = tampered["servers"][0]["warm_rss"]
        if rss["sampled"]:
            rss["rss_peak_kb"] += 1
        else:
            rss["sample_count"] = 1
        self.assert_invalid(tampered, {"server_resource_invalid"})

        # Git corpus entries/commit/dirty tamper.
        tampered = json_clone(report)
        tampered["corpus"]["generations"][0]["commit"] = "0" * 40
        self.assert_invalid(tampered, {"corpus_invalid"})
        tampered = json_clone(report)
        tampered["corpus"]["generations"][0]["git_dirty_after"] = True
        self.assert_invalid(tampered, {"corpus_invalid"})
        tampered = json_clone(report)
        tampered["corpus"]["generations"][0]["entries"][0]["mtime"] += 1
        self.assert_invalid(tampered, {"corpus_invalid"})
        tampered = json_clone(report)
        tampered["corpus"]["generations"][0]["entries"][0]["text"] += "tamper"
        self.assert_invalid(tampered, {"corpus_invalid"})
        tampered = json_clone(report)
        tampered["corpus"]["generations"][0]["raw_sqlite"]["literal_space_paths"] += 1
        self.assert_invalid(tampered, {"raw_oracle_mismatch"})

        # Environment/allowlist/leak.
        tampered = json_clone(report)
        tampered["environment"].pop("kernel")
        self.assert_invalid(tampered, {"schema_error"})
        tampered = json_clone(report)
        tampered["environment"]["cpu_count"] = 0
        self.assert_invalid(tampered, {"schema_error"})
        tampered = json_clone(report)
        tampered["extra_field"] = 1
        self.assert_invalid(tampered, {"unknown_public_field"})
        tampered = json_clone(report)
        tampered["environment"]["platform"] = r"C:\Users\alice\secret"
        self.assert_invalid(tampered, {"private_marker_leak"})
        tampered = json_clone(report)
        tampered["limitations"].append("TOP-SECRET-FILE-CANDIDATE-MARKER")
        self.assert_invalid(
            tampered,
            {"private_marker_leak"},
            forbidden_markers=["TOP-SECRET-FILE-CANDIDATE-MARKER"],
        )
        tampered = json_clone(report)
        tampered["redaction"]["self_check"] = "failed"
        self.assert_invalid(tampered, {"allowlist_violation"})

        # Candidate index deterministic fields / RSS / init tamper.
        tampered = json_clone(report)
        tampered["corpus"]["generations"][0]["candidate_index"]["logical_bytes"] += 1
        self.assert_invalid(tampered, {"candidate_index_invalid"})
        tampered = json_clone(report)
        tampered["corpus"]["generations"][0]["candidate_index"]["init_ms"] = 0
        self.assert_invalid(tampered, {"candidate_index_invalid"})
        tampered = json_clone(report)
        ci = tampered["corpus"]["generations"][0]["candidate_index"]
        if ci["rss_available"]:
            ci["rss_delta_kb"] += 1
            self.assert_invalid(tampered, {"candidate_index_invalid"})


if __name__ == "__main__":
    unittest.main()
