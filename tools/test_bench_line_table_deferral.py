#!/usr/bin/env python3
"""Regression/negative-control tests for tools/bench-line-table-deferral.py (#175)."""

from __future__ import annotations

import copy
import hashlib
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
BENCH = HERE / "bench-line-table-deferral.py"
spec = importlib.util.spec_from_file_location("bench_line_table_deferral", BENCH)
assert spec is not None and spec.loader is not None
B = importlib.util.module_from_spec(spec)
sys.modules["bench_line_table_deferral"] = B
spec.loader.exec_module(B)


def fake_build_info(commit: str, *, dirty: str = "false") -> dict:
    return {"version": "0.1.0", "commit": commit, "dirty": dirty, "index_format": 22}


def valid_run(index: int, *, wall: int = 1000, normal: int = 900, phase_value: int = 10) -> dict:
    phase = {field: phase_value for field in B.PHASE_FIELDS}
    counts = {
        "candidate_files": 0,
        "scanned_files": 0,
        "content_read_files": 0,
        "content_read_bytes": 0,
        "files_matched": 0,
        "hits_returned": 0,
        "non_ascii_files": 0,
        "non_ascii_superset_applied": False,
        "full_scan": False,
        "truncated": False,
    }
    outcome = {
        "candidate_files": 0,
        "scanned_files": 0,
        "files_matched": 0,
        "hits_returned": 0,
        "full_scan": False,
        "truncated": False,
        "degraded": False,
    }
    return {
        "run": index,
        "wall_ns": wall,
        "normal_wall_ns": normal,
        "phase_ns": phase,
        "counts": copy.deepcopy(counts),
        "outcome": copy.deepcopy(outcome),
        "hits_sha256": B.B166.canonical_hits_sha256([]),
    }


def make_probe_payload(
    *,
    candidate: bool,
    build_info: dict,
    probe_sha: str,
    query_text: str = "query",
    snapshot: str = "gen-test",
    limit: int = 20,
    warmup: int = 1,
    repeats: int = 1,
    hits: list | None = None,
) -> dict:
    hits = [] if hits is None else hits
    digest = B.B166.canonical_hits_sha256(hits)
    runs = []
    for index in range(repeats):
        run = valid_run(index, wall=1000 + index, normal=900 + index)
        run["outcome"]["hits_returned"] = len(hits)
        run["counts"]["hits_returned"] = len(hits)
        run["hits_sha256"] = digest
        if candidate:
            run["line_table_work"] = {"line_table_builds": 0}
        runs.append(run)
    payload = {
        "schema": B.CANDIDATE_PROBE_SCHEMA if candidate else B.BASELINE_PROBE_SCHEMA,
        "schema_version": B.CANDIDATE_PROBE_SCHEMA_VERSION
        if candidate
        else B.BASELINE_PROBE_SCHEMA_VERSION,
        "kind": "openxref-line-table-probe" if candidate else "openxref-search-phase-probe",
        "tool": copy.deepcopy(build_info),
        "probe_binary_sha256": probe_sha,
        "snapshot_id": snapshot,
        "query": query_text,
        "limit": limit,
        "warmup": warmup,
        "repeats": repeats,
        "measurement_order": B.PROBE_MEASUREMENT_ORDER,
        "runs": runs,
        "outcome": copy.deepcopy(runs[0]["outcome"]),
        "counts": copy.deepcopy(runs[0]["counts"]),
        "hits": copy.deepcopy(hits),
        "hits_sha256": digest,
    }
    if candidate:
        payload["snapshot_load_ns"] = 500
        payload["line_table_work"] = {"line_table_builds": 0}
    return payload


def make_valid_report() -> dict:
    size = 20
    seed = B.DEFAULT_SEED
    ratio = B.DEFAULT_NON_ASCII_RATIO
    blobs = B.B166.fixture_blobs_from_params(size, seed, ratio)
    manifest, bytes_total, non_ascii = B.B166.fixture_manifest_from_params(size, seed, ratio)
    fixture_info = {
        "files": size,
        "bytes": bytes_total,
        "non_ascii_files": non_ascii,
        "seed": seed,
        "non_ascii_ratio": ratio,
        "manifest_sha256": manifest,
        "manifest_algorithm": B.B166.MANIFEST_ALGORITHM,
    }
    baseline_build = fake_build_info(B.BASELINE_COMMIT)
    candidate_build = fake_build_info("2" * 40)

    def side(expected: dict, info: dict, spec: dict, kind: str, repeats: int = 3) -> dict:
        counters = B._expected_counters(expected, info)
        search_outcome = B._expected_search_outcome(expected, info)
        page_outcome = B._expected_page_outcome(spec, expected)
        builds = int(expected["files_matched"]) if kind == "candidate" else int(expected["content_read_files"])
        work = {
            "line_table_builds": builds,
            "source": B.CANDIDATE_WORK_SOURCE if kind == "candidate" else B.BASELINE_WORK_SOURCE,
        }
        phase = {field: 10 for field in B.PHASE_FIELDS}
        phase_sum = B.B166.phase_sum(phase)
        runs = []
        for index in range(repeats):
            runs.append(
                {
                    "run": index,
                    "wall_ns": 1000 + index * 10,
                    "normal_wall_ns": 900 + index * 10,
                    "phase_ns": dict(phase),
                    "phase_sum_ns": phase_sum,
                    "counts": copy.deepcopy(counters),
                    "search_outcome": copy.deepcopy(search_outcome),
                    "outcome": copy.deepcopy(page_outcome),
                    "line_table_work": copy.deepcopy(work),
                }
            )
        return {
            "wall_ns": B.B166.wall_stats([run["wall_ns"] for run in runs]),
            "normal_wall_ns": B.B166.wall_stats([run["normal_wall_ns"] for run in runs]),
            "phase_ns": phase,
            "phase_sum_ns": phase_sum,
            "counters": counters,
            "search_outcome": search_outcome,
            "outcome": page_outcome,
            "line_table_work": work,
            "runs": runs,
        }

    def verification(expected: dict) -> dict:
        builds = int(expected["files_matched"])
        legacy = int(expected["content_read_files"])
        return {
            "raw_git_oracle_passed": True,
            "exact_full_outcome_parity": True,
            "line_table_work_verified": True,
            "expected_deferred_line_table_builds": builds,
            "baseline_legacy_unconditional_builds": legacy,
            "candidate_line_table_builds": builds,
            "eliminated_line_table_builds": legacy - builds,
            "no_hit_zero_builds": True,
        }

    def query_report(spec: dict, expected: dict, info: dict, repeats: int = 3) -> dict:
        baseline_side = side(expected, info, spec, "baseline", repeats)
        candidate_side = side(expected, info, spec, "candidate", repeats)
        ver = verification(expected)
        parity = {key: True for key in B.PARITY_KEYS}
        return {
            "baseline": baseline_side,
            "candidate": candidate_side,
            "parity": parity,
            "verification": ver,
            "comparison": B.comparison_stats(baseline_side, candidate_side, ver),
        }

    real_blobs_a, real_blobs_b = B.real_git_fixture_blobs()
    real_queries = []
    for query_def in B.REAL_GIT_QUERIES:
        gen_reports = {}
        for label, gen_blobs in (("a", real_blobs_a), ("b", real_blobs_b)):
            expected = B.real_git_oracle(query_def["spec"], gen_blobs)
            info = {
                "files": len(gen_blobs),
                "bytes": sum(len(raw) for _, raw in gen_blobs),
                "non_ascii_files": sum(1 for _, raw in gen_blobs if any(b >= 0x80 for b in raw)),
            }
            gen_reports[label] = query_report(query_def["spec"], expected, info, repeats=3)
        real_queries.append(
            {
                "id": query_def["id"],
                "category": query_def["category"],
                "limit": int(query_def["spec"]["limit"]),
                "a": gen_reports["a"],
                "b": gen_reports["b"],
            }
        )
    real_fixture = {
        "files_a": len(real_blobs_a),
        "files_b": len(real_blobs_b),
        "bytes_a": sum(len(raw) for _, raw in real_blobs_a),
        "bytes_b": sum(len(raw) for _, raw in real_blobs_b),
        "non_ascii_files_a": sum(1 for _, raw in real_blobs_a if any(b >= 0x80 for b in raw)),
        "non_ascii_files_b": sum(1 for _, raw in real_blobs_b if any(b >= 0x80 for b in raw)),
    }
    for key in B.REAL_GIT_FIXTURE_KEYS - set(real_fixture):
        real_fixture[key] = True
    real_git = {
        "fixture": real_fixture,
        "queries": real_queries,
        "controls": {key: True for key in B.REAL_GIT_CONTROL_KEYS},
    }

    synthetic_queries = []
    for spec_def in B.BENCH_QUERIES:
        expected = B.B166.build_oracle(spec_def, blobs)
        synthetic_queries.append(
            {
                "id": spec_def["id"],
                "category": spec_def["category"],
                "limit": int(spec_def["limit"]),
                **query_report(spec_def, expected, fixture_info, repeats=3),
            }
        )
    size_report = {
        "files": size,
        "fixture": fixture_info,
        "index": {
            "indexed_files": size,
            "skipped_files": 0,
            "symbols": 0,
            "refs": 0,
            "index_files": 1,
            "index_bytes": 1,
            "format": 22,
        },
        "queries": synthetic_queries,
        "controls": {key: True for key in B.SIZE_CONTROL_KEYS},
    }
    return {
        "schema": B.SCHEMA,
        "schema_version": B.SCHEMA_VERSION,
        "kind": B.KIND,
        "tool": B.TOOL,
        "tool_sha256": B.current_tool_sha256(),
        "baseline_binary": {
            "name": "xref-baseline.exe",
            "sha256": "1" * 64,
            "build_info": baseline_build,
        },
        "baseline_probe": {
            "name": "search_phase_probe.exe",
            "sha256": "3" * 64,
            "build_info": baseline_build,
            "schema": B.BASELINE_PROBE_SCHEMA,
            "schema_version": B.BASELINE_PROBE_SCHEMA_VERSION,
            "measurement_order": B.PROBE_MEASUREMENT_ORDER,
        },
        "candidate_binary": {
            "name": "xref-candidate.exe",
            "sha256": "4" * 64,
            "build_info": candidate_build,
        },
        "candidate_probe": {
            "name": "line_table_probe.exe",
            "sha256": "5" * 64,
            "build_info": candidate_build,
            "schema": B.CANDIDATE_PROBE_SCHEMA,
            "schema_version": B.CANDIDATE_PROBE_SCHEMA_VERSION,
            "measurement_order": B.PROBE_MEASUREMENT_ORDER,
        },
        "environment": {
            "platform": "test",
            "system": "test",
            "machine": "test",
            "cpu_count": 1,
            "ram_total_kb": 1,
            "available_memory_bytes": 1,
            "disk_free_bytes": 1,
            "python": "test",
            "timing_method": "probe_in_process",
        },
        "parameters": {
            "sizes": [size],
            "seed": seed,
            "non_ascii_ratio": ratio,
            "repeats": 3,
            "warmup": 1,
            "query_ids": [spec_def["id"] for spec_def in B.BENCH_QUERIES],
            "real_git_query_ids": [query["id"] for query in B.REAL_GIT_QUERIES],
            "measurement_order": B.SYNTHETIC_MEASUREMENT_ORDER,
            "baseline_commit": B.BASELINE_COMMIT,
        },
        "real_git": real_git,
        "sizes": [size_report],
        "phase_boundaries": copy.deepcopy(B.PHASE_BOUNDARIES),
        "limitations": ["test limitation"],
        "controls": {key: True for key in B.TOP_CONTROL_KEYS},
        "redaction": {"self_check_ok": True, "private_markers_checked": 7},
    }


class HarnessTests(unittest.TestCase):
    def test_parse_sizes_normalizes_and_rejects_invalid(self):
        self.assertEqual(B.parse_sizes("120, 60"), [60, 120])
        for invalid in ("", "0", "-1", "abc", "1,1", "1,,2"):
            with self.assertRaises(B.BenchError):
                B.parse_sizes(invalid)

    def test_output_guard_refuses_existing_symlink_reserved_and_protected(self):
        self.assertIsNone(B.output_guard("-"))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            existing = root / "existing.json"
            existing.write_text("keep-me\n", encoding="utf-8")
            protected = root / "protected"
            protected.mkdir()
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(existing))
            self.assertEqual(ctx.exception.code, "output_exists")
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(root / "missing" / "report.json"))
            self.assertEqual(ctx.exception.code, "output_parent_missing")
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(protected / "fresh.json"), [protected])
            self.assertEqual(ctx.exception.code, "output_protected_tree")

            for target_name, target_exists in (("dangling.json", False), ("link.json", True)):
                link = root / target_name
                if target_exists:
                    (root / "target.json").write_text("target\n", encoding="utf-8")
                    link_target = root / "target.json"
                else:
                    link_target = root / "missing-target.json"
                try:
                    link.symlink_to(link_target)
                except (OSError, NotImplementedError):
                    continue
                with self.assertRaises(B.BenchError) as ctx:
                    B.output_guard(str(link))
                self.assertEqual(ctx.exception.code, "output_symlink")
                self.assertFalse((root / "missing-target.json").exists())

            for name in ("CON", "NUL", "con.txt", "AUX.json", "LPT1", "COM9.log", "NUL ", "PRN."):
                with self.assertRaises(B.BenchError) as ctx:
                    B.output_guard(str(root / name))
                self.assertEqual(ctx.exception.code, "output_reserved_name", name)

            out = root / "fresh.json"
            B.write_json_new(out, {"ok": True})
            self.assertEqual(json.loads(out.read_text(encoding="utf-8")), {"ok": True})
            with self.assertRaises(B.BenchError) as ctx:
                B.write_json_new(out, {"ok": False})
            self.assertEqual(ctx.exception.code, "output_exists")
            self.assertEqual(json.loads(out.read_text(encoding="utf-8")), {"ok": True})

            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--baseline-binary",
                    "ignored-baseline",
                    "--binary",
                    "ignored-candidate",
                    "--sizes",
                    "60",
                    "--out",
                    str(existing),
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
            )
            self.assertEqual(result.returncode, 2)
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "output_exists")
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep-me\n")

            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--baseline-binary",
                    "ignored-baseline",
                    "--binary",
                    "ignored-candidate",
                    "--sizes",
                    "60",
                    "--out",
                    str(root / "NUL.json"),
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
            )
            self.assertEqual(result.returncode, 2)
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "output_reserved_name")

            # A non-existing relative output under the current repository tree
            # is rejected as protected before any binary validation.
            protected_name = f".line-table-175-protected-test-{os.getpid()}.json"
            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--baseline-binary",
                    "ignored-baseline",
                    "--binary",
                    "ignored-candidate",
                    "--sizes",
                    "60",
                    "--out",
                    protected_name,
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
                cwd=str(BENCH.parent.parent),
            )
            self.assertEqual(result.returncode, 2)
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "output_protected_tree")
            self.assertFalse((BENCH.parent.parent / protected_name).exists())

    def test_probe_payload_identity_and_work_validation(self):
        spec = {"limit": 20}
        baseline_build = fake_build_info(B.BASELINE_COMMIT)
        candidate_build = fake_build_info("1" * 40)
        baseline_sha = "a" * 64
        candidate_sha = "b" * 64
        for candidate, build, probe_sha in (
            (False, baseline_build, baseline_sha),
            (True, candidate_build, candidate_sha),
        ):
            payload = make_probe_payload(
                candidate=candidate,
                build_info=build,
                probe_sha=probe_sha,
                query_text="hello",
                snapshot="gen-test",
                limit=20,
                warmup=1,
                repeats=2,
            )

            def invoke(data: dict):
                return B.validate_probe_payload(
                    data,
                    kind="candidate" if candidate else "baseline",
                    query_text="hello",
                    snapshot="gen-test",
                    limit=20,
                    warmups=1,
                    repeats=2,
                    expected_build_info=build,
                    expected_probe_sha256=probe_sha,
                )

            observation = invoke(payload)
            self.assertEqual(len(observation["runs"]), 2)
            if candidate:
                self.assertEqual(observation["line_table_work"], {"line_table_builds": 0})
                self.assertIn("snapshot_load_ns", observation)
            else:
                self.assertNotIn("line_table_work", observation)

            mutators = [
                lambda p: p.update({"schema_version": 99}),
                lambda p: p.update({"schema": "wrong"}),
                lambda p: p.update({"kind": "wrong"}),
                lambda p: p["tool"].update({"commit": "wrong"}),
                lambda p: p.update({"probe_binary_sha256": "c" * 64}),
                lambda p: p.update({"snapshot_id": "wrong-pin"}),
                lambda p: p.update({"query": "wrong query"}),
                lambda p: p.update({"limit": 999}),
                lambda p: p.update({"warmup": 0}),
                lambda p: p.update({"repeats": 3}),
                lambda p: p.update({"measurement_order": "wrong"}),
                lambda p: p.pop("schema"),
                lambda p: p.update({"extra": 1}),
                lambda p: p["runs"].pop(),
                lambda p: p["runs"][0].update({"run": 1}),
                lambda p: p["runs"][0].update({"hits_sha256": "0" * 64}),
                lambda p: p["runs"][0]["counts"].update({"scanned_files": 1}),
                lambda p: p["runs"][0]["outcome"].update({"truncated": True}),
                lambda p: p["runs"][0].update({"normal_wall_ns": -1}),
                lambda p: p["runs"][0].update({"wall_ns": 1, "phase_ns": {f: 1_000_000 for f in B.PHASE_FIELDS}}),
                lambda p: p["runs"][0].update({"phase_ns": {"bad": 1}}),
                lambda p: p["runs"][0].pop("counts"),
                lambda p: p["counts"].update({"full_scan": 1}),
                lambda p: p["outcome"].update({"degraded": True}),
                lambda p: p["hits"].append({"path": "x"}),
                lambda p: p.update({"hits_sha256": "0" * 64}),
            ]
            if candidate:
                mutators += [
                    lambda p: p.pop("line_table_work"),
                    lambda p: p["line_table_work"].update({"line_table_builds": 1}),
                    lambda p: p["line_table_work"].update({"extra": 1}),
                    lambda p: p["runs"][0]["line_table_work"].update({"line_table_builds": 1}),
                    lambda p: p["runs"][0].pop("line_table_work"),
                    lambda p: p.update({"snapshot_load_ns": -1}),
                ]
            else:
                mutators += [
                    lambda p: p.update({"line_table_work": {"line_table_builds": 0}}),
                    lambda p: p.update({"snapshot_load_ns": 0}),
                    lambda p: p["runs"][0].update({"line_table_work": {"line_table_builds": 0}}),
                ]
            for mutate in mutators:
                bad = copy.deepcopy(payload)
                mutate(bad)
                with self.assertRaises(B.BenchError):
                    invoke(bad)

        # Non-empty hit display/digest path validates and rejects tampered fields.
        hit = {
            "path": "src/emoji.c",
            "line": 1,
            "col": 8,
            "start_byte": 7,
            "end_byte": 17,
            "start_line": 0,
            "start_character": 3,
            "end_line": 0,
            "end_character": 13,
            "text": "// 😀EMOJI175 token",
            "kind": "match",
            "highlight_start": 3,
            "highlight_end": 13,
        }
        good = make_probe_payload(
            candidate=True,
            build_info=candidate_build,
            probe_sha=candidate_sha,
            query_text="hello",
            snapshot="gen-test",
            limit=20,
            warmup=1,
            repeats=1,
            hits=[hit],
        )
        B.validate_probe_payload(
            good,
            kind="candidate",
            query_text="hello",
            snapshot="gen-test",
            limit=20,
            warmups=1,
            repeats=1,
            expected_build_info=candidate_build,
            expected_probe_sha256=candidate_sha,
        )
        bad_hit = copy.deepcopy(good)
        bad_hit["hits"][0]["highlight_end"] = 99
        with self.assertRaises(B.BenchError):
            B.validate_probe_payload(
                bad_hit,
                kind="candidate",
                query_text="hello",
                snapshot="gen-test",
                limit=20,
                warmups=1,
                repeats=1,
                expected_build_info=candidate_build,
                expected_probe_sha256=candidate_sha,
            )

    def test_real_git_oracle_semantics_and_coordinates(self):
        blobs_a, blobs_b = B.real_git_fixture_blobs()
        by_id = {query["id"]: query["spec"] for query in B.REAL_GIT_QUERIES}
        files_a = len(blobs_a)
        no_hit = B.real_git_oracle(by_id["short_full_scan_no_hit"], blobs_a)
        self.assertTrue(no_hit["full_scan"])
        self.assertEqual(no_hit["candidate_files"], files_a)
        self.assertEqual(no_hit["scanned_files"], files_a)
        self.assertEqual(no_hit["content_read_files"], files_a)
        self.assertEqual(no_hit["files_matched"], 0)
        self.assertEqual(no_hit["hit_count"], 0)
        self.assertEqual(no_hit["line_table_builds"], 0)
        self.assertEqual(no_hit["legacy_unconditional_line_table_builds"], files_a)

        exact = B.real_git_oracle(by_id["limit_miss_exact_limit"], blobs_a)
        self.assertEqual(exact["hit_count"], 3)
        self.assertFalse(exact["truncated"])
        self.assertEqual(exact["scanned_files"], exact["candidate_files"])
        self.assertGreater(exact["content_read_files"], 3)
        self.assertEqual(exact["line_table_builds"], 3)
        self.assertEqual(exact["legacy_unconditional_line_table_builds"], exact["content_read_files"])
        below = B.real_git_oracle(by_id["limit_miss_below_limit"], blobs_a)
        self.assertEqual(below["hit_count"], 2)
        self.assertTrue(below["truncated"])
        self.assertEqual(below["scanned_files"], 3)
        self.assertEqual(below["line_table_builds"], 2)
        self.assertEqual(below["legacy_unconditional_line_table_builds"], 3)

        crlf = B.real_git_oracle(by_id["crlf_literal"], blobs_a)
        self.assertEqual(crlf["hit_count"], 1)
        self.assertEqual(crlf["hits"][0]["line"], 2)
        self.assertEqual(crlf["hits"][0]["text"], "CRLF175TOKEN here")
        self.assertEqual(crlf["hits"][0]["highlight_start"], 0)
        self.assertEqual(crlf["hits"][0]["highlight_end"], len("CRLF175TOKEN"))
        lone = B.real_git_oracle(by_id["lone_cr_literal"], blobs_a)
        self.assertEqual(lone["hit_count"], 1)
        self.assertEqual(lone["hits"][0]["line"], 3)
        self.assertIn("\r", lone["hits"][0]["text"])
        prefix = lone["hits"][0]["text"][: lone["hits"][0]["highlight_start"]]
        self.assertEqual(prefix, "line lone\rcr ")
        emoji = B.real_git_oracle(by_id["emoji_literal"], blobs_a)
        self.assertEqual(emoji["hit_count"], 1)
        self.assertEqual(emoji["hits"][0]["text"], "// 😀EMOJI175 token")
        self.assertEqual(emoji["hits"][0]["highlight_start"], 3)
        self.assertEqual(emoji["hits"][0]["highlight_end"], 3 + 10)
        self.assertEqual(emoji["hits"][0]["start_character"], 3)
        self.assertTrue(emoji["full_scan"])
        cjk = B.real_git_oracle(by_id["cjk_case_insensitive_full_scan"], blobs_a)
        self.assertEqual(cjk["hit_count"], 2)
        self.assertTrue(cjk["full_scan"])
        self.assertEqual(cjk["line_table_builds"], 1)
        self.assertGreater(cjk["content_read_files"], cjk["line_table_builds"])

        multiline = B.real_git_oracle(by_id["multiline_regex"], blobs_a)
        self.assertEqual(multiline["hit_count"], 1)
        self.assertEqual(multiline["hits"][0]["line"], 2)
        self.assertEqual(multiline["hits"][0]["text"], "MULTI175 alpha end")
        and_hits = B.real_git_oracle(by_id["implicit_and"], blobs_a)
        self.assertEqual(and_hits["hit_count"], 2)
        self.assertEqual(and_hits["files_matched"], 1)
        self.assertEqual(and_hits["line_table_builds"], 1)
        self.assertEqual([hit["line"] for hit in and_hits["hits"]], [1, 2])
        cap = B.real_git_oracle(by_id["per_file_cap_600"], blobs_a)
        self.assertEqual(cap["hit_count"], B.PER_FILE_MATCH_CAP)
        self.assertTrue(cap["truncated"])
        self.assertEqual(cap["files_matched"], 1)
        self.assertEqual(cap["line_table_builds"], 1)
        self.assertEqual(cap["legacy_unconditional_line_table_builds"], cap["content_read_files"])
        for marker_id in ("dirty_c_marker", "future_c_marker"):
            for blobs in (blobs_a, blobs_b):
                dirty = B.real_git_oracle(by_id[marker_id], blobs)
                self.assertEqual(dirty["hit_count"], 0)
                self.assertEqual(dirty["line_table_builds"], 0)

    def test_legacy_negative_control_requires_zero_no_hit_and_elimination(self):
        def item(base: int, cand: int, expected: int) -> dict:
            return {
                "baseline_legacy_unconditional_builds": base,
                "candidate_line_table_builds": cand,
                "expected_deferred_line_table_builds": expected,
            }

        self.assertTrue(
            B.legacy_negative_control_verified(
                [item(0, 0, 0), item(10, 0, 0), item(25, 1, 1)]
            )
        )
        self.assertFalse(B.legacy_negative_control_verified([item(0, 0, 0)]))
        self.assertFalse(B.legacy_negative_control_verified([item(25, 1, 1)]))
        self.assertFalse(B.legacy_negative_control_verified([item(10, 1, 0), item(25, 1, 1)]))

    def test_public_report_validator_recomputes_oracle_and_rejects_tamper(self):
        report = make_valid_report()
        B.validate_public_report(report)
        B.validate_public_report(report, ["no_such_private_marker_175"])
        with self.assertRaises(B.BenchError):
            B.validate_public_report(report, ["descriptive_same_host_public_fixture_only"])

        def size0(r):
            return r["sizes"][0]

        def query0(r):
            return size0(r)["queries"][0]

        mutators = [
            lambda r: r.update({"schema": "wrong"}),
            lambda r: r.update({"schema_version": 0}),
            lambda r: r.update({"extra": 1}),
            lambda r: r.update({"query": "leak"}),
            lambda r: r["real_git"]["queries"][0]["a"].update({"hits_sha256": "0" * 64}),
            lambda r: r["baseline_binary"]["build_info"].update({"dirty": "true"}),
            lambda r: r["candidate_binary"]["build_info"].update({"commit": B.BASELINE_COMMIT}),
            lambda r: r["baseline_binary"].update({"sha256": "not-hex"}),
            lambda r: r["candidate_probe"].update({"schema": "wrong"}),
            lambda r: r["parameters"]["sizes"].__setitem__(0, 21),
            lambda r: r["parameters"]["query_ids"].pop(),
            lambda r: size0(r)["fixture"].update({"manifest_sha256": "0" * 64}),
            lambda r: query0(r).update({"limit": 999}),
            lambda r: query0(r)["candidate"]["counters"].update({"content_read_files": 999999}),
            lambda r: query0(r)["candidate"]["line_table_work"].update({"line_table_builds": 999}),
            lambda r: query0(r)["baseline"]["line_table_work"].update({"line_table_builds": 999}),
            lambda r: query0(r)["candidate"]["runs"][0]["line_table_work"].update({"line_table_builds": 999}),
            lambda r: query0(r)["baseline"]["outcome"].update({"complete": not query0(r)["baseline"]["outcome"]["complete"]}),
            lambda r: query0(r)["candidate"]["runs"][0].update({"wall_ns": -1}),
            lambda r: query0(r)["candidate"]["wall_ns"].update({"samples_ns": [1, 2, 3]}),
            lambda r: query0(r)["candidate"]["runs"][0].update(
                {"wall_ns": 1, "phase_ns": {f: 1_000_000 for f in B.PHASE_FIELDS}}
            ),
            lambda r: query0(r)["verification"].update({"candidate_line_table_builds": 999}),
            lambda r: query0(r)["verification"].update({"line_table_work_verified": False}),
            lambda r: query0(r)["parity"].update({"hits_equal": False}),
            lambda r: query0(r)["comparison"].update({"line_table_builds_candidate": 999}),
            lambda r: query0(r)["comparison"].update({"wall_p50_delta_ns": 123456}),
            lambda r: query0(r)["verification"].update({"no_hit_zero_builds": False}),
            lambda r: size0(r)["controls"].update({"line_table_work_verified": False}),
            lambda r: r["real_git"]["fixture"].update({"dirty_c_invisible": False}),
            lambda r: r["real_git"]["queries"][0]["a"]["candidate"]["line_table_work"].update(
                {"line_table_builds": 999}
            ),
            lambda r: r["real_git"]["queries"][0]["b"]["baseline"]["line_table_work"].update(
                {"line_table_builds": 999}
            ),
            lambda r: r["real_git"]["controls"].update({"wrong_pin_rejected": False}),
            lambda r: r["controls"].update({"legacy_unconditional_negative_control_verified": False}),
            lambda r: r["redaction"].update({"self_check_ok": False}),
            lambda r: r["phase_boundaries"].update({"double_counted": True}),
            lambda r: r["limitations"].clear(),
        ]
        for mutate in mutators:
            bad = copy.deepcopy(report)
            mutate(bad)
            with self.assertRaises(B.BenchError):
                B.validate_public_report(bad)

    def test_archived_report_binding_ratio_identity_and_cli_verify(self):
        archive = HERE.parent / "docs" / "data" / "line-table-deferral-175.results.json"
        raw = archive.read_bytes()
        self.assertEqual(hashlib.sha256(raw).hexdigest(), B.ARCHIVE_175_SHA256)
        original = json.loads(raw.decode("utf-8"))
        self.assertEqual(original["tool_sha256"], B.LEGACY_TOOL_SHA256)
        B.validate_public_report(original, raw_bytes=raw)
        B.validate_public_report(original)
        verify = subprocess.run(
            [sys.executable, str(BENCH), "--verify-report", str(archive)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=120,
        )
        self.assertEqual(verify.returncode, 0, verify.stdout + verify.stderr)
        payload = json.loads(verify.stdout)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["sizes"], [10000, 100000])
        self.assertEqual(payload["queries"], 28)
        self.assertEqual(payload["real_git_queries"], 32)

        # Exaggerated speed ratio with original wall/work/phase held fixed is
        # rejected both with legacy digest and with current digest.
        for digest in (B.LEGACY_TOOL_SHA256, B.current_tool_sha256()):
            bad = copy.deepcopy(original)
            bad["tool_sha256"] = digest
            query = bad["sizes"][1]["queries"][0]
            self.assertNotEqual(query["comparison"]["normal_wall_p50_ratio"], 0.00001)
            query["comparison"]["normal_wall_p50_ratio"] = 0.00001
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_public_report(bad, raw_bytes=raw if digest == B.LEGACY_TOOL_SHA256 else None)
            self.assertEqual(ctx.exception.code, "report_consistency_violation")
            self.assertIn("ratio", ctx.exception.message)
            bad_note = copy.deepcopy(original)
            bad_note["tool_sha256"] = digest
            bad_note["sizes"][0]["queries"][0]["comparison"]["note"] = "fabricated note"
            with self.assertRaises(B.BenchError):
                B.validate_public_report(bad_note, raw_bytes=raw if digest == B.LEGACY_TOOL_SHA256 else None)

        # Fake but format-valid candidate identity can never inherit the
        # delivered archive identity; explicit expected digests/commit are
        # independently enforced for current-digest reusable runs.
        fake_commit = "8901234567890123456789012345678901234567"
        fake_sha = "8" * 64
        bad_identity = copy.deepcopy(original)
        bad_identity["candidate_binary"]["build_info"]["commit"] = fake_commit
        bad_identity["candidate_binary"]["sha256"] = fake_sha
        bad_identity["candidate_probe"]["sha256"] = fake_sha
        with self.assertRaises(B.BenchError):
            B.validate_public_report(bad_identity, raw_bytes=raw)
        bad_identity["tool_sha256"] = B.current_tool_sha256()
        with self.assertRaises(B.BenchError):
            B.validate_public_report(
                bad_identity,
                expected_candidate_commit=B.DELIVERED_CANDIDATE_COMMIT,
                expected_candidate_binary_sha256=B.DELIVERED_CANDIDATE_BINARY_SHA256,
                expected_candidate_probe_sha256=B.DELIVERED_CANDIDATE_PROBE_SHA256,
            )
        current_ok = copy.deepcopy(original)
        current_ok["tool_sha256"] = B.current_tool_sha256()
        B.validate_public_report(
            current_ok,
            expected_candidate_commit=B.DELIVERED_CANDIDATE_COMMIT,
            expected_candidate_binary_sha256=B.DELIVERED_CANDIDATE_BINARY_SHA256,
            expected_candidate_probe_sha256=B.DELIVERED_CANDIDATE_PROBE_SHA256,
        )

        # Tool digest tamper / reformatted copy with historical digest rejected.
        bad_digest = copy.deepcopy(original)
        bad_digest["tool_sha256"] = "0" * 64
        with self.assertRaises(B.BenchError):
            B.validate_public_report(bad_digest, raw_bytes=raw)
        with tempfile.TemporaryDirectory(prefix="openxref-175-verify-") as tmp:
            reformatted = Path(tmp) / "archive-copy.json"
            reformatted.write_bytes(raw + b"\n")
            self.assertNotEqual(hashlib.sha256(reformatted.read_bytes()).hexdigest(), B.ARCHIVE_175_SHA256)
            cli = subprocess.run(
                [sys.executable, str(BENCH), "--verify-report", str(reformatted)],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=120,
            )
            self.assertNotEqual(cli.returncode, 0)
            self.assertFalse(json.loads(cli.stdout)["ok"])
        self.assertIsNone(B._ratio_or_none(0, 0))
        self.assertEqual(B._ratio_or_none(5, 10), 0.5)

    def test_report_has_no_raw_query_text_path_snippet_or_digest(self):
        report = make_valid_report()
        serialized = json.dumps(report, ensure_ascii=False)
        for spec_def in B.BENCH_QUERIES:
            self.assertNotIn(B.B166.query_string(spec_def), serialized)
        for query in B.REAL_GIT_QUERIES:
            query_text = B.real_query_string(query["spec"])
            self.assertNotIn(query_text, serialized)
        for forbidden_key in ("query", "hits", "hits_sha256", "snapshot_id", "pin", "repo_path", "index_path"):
            self.assertNotIn(f'"{forbidden_key}":', serialized)
        for token in ("中文前缀", "😀EMOJI175", "MULTI175", "CAPDENSE175", "LIMITMISS175"):
            self.assertNotIn(token, serialized)


if __name__ == "__main__":
    unittest.main(verbosity=2)
