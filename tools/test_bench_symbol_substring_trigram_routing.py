#!/usr/bin/env python3
"""Unit/negative-control tests for the #115 short/long routing harness."""

import hashlib
import importlib.util
import json
import unittest
from pathlib import Path

harness_path = Path(__file__).with_name("bench-symbol-substring-trigram-routing.py")
spec = importlib.util.spec_from_file_location("bench_routing", harness_path)
assert spec is not None and spec.loader is not None
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)

RECALL = module.RECALL


def oracle_empty(top_k=0):
    return {
        "total_symbols": 0,
        "total_matches": 0,
        "matches_within_scan_budget": 0,
        "k_plus_1_match_ordinal": None,
        "top_k": [],
        "total_matches_excluding_top_k": 0,
    }


def short_probe_item(query="ab"):
    return {
        "id": "q",
        "query": query,
        "snapshot_id": "gen-test",
        "substring": query,
        "limit": 20,
        "outcome": "complete",
        "entries": [],
        "work": {
            "algorithm": RECALL.WORK_ALGORITHM,
            "scan_budget": 4096,
            "scanned_rows": 0,
            "matches_seen": 0,
            "entries_returned": 0,
            "cursor_probes": 1,
            "sqlite_vm_steps": 0,
        },
        "elapsed_ns": 1,
    }


def long_work(query="abc"):
    return {
        "algorithm": module.RUST113.RUST_ALGORITHM,
        "trigram_bytes": 3,
        "k": 20,
        "max_postings_entries_accessed": 4096,
        "max_total_postings_reads": 4096,
        "max_candidate_rows_accessed": 4096,
        "query_bytes_len": len(query.encode("utf-8")),
        "query_trigram_occurrences": max(0, len(query.encode("utf-8")) - 2),
        "distinct_query_trigrams": max(0, len(query.encode("utf-8")) - 2),
        "postings_lists_fetched": max(0, len(query.encode("utf-8")) - 2),
        "missing_trigram_count": max(0, len(query.encode("utf-8")) - 2),
        "postings_entries_accessed": 0,
        "total_postings_reads": 0,
        "postings_membership_probes": 0,
        "postings_membership_equality_reads": 0,
        "gram_membership_checks": 0,
        "candidate_rows_accessed": 0,
        "exact_matches_seen": 0,
        "entries_returned": 0,
        "driver_gram_hex": None,
        "driver_postings_length": 0,
    }


def long_probe_item(query="abc"):
    return {
        "id": "q",
        "query": query,
        "snapshot_id": "gen-test",
        "outcome": "complete",
        "partial_reason": None,
        "entries": [],
        "work": long_work(query),
        "first_elapsed_ns": 1,
        "repeat_count": 100,
        "repeat_elapsed_ns": {},
        "repeat_samples_ns": [1],
        "elapsed_ms": 0.001,
        "validation": {"consistent": True, "issues": []},
    }


def router_item(query, backend, probe, repeat_count=1, calls_before=None, calls_after=None):
    return {
        "id": "q",
        "query": query,
        "query_bytes_len": len(query.encode("utf-8")),
        "snapshot_id": "gen-test",
        "backend": backend,
        "work_backend": backend,
        "outcome": probe["outcome"],
        "partial_reason": probe.get("partial_reason"),
        "entries": probe["entries"],
        "work": probe["work"],
        "calls_before": calls_before or {"baseline_108_short": 0, "prototype_113_long": 0},
        "calls_after": calls_after,
        "repeat_count": repeat_count,
    }


class RoutingHarnessContractTest(unittest.TestCase):
    def test_frozen_query_sets_and_combined_order_are_unchanged(self):
        baseline = RECALL.load_query_file(
            Path(__file__).with_name("symbol-substring-recall-queries.json")
        )
        holdout = module.TRIGRAM.load_holdout_file(
            Path(__file__).with_name("symbol-substring-trigram-holdout-queries.json"),
            baseline["queries"],
        )
        self.assertEqual(len(baseline["queries"]), 36)
        self.assertEqual(baseline["sha256"], module.EXPECTED_BASELINE_QUERY_SHA256)
        self.assertEqual(len(holdout["queries"]), 16)
        combined = [item["id"] for item in baseline["queries"]] + [
            item["id"] for item in holdout["queries"]
        ]
        self.assertEqual(len(combined), 52)
        self.assertEqual(
            hashlib.sha256(
                json.dumps(combined, ensure_ascii=False).encode("utf-8")
            ).hexdigest(),
            module.EXPECTED_COMBINED_ORDER_SHA256,
        )

    def test_generation_sqlite_side_files_detects_only_sqlite_auxiliary_files(self):
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            generation_dir = Path(tmp) / "generations" / "gen-test"
            generation_dir.mkdir(parents=True)
            db_path = generation_dir / "index.sqlite"
            db_path.write_bytes(b"x")
            (generation_dir / "manifest.json").write_text("{}", encoding="utf-8")
            self.assertEqual(module.generation_sqlite_side_files(db_path), [])
            (generation_dir / "index.sqlite-wal").write_bytes(b"")
            (generation_dir / "index.sqlite-shm").write_bytes(b"")
            self.assertEqual(
                module.generation_sqlite_side_files(db_path),
                ["index.sqlite-shm", "index.sqlite-wal"],
            )

    def test_router_probe_top_level_accepts_valid_and_rejects_identity_budget_mismatches(self):
        report = {
            "schema_version": 1,
            "kind": module.ROUTER_KIND,
            "snapshot_id": "gen-test",
            "binding": {
                "snapshot_id": "gen-test",
                "baseline_snapshot_id": "gen-test",
                "prototype_snapshot_id": "gen-test",
                "database_path": "/tmp/idx/generations/gen-test/index.sqlite",
                "read_only": True,
                "symbol_count": 10,
                "symbol_table_fingerprint": "ab" * 32,
            },
            "budgets": {
                "k": 20,
                "max_postings_entries_accessed": 4096,
                "max_total_postings_reads": 4096,
                "max_candidate_rows_accessed": 4096,
            },
            "repeats": 3,
            "query_count": 2,
            "queries": [{}, {}],
            "init": {
                "outer_init_wall_ns": 1,
                "open_baseline_108_ns": 1,
                "open_prototype_113_ns": 1,
                "total_init_ns": 1,
                "prototype_build": {},
            },
            "memory_process": {"peak_rss_kb": 1},
            "backend_call_counts": {"baseline_108_short": 1, "prototype_113_long": 1},
        }
        module.validate_router_probe_top_level(
            report,
            "gen-test",
            "/tmp/idx/generations/gen-test/index.sqlite",
            10,
            3,
            2,
        )
        cases = [
            ("kind", lambda r: r.__setitem__("kind", "other")),
            ("snapshot", lambda r: r.__setitem__("snapshot_id", "other")),
            ("baseline_snapshot", lambda r: r["binding"].__setitem__("baseline_snapshot_id", "other")),
            ("prototype_snapshot", lambda r: r["binding"].__setitem__("prototype_snapshot_id", "other")),
            ("read_only", lambda r: r["binding"].__setitem__("read_only", False)),
            ("symbol_count", lambda r: r["binding"].__setitem__("symbol_count", 9)),
            ("database_path", lambda r: r["binding"].__setitem__("database_path", "/tmp/other/index.sqlite")),
            ("budget", lambda r: r["budgets"].__setitem__("max_total_postings_reads", 4095)),
            ("repeats", lambda r: r.__setitem__("repeats", 2)),
            ("query_count", lambda r: r.__setitem__("query_count", 1)),
            ("queries_len", lambda r: r.__setitem__("queries", [{}])),
            ("missing_init", lambda r: r.pop("init")),
            ("missing_peak", lambda r: r["memory_process"].pop("peak_rss_kb")),
            ("missing_counts", lambda r: r["backend_call_counts"].__setitem__("baseline_108_short", -1)),
        ]
        for label, mutate in cases:
            mutated = json.loads(json.dumps(report))
            mutate(mutated)
            with self.assertRaises(ValueError, msg=label):
                module.validate_router_probe_top_level(
                    mutated,
                    "gen-test",
                    "/tmp/idx/generations/gen-test/index.sqlite",
                    10,
                    3,
                    2,
                )

    def test_route_entry_requires_exclusive_selected_backend_and_original_payload_work(self):
        combined = {"id": "q", "query": "ab"}
        oracle = oracle_empty()
        baseline = short_probe_item("ab")
        prototype = long_probe_item("ab")
        router = router_item(
            "ab",
            "baseline_108_short",
            baseline,
            repeat_count=1,
            calls_after={"baseline_108_short": 2, "prototype_113_long": 0},
        )
        previous = {"baseline_108_short": 0, "prototype_113_long": 0}
        issues = module.validate_route_entry(
            router, combined, "baseline_108_short", baseline, prototype, previous, oracle, "gen-test"
        )
        self.assertEqual(issues, [])

        # Short query must not call long backend or differ from original #108.
        wrong_cross = json.loads(json.dumps(router))
        wrong_cross["calls_after"] = {"baseline_108_short": 2, "prototype_113_long": 1}
        issues = module.validate_route_entry(
            wrong_cross, combined, "baseline_108_short", baseline, prototype, previous, oracle, "gen-test"
        )
        self.assertTrue(any("exclusive delta" in issue for issue in issues), issues)
        wrong_short = json.loads(json.dumps(router))
        wrong_short["outcome"] = "budget_exhausted"
        issues = module.validate_route_entry(
            wrong_short, combined, "baseline_108_short", baseline, prototype, previous, oracle, "gen-test"
        )
        self.assertTrue(any("short outcome differs" in issue for issue in issues), issues)

        # Long query: exclusive long call, original #113 payload/work equality.
        combined_long = {"id": "q", "query": "abc"}
        baseline_long = short_probe_item("abc")
        baseline_long["substring"] = "abc"
        prototype_long = long_probe_item("abc")
        router_long = router_item(
            "abc",
            "prototype_113_long",
            prototype_long,
            repeat_count=1,
            calls_after={"baseline_108_short": 0, "prototype_113_long": 2},
        )
        issues = module.validate_route_entry(
            router_long,
            combined_long,
            "prototype_113_long",
            baseline_long,
            prototype_long,
            previous,
            oracle_empty(),
            "gen-test",
        )
        self.assertEqual(issues, [], issues)
        wrong_long = json.loads(json.dumps(router_long))
        wrong_long["work"]["total_postings_reads"] = 1
        issues = module.validate_route_entry(
            wrong_long,
            combined_long,
            "prototype_113_long",
            baseline_long,
            prototype_long,
            previous,
            oracle_empty(),
            "gen-test",
        )
        self.assertTrue(any("work counters" in issue for issue in issues), issues)
        cross_long = json.loads(json.dumps(router_long))
        cross_long["calls_before"] = {"baseline_108_short": 1, "prototype_113_long": 0}
        issues = module.validate_route_entry(
            cross_long,
            combined_long,
            "prototype_113_long",
            baseline_long,
            prototype_long,
            {"baseline_108_short": 0, "prototype_113_long": 0},
            oracle_empty(),
            "gen-test",
        )
        self.assertTrue(any("calls_before" in issue for issue in issues), issues)


if __name__ == "__main__":
    unittest.main()
