#!/usr/bin/env python3
"""Regression/negative-control tests for tools/bench-candidate-order.py (#168)."""

from __future__ import annotations

import copy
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
BENCH = HERE / "bench-candidate-order.py"
spec = importlib.util.spec_from_file_location("bench_candidate_order", BENCH)
assert spec is not None and spec.loader is not None
B = importlib.util.module_from_spec(spec)
sys.modules["bench_candidate_order"] = B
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
    spec: dict,
    snapshot: str = "gen-test",
    warmup: int = 1,
    repeats: int = 3,
) -> dict:
    runs = []
    for index in range(repeats):
        run = valid_run(index)
        if candidate:
            run["candidate_order_work"] = {
                "full_scan_direct": False,
                "rank_lookups": 0,
                "sorted_files": 0,
            }
        runs.append(run)
    payload = {
        "schema": B.CANDIDATE_PROBE_SCHEMA if candidate else B.BASELINE_PROBE_SCHEMA,
        "schema_version": B.CANDIDATE_PROBE_SCHEMA_VERSION
        if candidate
        else B.BASELINE_PROBE_SCHEMA_VERSION,
        "kind": "openxref-candidate-order-probe"
        if candidate
        else "openxref-search-phase-probe",
        "tool": copy.deepcopy(build_info),
        "probe_binary_sha256": probe_sha,
        "snapshot_id": snapshot,
        "query": B.B166.query_string(spec),
        "limit": int(spec["limit"]),
        "warmup": warmup,
        "repeats": repeats,
        "measurement_order": B.MEASUREMENT_ORDER,
        "runs": runs,
        "outcome": copy.deepcopy(runs[0]["outcome"]),
        "counts": copy.deepcopy(runs[0]["counts"]),
        "hits": [],
        "hits_sha256": runs[0]["hits_sha256"],
    }
    if candidate:
        payload["snapshot_load_ns"] = 500
        payload["candidate_order_stats"] = {
            "files": 0,
            "file_scan_order_entries": 0,
            "doc_order_rank_entries": 0,
            "file_scan_order_estimated_heap_bytes": 0,
            "doc_order_rank_estimated_heap_bytes": 0,
            "estimated_heap_bytes": 0,
            "order_sort_ns": 10,
            "rank_map_build_ns": 20,
            "precompute_ns": 30,
        }
        payload["candidate_order_work"] = copy.deepcopy(
            runs[0]["candidate_order_work"]
        )
    return payload


class HarnessTests(unittest.TestCase):
    def test_output_guard_refuses_existing_symlink_and_reserved_names(self):
        self.assertIsNone(B.output_guard("-"))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            existing = root / "existing.json"
            existing.write_text("keep-me\n", encoding="utf-8")
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(existing))
            self.assertEqual(ctx.exception.code, "output_exists")
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep-me\n")

            missing_parent = root / "missing" / "report.json"
            with self.assertRaises(B.BenchError) as ctx:
                B.output_guard(str(missing_parent))
            self.assertEqual(ctx.exception.code, "output_parent_missing")

            for target_name, target_exists in (
                ("dangling.json", False),
                ("link.json", True),
            ):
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

            for name in (
                "CON",
                "NUL",
                "con.txt",
                "AUX.json",
                "LPT1",
                "COM9.log",
                "NUL ",
                "PRN.",
            ):
                reserved = root / name
                with self.assertRaises(B.BenchError) as ctx:
                    B.output_guard(str(reserved))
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
            self.assertEqual(
                json.loads(result.stdout)["error"]["code"], "output_reserved_name"
            )

    def test_probe_identity_and_candidate_work_validation(self):
        spec = B.BENCH_QUERIES[0]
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
                spec=spec,
            )

            def invoke(data: dict):
                completed = subprocess.CompletedProcess(
                    args=["fake-probe"],
                    returncode=0,
                    stdout=json.dumps(data).encode("utf-8"),
                    stderr=b"",
                )
                with mock.patch.object(B.B166, "run_capture", return_value=completed):
                    return B.run_probe_query(
                        Path("fake-probe"),
                        "candidate" if candidate else "baseline",
                        Path("index"),
                        "gen-test",
                        spec,
                        repeats=3,
                        warmups=1,
                        expected_build_info=build,
                        expected_probe_sha256=probe_sha,
                    )

            observation = invoke(payload)
            self.assertEqual(len(observation["runs"]), 3)
            if candidate:
                self.assertEqual(
                    observation["candidate_order_work"],
                    {"full_scan_direct": False, "rank_lookups": 0, "sorted_files": 0},
                )
                self.assertIn("candidate_order_stats", observation)
                self.assertIn("snapshot_load_ns", observation)
            else:
                self.assertNotIn("candidate_order_work", observation)

            mutators = [
                lambda p: p.update({"schema_version": 99}),
                lambda p: p.update({"schema": "wrong"}),
                lambda p: p["tool"].update({"commit": "wrong"}),
                lambda p: p.update({"probe_binary_sha256": "c" * 64}),
                lambda p: p.update({"snapshot_id": "wrong-pin"}),
                lambda p: p.update({"query": "wrong query"}),
                lambda p: p.update({"limit": 999}),
                lambda p: p.update({"warmup": 0}),
                lambda p: p.update({"repeats": 4}),
                lambda p: p.pop("schema"),
                lambda p: p.update({"extra": 1}),
                lambda p: p["runs"].pop(),
                lambda p: p["runs"][0].update({"run": 2}),
                lambda p: p["runs"][0].update({"hits_sha256": "0" * 64}),
                lambda p: p["runs"][0]["counts"].update({"scanned_files": 1}),
                lambda p: p["runs"][0]["outcome"].update({"truncated": True}),
                lambda p: p["runs"][0].update({"normal_wall_ns": -1}),
                lambda p: p["runs"][0].update(
                    {"wall_ns": 1, "phase_ns": {f: 1_000_000 for f in B.PHASE_FIELDS}}
                ),
                lambda p: p["runs"][0].update({"phase_ns": {"bad": 1}}),
                lambda p: p["runs"][0].pop("counts"),
            ]
            if candidate:
                mutators += [
                    lambda p: p["candidate_order_work"].update({"sorted_files": 7}),
                    lambda p: p["runs"][0]["candidate_order_work"].update({"rank_lookups": 3}),
                    lambda p: p["candidate_order_stats"].update({"estimated_heap_bytes": 1}),
                    lambda p: p.update({"snapshot_load_ns": -1}),
                ]
            for mutate in mutators:
                bad = copy.deepcopy(payload)
                mutate(bad)
                with self.assertRaises(B.BenchError):
                    invoke(bad)

    def test_public_report_validator_recomputes_oracle_and_rejects_tamper(self):
        size = 20
        seed = B.DEFAULT_SEED
        ratio = B.DEFAULT_NON_ASCII_RATIO
        blobs = B.B166.fixture_blobs_from_params(size, seed, ratio)
        manifest = B.B166.fixture_manifest_sha256(blobs)
        total_bytes = sum(len(raw) for _, raw in blobs)
        non_ascii = B.B166.non_ascii_target(size, ratio)
        fixture_info = {
            "files": size,
            "bytes": total_bytes,
            "non_ascii_files": non_ascii,
            "seed": seed,
            "non_ascii_ratio": ratio,
            "manifest_sha256": manifest,
            "manifest_algorithm": B.B166.MANIFEST_ALGORITHM,
        }
        baseline_build = fake_build_info(B.BASELINE_COMMIT)
        candidate_build = fake_build_info("2" * 40)

        def side_observation(spec: dict, expected: dict, *, candidate: bool) -> dict:
            hits = copy.deepcopy(expected["hits"])
            digest = B.B166.canonical_hits_sha256(hits)
            counters = B.expected_counters(expected, fixture_info)
            search_outcome = B.expected_search_outcome(expected, fixture_info)
            page = B.B166.page_envelope(
                int(spec["limit"]), bool(expected["truncated"]), len(hits)
            )
            phase = {field: 10 for field in B.PHASE_FIELDS}
            if candidate:
                phase["candidate_order_ns"] = 5
            phase_sum = sum(phase.values())
            wall_base = 10000 if candidate else 12000
            normal_base = 9000 if candidate else 11000
            runs = []
            for index in range(3):
                run = {
                    "run": index,
                    "wall_ns": wall_base + index * 10,
                    "normal_wall_ns": normal_base + index * 10,
                    "phase_ns": dict(phase),
                    "phase_sum_ns": phase_sum,
                    "counts": copy.deepcopy(counters),
                    "search_outcome": copy.deepcopy(search_outcome),
                    "outcome": copy.deepcopy(page),
                    "hits_sha256": digest,
                }
                if candidate:
                    run["candidate_order_work"] = B.expected_candidate_order_work(expected)
                runs.append(run)
            observation = {
                "wall_samples_ns": [run["wall_ns"] for run in runs],
                "normal_wall_samples_ns": [run["normal_wall_ns"] for run in runs],
                "phase_ns": dict(phase),
                "phase_sum_ns": phase_sum,
                "counters": counters,
                "outcome": page,
                "search_outcome": search_outcome,
                "hits": hits,
                "hits_sha256": digest,
                "runs": runs,
            }
            if candidate:
                observation["candidate_order_work"] = B.expected_candidate_order_work(expected)
            return observation

        query_reports = []
        for spec in B.BENCH_QUERIES:
            expected = B.B166.build_oracle(spec, blobs)
            baseline_obs = side_observation(spec, expected, candidate=False)
            candidate_obs = side_observation(spec, expected, candidate=True)
            baseline_side = B.build_side(baseline_obs, int(spec["limit"]), candidate=False)
            candidate_side = B.build_side(candidate_obs, int(spec["limit"]), candidate=True)
            query_reports.append(
                {
                    "id": spec["id"],
                    "category": spec["category"],
                    "limit": int(spec["limit"]),
                    "oracle": B.oracle_result(spec, expected, fixture_info),
                    "baseline": baseline_side,
                    "candidate": candidate_side,
                    "comparison": B.comparison_stats(baseline_side, candidate_side),
                    "parity": B.parity_fields(baseline_side, candidate_side),
                }
            )

        def precompute_stats(values: list[int]) -> dict:
            return B.B166.wall_stats(values)

        sort_samples = [100 + i for i in range(len(B.BENCH_QUERIES))]
        map_samples = [200 + i for i in range(len(B.BENCH_QUERIES))]
        pre_samples = [a + b for a, b in zip(sort_samples, map_samples)]
        load_samples = [500 + i for i in range(len(B.BENCH_QUERIES))]
        memory = {
            "files": size,
            "file_scan_order_entries": size,
            "doc_order_rank_entries": size,
            "file_scan_order_estimated_heap_bytes": size * 8,
            "doc_order_rank_estimated_heap_bytes": size * 9,
            "estimated_heap_bytes": size * 17,
        }
        report = {
            "schema": B.SCHEMA,
            "schema_version": B.SCHEMA_VERSION,
            "kind": B.KIND,
            "baseline_binary": {
                "name": "xref-baseline",
                "sha256": "1" * 64,
                "build_info": baseline_build,
            },
            "baseline_probe": {
                "name": "search_phase_probe",
                "sha256": "2" * 64,
                "build_info": baseline_build,
                "schema": B.BASELINE_PROBE_SCHEMA,
                "schema_version": B.BASELINE_PROBE_SCHEMA_VERSION,
                "measurement_order": B.MEASUREMENT_ORDER,
            },
            "candidate_binary": {
                "name": "xref-candidate",
                "sha256": "3" * 64,
                "build_info": candidate_build,
            },
            "candidate_probe": {
                "name": "candidate_order_probe",
                "sha256": "4" * 64,
                "build_info": candidate_build,
                "schema": B.CANDIDATE_PROBE_SCHEMA,
                "schema_version": B.CANDIDATE_PROBE_SCHEMA_VERSION,
                "measurement_order": B.MEASUREMENT_ORDER,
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
                "query_ids": [spec["id"] for spec in B.BENCH_QUERIES],
                "measurement_order": B.MEASUREMENT_ORDER,
                "baseline_commit": B.BASELINE_COMMIT,
            },
            "sizes": [
                {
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
                    "candidate_precompute": {
                        "memory": memory,
                        "order_sort_ns": precompute_stats(sort_samples),
                        "rank_map_build_ns": precompute_stats(map_samples),
                        "precompute_ns": precompute_stats(pre_samples),
                        "snapshot_load_ns": precompute_stats(load_samples),
                        "probe_invocations": len(B.BENCH_QUERIES),
                    },
                    "queries": query_reports,
                    "controls": {
                        "oracle_passed": True,
                        "exact_baseline_candidate_parity": True,
                        "phase_no_double_count": True,
                        "candidate_order_work_verified": True,
                    },
                }
            ],
            "phase_boundaries": copy.deepcopy(B.PHASE_BOUNDARIES),
            "limitations": ["test limitation"],
            "controls": {
                "oracle_passed": True,
                "exact_baseline_candidate_parity": True,
                "phase_no_double_count": True,
                "candidate_order_work_verified": True,
            },
        }
        B.validate_public_report(report)
        with self.assertRaises(B.BenchError):
            B.validate_public_report(report, ["src/alpha/"])

        mutators = [
            lambda r: r.update({"schema": "wrong"}),
            lambda r: r.update({"extra": 1}),
            lambda r: r["baseline_binary"]["build_info"].update({"dirty": "true"}),
            lambda r: r["candidate_binary"]["build_info"].update(
                {"commit": B.BASELINE_COMMIT}
            ),
            lambda r: r["candidate_binary"].update({"sha256": "not-hex"}),
            lambda r: r["sizes"][0]["queries"][0]["candidate"]["hits"][0].update(
                {"line": 999}
            )
            if r["sizes"][0]["queries"][0]["candidate"]["hits"]
            else r.update({"schema_version": 0}),
            lambda r: r["sizes"][0]["queries"][0]["candidate"].update(
                {"full_hits_sha256": "0" * 64}
            ),
            lambda r: r["sizes"][0]["queries"][0]["candidate"]["counters"].update(
                {"content_read_bytes": 999999}
            ),
            lambda r: r["sizes"][0]["queries"][0]["oracle"].update(
                {"expected_scanned_files": 999999}
            ),
            lambda r: r["sizes"][0]["queries"][0]["comparison"].update(
                {"wall_p50_delta_ns": 123456}
            ),
            lambda r: r["sizes"][0]["queries"][0]["candidate"][
                "candidate_order_work"
            ].update({"sorted_files": 999999}),
            lambda r: r["sizes"][0]["queries"][0]["parity"].update(
                {"hits_equal": False}
            ),
            lambda r: r["sizes"][0]["candidate_precompute"]["memory"].update(
                {"estimated_heap_bytes": 1}
            ),
            lambda r: r["sizes"][0]["candidate_precompute"]["precompute_ns"][
                "samples_ns"
            ].__setitem__(0, 1),
            lambda r: r["controls"].update({"oracle_passed": False}),
            # parameters.sizes identity/type negative controls (parse and
            # verifier must agree on one normalized unique ordered list).
            lambda r: r["parameters"]["sizes"].__setitem__(0, size + 1),
            lambda r: r["parameters"].update({"sizes": [size, 999999]}),
            lambda r: r["parameters"].update({"sizes": [str(size)]}),
            lambda r: r["sizes"][0].update({"files": size + 1}),
            lambda r: r.update({"sizes": []}),
        ]
        for mutate in mutators:
            bad = copy.deepcopy(report)
            mutate(bad)
            with self.assertRaises(B.BenchError):
                B.validate_public_report(bad)
        self.assertEqual(B.parse_sizes("120,60"), [60, 120])
        for bad_sizes in ("", "0", "60,60", "60,-1", "1000000000", "60,abc"):
            with self.assertRaises(B.BenchError):
                B.parse_sizes(bad_sizes)


if __name__ == "__main__":
    unittest.main()
