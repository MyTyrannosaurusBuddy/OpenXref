#!/usr/bin/env python3
"""Unit/negative-control tests for the #114 sidecar harness."""

import hashlib
import importlib.util
import json
import unittest
from pathlib import Path

harness_path = Path(__file__).with_name("bench-symbol-substring-trigram-sidecar.py")
spec = importlib.util.spec_from_file_location("bench_sidecar", harness_path)
assert spec is not None and spec.loader is not None
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)

RECALL = module.RECALL


def entry(symbol_id, name):
    return {
        "symbol_id": symbol_id,
        "name": name,
        "scheme": "l1",
        "kind": "function",
        "lang": "c",
        "container": None,
    }


def payload(outcome="complete", entries=None, work=None):
    return {
        "outcome": outcome,
        "partial_reason": None,
        "entries": entries or [],
        "work": work
        or {
            "algorithm": module.RUST113.RUST_ALGORITHM,
            "total_postings_reads": 1,
            "entries_returned": len(entries or []),
        },
    }


def build_report():
    return {
        "schema_version": 1,
        "kind": module.PROBE_KIND,
        "mode": "build",
        "snapshot_id": "gen-test",
        "binding": {
            "snapshot_id": "gen-test",
            "read_only": True,
            "symbol_count": 10,
            "database_path": "/tmp/idx/generations/gen-test/index.sqlite",
            "symbol_table_fingerprint": "ab" * 32,
        },
        "budgets": {
            "k": 20,
            "max_postings_entries_accessed": 4096,
            "max_total_postings_reads": 4096,
            "max_candidate_rows_accessed": 4096,
        },
        "repeats": 3,
        "query_count": 52,
        "queries": [{} for _ in range(52)],
        "sidecar_write": {"bytes_written": 123, "blake3": "cd" * 32, "write_ns": 5},
        "build": {"total_build_ns": 10},
        "sidecar_load": None,
        "index_open_wall_ns": 10,
        "index_ready_plus_first_query_ns": 20,
    }


def open_report():
    report = build_report()
    report["mode"] = "open"
    report["sidecar_write"] = None
    report["build"] = None
    report["sidecar_load"] = {
        "sidecar_file_bytes": 123,
        "sidecar_checksum_blake3": "cd" * 32,
        "total_open_ns": 10,
    }
    return report


def validate(report, mode="build"):
    module.validate_sidecar_probe_top_level(
        report,
        mode,
        "gen-test",
        "/tmp/idx/generations/gen-test/index.sqlite",
        10,
        3,
        52,
    )


class SidecarHarnessContractTest(unittest.TestCase):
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
        order_sha = hashlib.sha256(
            json.dumps(combined, ensure_ascii=False).encode("utf-8")
        ).hexdigest()
        self.assertEqual(order_sha, module.EXPECTED_COMBINED_ORDER_SHA256)

    def test_probe_top_level_validation_accepts_build_and_open_and_rejects_mismatches(self):
        validate(build_report(), "build")
        validate(open_report(), "open")

        mutations = []
        cases = [
            ("kind", lambda r: r.__setitem__("kind", "other")),
            ("mode", lambda r: r.__setitem__("mode", "open")),
            ("snapshot", lambda r: r.__setitem__("snapshot_id", "other")),
            ("binding_snapshot", lambda r: r["binding"].__setitem__("snapshot_id", "other")),
            ("read_only", lambda r: r["binding"].__setitem__("read_only", False)),
            ("symbol_count", lambda r: r["binding"].__setitem__("symbol_count", 9)),
            ("database_path", lambda r: r["binding"].__setitem__("database_path", "/tmp/other/index.sqlite")),
            ("budget", lambda r: r["budgets"].__setitem__("max_total_postings_reads", 4095)),
            ("repeats", lambda r: r.__setitem__("repeats", 2)),
            ("query_count", lambda r: r.__setitem__("query_count", 51)),
            ("queries_len", lambda r: r.__setitem__("queries", [{}] * 51)),
            ("missing_build", lambda r: r.__setitem__("build", None)),
            ("build_has_sidecar_load", lambda r: r.__setitem__("sidecar_load", {})),
            ("wall_ns_missing", lambda r: r.pop("index_open_wall_ns")),
            ("ready_ns_missing", lambda r: r.pop("index_ready_plus_first_query_ns")),
        ]
        for label, mutate in cases:
            report = build_report()
            mutate(report)
            with self.assertRaises(ValueError, msg=label):
                validate(report, "build")
        open_cases = [
            ("missing_load", lambda r: r.__setitem__("sidecar_load", None)),
            ("has_sidecar_write", lambda r: r.__setitem__("sidecar_write", {})),
            ("has_build", lambda r: r.__setitem__("build", {})),
            ("zero_load_bytes", lambda r: r["sidecar_load"].__setitem__("sidecar_file_bytes", 0)),
            ("bad_load_blake3", lambda r: r["sidecar_load"].__setitem__("sidecar_checksum_blake3", "short")),
        ]
        for label, mutate in open_cases:
            report = open_report()
            mutate(report)
            with self.assertRaises(ValueError, msg=label):
                validate(report, "open")

    def test_roundtrip_compare_detects_state_identity_and_work_mismatches(self):
        base = payload("complete", [entry(1, "alpha"), entry(2, "beta")], {"algorithm": "a", "total_postings_reads": 3, "entries_returned": 2})
        self.assertEqual(module.compare_query_payload_work(base, base, "same"), [])
        for label, mutate in [
            ("outcome", lambda p: p.__setitem__("outcome", "partial")),
            ("partial_reason", lambda p: p.__setitem__("partial_reason", "postings_budget_exhausted")),
            ("entries_order", lambda p: p.__setitem__("entries", list(reversed(p["entries"])))),
            ("entries_identity", lambda p: p["entries"][0].__setitem__("container", "Outer")),
            ("work", lambda p: p["work"].__setitem__("total_postings_reads", 4)),
        ]:
            actual = json.loads(json.dumps(base))
            mutate(actual)
            issues = module.compare_query_payload_work(actual, base, label)
            self.assertTrue(issues, label)
            self.assertTrue(all(isinstance(issue, str) for issue in issues), label)
        algorithm_only = payload("complete", [entry(1, "alpha")], {"algorithm": "different", "total_postings_reads": 2, "entries_returned": 1})
        expected = payload("complete", [entry(1, "alpha")], {"algorithm": "base", "total_postings_reads": 2, "entries_returned": 1})
        self.assertEqual(module.compare_query_payload_work(algorithm_only, expected, "algo"), [])


if __name__ == "__main__":
    unittest.main()
