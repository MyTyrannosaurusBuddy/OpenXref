#!/usr/bin/env python3
"""Regression/negative-control tests for tools/bench-search-latency.py (#166).

Run with a built xref binary:
    XREF_BIN=target/debug/xref python tools/test_bench_search_latency.py -v

The end-to-end smoke uses tiny public synthetic sizes (60 and 120 files) and
one frozen small query set. The independent Git oracle/coordinate/Kelvin/cap/
phase-counter tests run without any large fixture or private corpus.
"""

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

HERE = Path(__file__).resolve().parent
BENCH = HERE / "bench-search-latency.py"
spec = importlib.util.spec_from_file_location("bench_search_latency", BENCH)
assert spec is not None and spec.loader is not None
B = importlib.util.module_from_spec(spec)
sys.modules["bench_search_latency"] = B
spec.loader.exec_module(B)


def resolve_test_binary() -> str | None:
    env = os.environ.get("XREF_BIN")
    if env:
        return env
    repo = HERE.parent
    for rel in (
        "target/debug/xref.exe",
        "target/debug/xref",
        "target/release/xref.exe",
        "target/release/xref",
    ):
        candidate = repo / rel
        if candidate.is_file():
            return str(candidate)
    return None


def spec_by_id(query_id: str) -> dict:
    for item in B.FROZEN_QUERIES:
        if item["id"] == query_id:
            return item
    raise AssertionError(f"missing frozen query {query_id}")


def observation_from_expected(expected: dict, fixture_info: dict) -> dict:
    hits = [dict(hit) for hit in expected["hits"]]
    counters = {
        "candidate_files": int(fixture_info["files"]),
        "scanned_files": int(fixture_info["files"]),
        "content_read_files": int(fixture_info["files"]),
        "content_read_bytes": int(fixture_info["bytes"]),
        "files_matched": int(expected["files_matched"]),
        "hits_returned": len(hits),
        "non_ascii_files": int(fixture_info["non_ascii_files"]),
        "non_ascii_superset_applied": bool(expected["non_ascii_superset_applied"]),
        "full_scan": bool(expected["full_scan"]),
        "truncated": bool(expected["truncated"]),
    }
    return {
        "timing_method": "cli_process_wall",
        "phase_ns": None,
        "phase_sum_ns": None,
        "wall_samples_ns": [100, 200, 300],
        "runs": None,
        "counters": counters,
        "outcome": {
            "complete": bool(expected["complete"]),
            "truncated": bool(expected["truncated"]),
            "next_offset": expected["next_offset"],
            "hits_returned": len(hits),
        },
        "hits": hits,
    }


def valid_phase_run(**overrides) -> dict:
    counts = {
        "candidate_files": 10,
        "scanned_files": 5,
        "content_read_files": 3,
        "content_read_bytes": 300,
        "files_matched": 2,
        "hits_returned": 1,
        "non_ascii_files": 2,
        "non_ascii_superset_applied": True,
        "full_scan": False,
        "truncated": False,
    }
    counts.update(overrides.pop("counts", {}))
    outcome = {
        "candidate_files": counts["candidate_files"],
        "scanned_files": counts["scanned_files"],
        "files_matched": counts["files_matched"],
        "hits_returned": counts["hits_returned"],
        "full_scan": counts["full_scan"],
        "truncated": counts["truncated"],
        "degraded": False,
    }
    phase_value = overrides.pop("phase_value", 10)
    phase = {field: phase_value for field in B.PHASE_FIELDS}
    phase.update(overrides.pop("phase_ns", {}))
    run = {
        "run": 0,
        "wall_ns": 1000,
        "phase_ns": phase,
        "counts": counts,
        "outcome": outcome,
    }
    run.update(overrides)
    return run


class FixtureOracleTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls._tmp = tempfile.TemporaryDirectory()
        cls.root = Path(cls._tmp.name) / "repo120"
        cls.fixture_info = B.generate_fixture(
            cls.root, 120, B.DEFAULT_SEED, B.DEFAULT_NON_ASCII_RATIO
        )
        B.create_git_fixture(cls.root)
        cls.blobs = B.read_git_blobs(cls.root)
        cls.blob_map = {path: raw for path, raw in cls.blobs}

    @classmethod
    def tearDownClass(cls):
        cls._tmp.cleanup()

    def test_fixture_deterministic_and_non_ascii_ratio_controllable(self):
        self.assertEqual(len(self.blobs), 120)
        self.assertEqual(sum(len(raw) for _, raw in self.blobs), self.fixture_info["bytes"])
        self.assertEqual(self.fixture_info["non_ascii_files"], 30)
        with tempfile.TemporaryDirectory() as tmp:
            a = Path(tmp) / "a"
            b = Path(tmp) / "b"
            z = Path(tmp) / "z"
            one = B.generate_fixture(a, 60, B.DEFAULT_SEED, 0.25)
            two = B.generate_fixture(b, 60, B.DEFAULT_SEED, 0.25)
            zero = B.generate_fixture(z, 60, B.DEFAULT_SEED, 0.0)
            self.assertEqual(one["content_digest_sha256"], two["content_digest_sha256"])
            self.assertEqual(one["bytes"], two["bytes"])
            self.assertEqual(one["non_ascii_files"], 15)
            self.assertEqual(zero["non_ascii_files"], 0)
            # No Kelvin sign when ratio is zero; present in a non-ASCII file.
            zero_text = b"".join(
                (z / B.fixture_path(i)).read_bytes() for i in range(60)
            )
            self.assertNotIn(B.KELVIN_SIGN.encode("utf-8"), zero_text)
            self.assertIn(
                B.KELVIN_SIGN.encode("utf-8"),
                (a / B.fixture_path(14)).read_bytes(),
            )
            with self.assertRaises(B.BenchError) as ctx:
                B.generate_fixture(Path(tmp) / "bad", 60, B.DEFAULT_SEED, 1.5)
            self.assertEqual(ctx.exception.code, "bad_arguments")
            with self.assertRaises(B.BenchError) as ctx:
                B.parse_sizes("1000000000")
            self.assertEqual(ctx.exception.code, "insufficient_resources")

    def test_oracle_order_coordinates_kelvin_cases_literal_and_cap_partial(self):
        # Unique case-insensitive/case-sensitive positive and case-sensitive
        # negative control.
        ci = B.build_oracle(spec_by_id("unique_case_insensitive"), self.blobs)
        cs = B.build_oracle(spec_by_id("unique_case_sensitive"), self.blobs)
        cs_no = B.build_oracle(spec_by_id("case_sensitive_no_hit"), self.blobs)
        absent = B.build_oracle(spec_by_id("absent_no_hit"), self.blobs)
        self.assertEqual(ci["hit_count"], 1)
        self.assertEqual(cs["hit_count"], 1)
        self.assertEqual(ci["hits"][0]["path"], "src/alpha/file_000000.c")
        self.assertEqual(ci["hits"], cs["hits"])
        self.assertEqual(cs_no["hit_count"], 0)
        self.assertTrue(cs_no["complete"])
        self.assertEqual(absent["hit_count"], 0)
        hit = ci["hits"][0]
        raw_bytes = self.blob_map[hit["path"]]
        raw = raw_bytes.decode("utf-8")
        self.assertEqual(
            raw_bytes[hit["start_byte"] : hit["end_byte"]].decode("utf-8").lower(),
            "zqx166uniquemarker",
        )
        prefix = raw_bytes[: hit["start_byte"]].decode("utf-8")
        self.assertEqual(hit["start_line"], prefix.count("\n"))
        self.assertEqual(
            hit["col"],
            hit["start_byte"] - (raw_bytes.rfind(b"\n", 0, hit["start_byte"]) + 1) + 1,
        )

        # Unicode case-fold Kelvin positive control vs case-sensitive no-hit.
        kelvin = B.build_oracle(spec_by_id("unicode_kelvin_positive"), self.blobs)
        kelvin_no = B.build_oracle(
            spec_by_id("unicode_kelvin_case_sensitive_no_hit"), self.blobs
        )
        self.assertEqual(kelvin["hit_count"], 1)
        self.assertEqual(kelvin_no["hit_count"], 0)
        khit = kelvin["hits"][0]
        kraw_bytes = self.blob_map[khit["path"]]
        kraw = kraw_bytes.decode("utf-8")
        matched = kraw_bytes[khit["start_byte"] : khit["end_byte"]].decode("utf-8")
        self.assertEqual(matched, B.KELVIN_SIGN + "elvin166marker")
        self.assertGreater(len(matched.encode("utf-8")), len("kelvin166marker"))
        kprefix = kraw_bytes[: khit["start_byte"]].decode("utf-8")
        self.assertEqual(khit["start_line"], kprefix.count("\n"))
        self.assertEqual(
            khit["col"],
            khit["start_byte"] - (kraw_bytes.rfind(b"\n", 0, khit["start_byte"]) + 1) + 1,
        )
        # Kelvin sign is 3 UTF-8 bytes but 1 UTF-16 code unit.
        self.assertEqual(khit["end_character"] - khit["start_character"], 1 + len("elvin166marker"))

        # Literal dot specificity control: matches literal '.', not 'AXB'.
        dot = B.build_oracle(spec_by_id("literal_dot_negative_control"), self.blobs)
        self.assertEqual(dot["hit_count"], 1)
        self.assertEqual(dot["hits"][0]["path"], "src/beta/file_000001.c")

        # High-frequency limited query: exact first-20 path order, partial.
        high = B.build_oracle(spec_by_id("high_frequency_limit"), self.blobs)
        self.assertEqual(high["hit_count"], 20)
        self.assertTrue(high["truncated"])
        self.assertFalse(high["complete"])
        self.assertEqual(high["next_offset"], 20)
        paths = [h["path"] for h in high["hits"]]
        self.assertEqual(paths, sorted(paths, key=lambda p: p.encode("utf-8")))
        self.assertEqual(len(set(paths)), 20)

        # Path filter only matches alpha paths.
        filtered = B.build_oracle(spec_by_id("path_filter"), self.blobs)
        self.assertEqual(filtered["hit_count"], 7)
        self.assertTrue(all(h["path"].startswith("src/alpha/") for h in filtered["hits"]))
        self.assertTrue(filtered["truncated"])
        self.assertEqual(filtered["next_offset"], 7)

        # Short query forces full scan; 24 matches > limit 20 is partial.
        short = B.build_oracle(spec_by_id("short_full_scan"), self.blobs)
        self.assertTrue(short["full_scan"])
        self.assertEqual(short["hit_count"], 20)
        self.assertTrue(short["truncated"])
        self.assertEqual(short["next_offset"], 20)

        # Dense file has 510 matches: CAP=500 oracle behavior, and with the
        # frozen CLI-compatible limit=200 the page is partial (not just prefix
        # checked: exact lines/bytes/order for all 200 returned hits).
        cap = B.build_oracle(spec_by_id("per_file_cap"), self.blobs)
        self.assertTrue(cap["cap_truncated"])
        self.assertEqual(cap["retained_total"], 500)
        self.assertEqual(cap["hit_count"], 200)
        self.assertTrue(cap["truncated"])
        self.assertEqual(cap["next_offset"], 200)
        dense_path = cap["hits"][0]["path"]
        self.assertEqual(dense_path, "src/gamma/file_000119.c")
        dense_text = self.blob_map[dense_path].decode("utf-8")
        first_offset = dense_text.encode("utf-8").find(b"const int dense_line_000")
        first_line = dense_text.encode("utf-8")[:first_offset].decode("utf-8").count("\n") + 1
        dense_line_len = len("const int dense_line_000 = CAPDENSE166;\n")
        dense_marker_col = len("const int dense_line_000 = ") + 1
        for index, hit in enumerate(cap["hits"]):
            self.assertEqual(hit["path"], dense_path)
            self.assertEqual(hit["line"], first_line + index)
            self.assertEqual(hit["col"], dense_marker_col)
            self.assertEqual(
                hit["start_byte"],
                first_offset + index * dense_line_len + dense_marker_col - 1,
            )
            self.assertEqual(hit["end_byte"] - hit["start_byte"], len("CAPDENSE166"))
        cap600_spec = copy.deepcopy(spec_by_id("per_file_cap"))
        cap600_spec["limit"] = 600
        cap600 = B.build_oracle(cap600_spec, self.blobs)
        self.assertEqual(cap600["hit_count"], 500)
        self.assertTrue(cap600["truncated"])
        self.assertIsNone(cap600["next_offset"])
        self.assertTrue(cap600["cap_truncated"])

    def test_oracle_coordinate_check_can_detect_distortion(self):
        expected = B.build_oracle(spec_by_id("unique_case_insensitive"), self.blobs)
        observation = observation_from_expected(expected, self.fixture_info)
        B.validate_query_observation(
            spec_by_id("unique_case_insensitive"),
            observation,
            expected,
            self.fixture_info,
            self.blobs,
        )
        distorted = copy.deepcopy(observation)
        distorted["hits"][0]["start_byte"] += 1
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_query_observation(
                spec_by_id("unique_case_insensitive"),
                distorted,
                expected,
                self.fixture_info,
                self.blobs,
            )
        self.assertEqual(ctx.exception.code, "oracle_mismatch")

    def test_phase_counter_invariants_and_no_double_count_negative_controls(self):
        run = valid_phase_run()
        B.validate_phase_run(run, limit=10)
        self.assertEqual(B.phase_sum(run["phase_ns"]), 80)
        # Sequential phases cannot exceed outer wall beyond small tolerance.
        overlapped = valid_phase_run(phase_value=200_000, wall_ns=1000)
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_phase_run(overlapped, limit=10)
        self.assertEqual(ctx.exception.code, "phase_counters_inconsistent")
        # Counter ordering invariants candidate >= scanned >= content_read.
        for change, expected_code in (
            ({"counts": {"scanned_files": 11}}, "phase_counters_inconsistent"),
            ({"counts": {"content_read_files": 6}}, "phase_counters_inconsistent"),
            ({"counts": {"files_matched": 6}}, "phase_counters_inconsistent"),
            ({"counts": {"hits_returned": 11}}, "phase_counters_inconsistent"),
        ):
            bad = valid_phase_run(**copy.deepcopy(change))
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_phase_run(bad, limit=10)
            self.assertEqual(ctx.exception.code, expected_code)
        # Outcome/counter disagreement is rejected too.
        bad_outcome = valid_phase_run()
        bad_outcome["counts"]["hits_returned"] = 2
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_phase_run(bad_outcome, limit=10)
        self.assertEqual(ctx.exception.code, "phase_counters_inconsistent")
        self.assertTrue(
            B.validate_probe_phase_counters(
                {"runs": [valid_phase_run()]}, limit=10
            )
        )
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_probe_phase_counters({"runs": []}, limit=10)
        self.assertEqual(ctx.exception.code, "oracle_mismatch")

    def test_oracle_negative_controls_reject_distorted_query_order_and_counters(self):
        spec_ci = spec_by_id("unique_case_insensitive")
        expected_ci = B.build_oracle(spec_ci, self.blobs)
        good = observation_from_expected(expected_ci, self.fixture_info)
        B.validate_query_observation(
            spec_ci, good, expected_ci, self.fixture_info, self.blobs
        )

        # Distorted query: observation for a positive query validated against
        # the no-hit oracle (and vice versa) must be rejected.
        no_hit_spec = spec_by_id("case_sensitive_no_hit")
        no_hit_expected = B.build_oracle(no_hit_spec, self.blobs)
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_query_observation(
                spec_ci, good, no_hit_expected, self.fixture_info, self.blobs
            )
        self.assertEqual(ctx.exception.code, "oracle_mismatch")

        # Distorted query text: oracle for a different literal/spec (wrong
        # query) must not validate the observed hits.
        wrong_spec = copy.deepcopy(spec_ci)
        wrong_spec["text"] = "zqx166unique"
        wrong_expected = B.build_oracle(wrong_spec, self.blobs)
        self.assertGreater(wrong_expected["hit_count"], 0)
        mutated = copy.deepcopy(good)
        mutated["hits"][0]["end_byte"] -= 2
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_query_observation(
                spec_ci, mutated, wrong_expected, self.fixture_info, self.blobs
            )
        self.assertEqual(ctx.exception.code, "oracle_mismatch")

        # Distorted ordering / bytes / completeness / next_offset / counters.
        high_spec = spec_by_id("high_frequency_limit")
        high_expected = B.build_oracle(high_spec, self.blobs)
        high_obs = observation_from_expected(high_expected, self.fixture_info)
        B.validate_query_observation(
            high_spec, high_obs, high_expected, self.fixture_info, self.blobs
        )
        distortions = [
            lambda o: o["hits"].__setitem__(slice(0, 2), list(reversed(o["hits"][:2]))),
            lambda o: o["hits"][0].__setitem__("start_byte", o["hits"][0]["start_byte"] + 1),
            lambda o: o["hits"].pop(),
            lambda o: o["outcome"].__setitem__("complete", True),
            lambda o: o["outcome"].__setitem__("truncated", False),
            lambda o: o["outcome"].__setitem__("next_offset", 19),
            lambda o: o["counters"].__setitem__("hits_returned", 19),
            lambda o: o["counters"].__setitem__("files_matched", 19),
            lambda o: o["counters"].__setitem__("content_read_files", o["counters"]["scanned_files"] + 1),
            lambda o: o["counters"].__setitem__("full_scan", True),
        ]
        for mutate in distortions:
            bad = copy.deepcopy(high_obs)
            mutate(bad)
            with self.assertRaises(B.BenchError) as ctx:
                B.validate_query_observation(
                    high_spec, bad, high_expected, self.fixture_info, self.blobs
                )
            self.assertEqual(ctx.exception.code, "oracle_mismatch")


class HarnessContractTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls._fixture_tmp = tempfile.TemporaryDirectory()
        cls.fixture_root = Path(cls._fixture_tmp.name) / "repo120"
        cls.fixture_info = B.generate_fixture(
            cls.fixture_root, 120, B.DEFAULT_SEED, B.DEFAULT_NON_ASCII_RATIO
        )
        B.create_git_fixture(cls.fixture_root)
        cls.blobs = B.read_git_blobs(cls.fixture_root)
        cls.binary = resolve_test_binary()
        cls._report = None

    @classmethod
    def tearDownClass(cls):
        cls._fixture_tmp.cleanup()

    @classmethod
    def get_report(cls) -> dict:
        if cls.binary is None:
            raise unittest.SkipTest("set XREF_BIN for end-to-end harness smoke")
        if cls._report is not None:
            return cls._report
        result = subprocess.run(
            [
                sys.executable,
                str(BENCH),
                "--binary",
                cls.binary,
                "--sizes",
                "60,120",
                "--repeats",
                "3",
                "--warmup",
                "1",
            ],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=300,
        )
        if result.returncode != 0:
            raise AssertionError(
                f"harness failed ({result.returncode}):\nstdout={result.stdout}\nstderr={result.stderr}"
            )
        cls._report = json.loads(result.stdout)
        return cls._report

    def test_wall_stats_and_public_report_schema_allowlist(self):
        report = self.get_report()
        B.validate_public_report(report)
        self.assertEqual(report["schema"], B.SCHEMA)
        self.assertEqual(report["schema_version"], 1)
        self.assertEqual(report["kind"], "public-environment-diagnostic")
        self.assertEqual([entry["files"] for entry in report["sizes"]], [60, 120])
        self.assertEqual(report["parameters"]["repeats"], 3)
        self.assertEqual(report["parameters"]["warmup"], 1)
        self.assertGreaterEqual(report["parameters"]["repeats"], 3)
        self.assertEqual(report["parameters"]["seed"], B.DEFAULT_SEED)
        self.assertEqual(
            report["parameters"]["query_ids"], [item["id"] for item in B.FROZEN_QUERIES]
        )
        self.assertIn("version", report["binary"]["build_info"])
        self.assertIn("index_format", report["binary"]["build_info"])
        for entry in report["sizes"]:
            self.assertEqual(entry["fixture"]["files"], entry["files"])
            self.assertEqual(entry["fixture"]["non_ascii_files"], entry["files"] // 4)
            self.assertEqual(entry["index"]["indexed_files"], entry["files"])
            self.assertTrue(entry["controls"]["oracle_passed"])
            for query in entry["queries"]:
                wall = query["wall_ns"]
                self.assertIn("p50", wall)
                self.assertIn("p95", wall)
                self.assertIn("max", wall)
                self.assertEqual(len(wall["samples_ns"]), 3)
                self.assertGreaterEqual(wall["max"], wall["p95"])
                self.assertGreaterEqual(wall["p95"], wall["p50"])
                self.assertTrue(query["oracle"]["passed"])
                self.assertNotIn("text", query["hits"][0] if query["hits"] else {})
                if query["phase_ns"] is not None:
                    self.assertEqual(set(query["phase_ns"]), set(B.PHASE_FIELDS))
                    self.assertEqual(
                        query["phase_sum_ns"], sum(query["phase_ns"].values())
                    )
        self.assertEqual(report["phase_boundaries"]["double_counted"], False)
        self.assertEqual(report["phase_boundaries"]["non_overlapping_sequential"], True)
        self.assertTrue(report["attribution"]["explains_164"] is False)
        self.assertTrue(any("not a latency SLO" in item for item in report["limitations"]))
        self.assertTrue(any("#164" in item for item in report["limitations"]))
        if report["parameters"]["probe_available"]:
            self.assertEqual(
                report["attribution"]["status"],
                "counters_support_environment_diagnostic_attribution",
            )
            self.assertTrue(report["controls"]["phase_no_double_count"])
        else:
            self.assertEqual(report["attribution"]["status"], "insufficient_to_attribute")
            self.assertIn("phase_breakdown_unavailable", report["attribution"]["reasons"])
            self.assertFalse(report["controls"]["counters_consistent"])
            for entry in report["sizes"]:
                for query in entry["queries"]:
                    self.assertIsNone(query["phase_ns"])
                    self.assertIsNone(query["phase_sum_ns"])

        # Public allowlist rejects injected/private fields and leaked markers.
        bad = copy.deepcopy(report)
        bad["query"] = "private"
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_public_report(bad)
        self.assertEqual(ctx.exception.code, "report_allowlist_violation")
        bad = copy.deepcopy(report)
        first_query = bad["sizes"][0]["queries"][0]
        if first_query["hits"]:
            first_query["hits"][0]["text"] = "leak"
        else:
            first_query["hits"].append({"path": "x"})
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_public_report(bad)
        self.assertEqual(ctx.exception.code, "report_allowlist_violation")
        with self.assertRaises(B.BenchError) as ctx:
            B.validate_public_report(report, forbidden_substrings=["src/alpha/file_000000.c"])
        self.assertEqual(ctx.exception.code, "report_allowlist_violation")

        # No raw frozen query strings or absolute temporary paths leak.
        serialized = json.dumps(report, ensure_ascii=True)
        for item in B.FROZEN_QUERIES:
            self.assertNotIn(B.query_string(item), serialized)
            self.assertNotIn(item["text"], serialized)
        if self.binary is not None:
            self.assertNotIn(str(Path(self.binary).resolve()), serialized)

    def test_report_oracle_details_kelvin_no_hit_cap_partial_and_phase(self):
        report = self.get_report()
        for entry in report["sizes"]:
            queries = {q["id"]: q for q in entry["queries"]}
            size = entry["files"]
            kelvin = queries["unicode_kelvin_positive"]
            self.assertEqual(kelvin["oracle"]["hit_count"], 1)
            self.assertEqual(len(kelvin["hits"]), 1)
            self.assertEqual(
                kelvin["hits"][0]["path"],
                f"src/gamma/file_{int(size * B.DEFAULT_NON_ASCII_RATIO) - 1:06d}.c",
            )
            self.assertEqual(queries["unicode_kelvin_case_sensitive_no_hit"]["oracle"]["hit_count"], 0)
            self.assertEqual(queries["case_sensitive_no_hit"]["oracle"]["hit_count"], 0)
            self.assertEqual(queries["unique_case_insensitive"]["oracle"]["hit_count"], 1)
            self.assertEqual(queries["absent_no_hit"]["oracle"]["hit_count"], 0)
            literal = queries["literal_dot_negative_control"]
            self.assertEqual(literal["oracle"]["hit_count"], 1)
            self.assertEqual(literal["hits"][0]["path"], "src/beta/file_000001.c")
            self.assertNotIn("src/gamma/file_000002.c", [h["path"] for h in literal["hits"]])

            cap = queries["per_file_cap"]
            self.assertEqual(cap["oracle"]["hit_count"], 200)
            self.assertEqual(len(cap["hits"]), 200)
            self.assertFalse(cap["outcome"]["complete"])
            self.assertTrue(cap["outcome"]["truncated"])
            self.assertEqual(cap["outcome"]["next_offset"], 200)
            first_start_line = cap["hits"][0]["start_line"]
            first_line = cap["hits"][0]["line"]
            for index, hit in enumerate(cap["hits"]):
                self.assertEqual(hit["start_line"], first_start_line + index)
                if first_line is not None:
                    self.assertEqual(hit["line"], first_line + index)
                else:
                    self.assertIsNone(hit["line"])
            self.assertEqual(cap["hits"][0]["path"], f"src/gamma/file_{size - 1:06d}.c")

            high = queries["high_frequency_limit"]
            self.assertFalse(high["outcome"]["complete"])
            self.assertTrue(high["outcome"]["truncated"])
            self.assertEqual(high["outcome"]["next_offset"], 20)
            self.assertEqual(len(high["hits"]), 20)
            high_paths = [h["path"] for h in high["hits"]]
            self.assertEqual(high_paths, sorted(high_paths, key=lambda p: p.encode("utf-8")))
            self.assertEqual(len(set(high_paths)), 20)

            filtered = queries["path_filter"]
            self.assertTrue(all(h["path"].startswith("src/alpha/") for h in filtered["hits"]))
            self.assertEqual(filtered["outcome"]["next_offset"], 7)

            short = queries["short_full_scan"]
            self.assertTrue(short["counters"]["full_scan"])
            self.assertEqual(short["counters"]["candidate_files"], size)
            if size == 60:
                self.assertTrue(short["outcome"]["complete"])
                self.assertFalse(short["outcome"]["truncated"])
            else:
                self.assertTrue(short["outcome"]["truncated"])
                self.assertEqual(short["outcome"]["next_offset"], 20)

            if report["parameters"]["probe_available"]:
                for query in entry["queries"]:
                    self.assertIsNotNone(query["phase_ns"])
                    self.assertIsNotNone(query["counters"]["content_read_files"])
                    self.assertLessEqual(
                        query["counters"]["content_read_files"],
                        query["counters"]["scanned_files"],
                    )
                    self.assertLessEqual(
                        query["counters"]["scanned_files"],
                        query["counters"]["candidate_files"],
                    )

    def test_phase_reports_explicit_insufficient_without_counters(self):
        # CLI fallback observation has no phase counters; only oracle fields
        # are validated, and report allowlist permits explicit null phases.
        expected = B.build_oracle(spec_by_id("unique_case_insensitive"), self.blobs)
        observation = observation_from_expected(expected, self.fixture_info)
        for key in ("content_read_files", "content_read_bytes", "files_matched", "non_ascii_files", "non_ascii_superset_applied"):
            observation["counters"][key] = None
        B.validate_query_observation(
            spec_by_id("unique_case_insensitive"),
            observation,
            expected,
            self.fixture_info,
            self.blobs,
        )
        self.assertIsNone(observation["phase_ns"])
        self.assertIsNone(observation["phase_sum_ns"])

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

            # Dangling and existing symlinks are refused (where supported).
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
                reserved = root / name
                with self.assertRaises(B.BenchError) as ctx:
                    B.output_guard(str(reserved))
                self.assertEqual(ctx.exception.code, "output_reserved_name", name)

            # Never overwrite through write_json_new either.
            out = root / "fresh.json"
            B.write_json_new(out, {"ok": True})
            self.assertEqual(json.loads(out.read_text(encoding="utf-8")), {"ok": True})
            with self.assertRaises(B.BenchError) as ctx:
                B.write_json_new(out, {"ok": False})
            self.assertEqual(ctx.exception.code, "output_exists")
            self.assertEqual(json.loads(out.read_text(encoding="utf-8")), {"ok": True})

            # CLI guard refuses before touching the existing path.
            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--binary",
                    "ignored-binary",
                    "--sizes",
                    "60",
                    "--repeats",
                    "3",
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
                    "--binary",
                    "ignored-binary",
                    "--sizes",
                    "60",
                    "--repeats",
                    "3",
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

    def test_resource_preflight_and_typed_failure_paths(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaises(B.BenchError) as ctx:
                B.check_resources(
                    [60],
                    0.25,
                    root,
                    disk_free=1,
                    available_memory=10**15,
                )
            self.assertEqual(ctx.exception.code, "insufficient_disk")
            with self.assertRaises(B.BenchError) as ctx:
                B.check_resources(
                    [60],
                    0.25,
                    root,
                    disk_free=10**15,
                    available_memory=1,
                )
            self.assertEqual(ctx.exception.code, "insufficient_memory")
            good = B.check_resources(
                [60],
                0.25,
                root,
                disk_free=10**15,
                available_memory=10**15,
            )
            self.assertGreater(good["required_disk_bytes"], 0)
            self.assertEqual(good["disk_free_bytes"], 10**15)

            for text, code in (
                ("0", "bad_arguments"),
                ("abc", "bad_arguments"),
                ("60,60", "bad_arguments"),
                ("60,120,240,480,960", "bad_arguments"),
                ("999999999", "insufficient_resources"),
            ):
                with self.assertRaises(B.BenchError) as ctx:
                    B.parse_sizes(text)
                self.assertEqual(ctx.exception.code, code, text)

            # CLI typed resource blocker happens before fixture/output creation.
            out = root / "never.json"
            result = subprocess.run(
                [
                    sys.executable,
                    str(BENCH),
                    "--binary",
                    "ignored-binary",
                    "--sizes",
                    "999999999",
                    "--repeats",
                    "3",
                    "--out",
                    str(out),
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=60,
            )
            self.assertEqual(result.returncode, 2)
            self.assertEqual(json.loads(result.stdout)["error"]["code"], "insufficient_resources")
            self.assertFalse(out.exists())

            # Invalid repeats/ratio are refused as bad arguments.
            for args in (
                ["--repeats", "2"],
                ["--warmup", "0"],
                ["--non-ascii-ratio", "1.5"],
            ):
                result = subprocess.run(
                    [
                        sys.executable,
                        str(BENCH),
                        "--binary",
                        "ignored-binary",
                        "--sizes",
                        "60",
                        "--repeats",
                        "3",
                        "--out",
                        str(root / "never2.json"),
                    ]
                    + args,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                    timeout=60,
                )
                payload = json.loads(result.stdout)
                self.assertEqual(payload["error"]["code"], "bad_arguments", args)


if __name__ == "__main__":
    unittest.main()
