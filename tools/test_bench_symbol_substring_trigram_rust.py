#!/usr/bin/env python3
"""Unit/negative-control tests for the Rust trigram probe harness (#113)."""

import hashlib
import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

harness_path = Path(__file__).with_name("bench-symbol-substring-trigram-rust.py")
spec = importlib.util.spec_from_file_location("bench_rust", harness_path)
assert spec is not None and spec.loader is not None
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)

RECALL = module.RECALL


def oracle_for(query, entries, total_matches=None):
    top_k = entries[:20]
    return {
        "total_matches": len(entries) if total_matches is None else total_matches,
        "top_k": top_k,
        "total_symbols": 100,
    }


def entry(symbol_id, name):
    return {
        "symbol_id": symbol_id,
        "name": name,
        "scheme": "l1",
        "kind": "function",
        "lang": "c",
        "container": None,
    }


def work_for(query, **overrides):
    query_bytes = query.encode("utf-8")
    grams = max(0, len(query_bytes) - 2)
    base = {
        "algorithm": module.RUST_ALGORITHM,
        "trigram_bytes": 3,
        "k": 20,
        "max_postings_entries_accessed": 4096,
        "max_total_postings_reads": 4096,
        "max_candidate_rows_accessed": 4096,
        "query_bytes_len": len(query_bytes),
        "query_trigram_occurrences": grams,
        "distinct_query_trigrams": grams,
        "postings_lists_fetched": grams,
        "missing_trigram_count": 0,
        "postings_entries_accessed": 0,
        "total_postings_reads": 0,
        "postings_membership_probes": 0,
        "postings_membership_equality_reads": 0,
        "gram_membership_checks": 0,
        "candidate_rows_accessed": 0,
        "exact_matches_seen": 0,
        "entries_returned": 0,
        "driver_gram_hex": "616263",
        "driver_postings_length": 0,
    }
    base.update(overrides)
    return base


def complete_result(query, entries, **work_overrides):
    work = work_for(query, **work_overrides)
    work["entries_returned"] = len(entries)
    if "exact_matches_seen" not in work_overrides:
        work["exact_matches_seen"] = len(entries)
    if "driver_postings_length" not in work_overrides:
        work["driver_postings_length"] = work["postings_entries_accessed"]
    return {
        "id": "q",
        "query": query,
        "snapshot_id": "gen-test",
        "outcome": "complete",
        "partial_reason": None,
        "entries": entries,
        "work": work,
    }


class QuerySetAndHarnessContractTest(unittest.TestCase):
    def test_frozen_query_sets_and_combined_order_are_unchanged(self):
        baseline_path = Path(__file__).with_name("symbol-substring-recall-queries.json")
        holdout_path = Path(__file__).with_name(
            "symbol-substring-trigram-holdout-queries.json"
        )
        baseline = RECALL.load_query_file(baseline_path)
        self.assertEqual(len(baseline["queries"]), 36)
        self.assertEqual(baseline["sha256"], module.EXPECTED_BASELINE_QUERY_SHA256)
        holdout = module.TRIGRAM.load_holdout_file(holdout_path, baseline["queries"])
        self.assertEqual(len(holdout["queries"]), 16)
        combined = [item["id"] for item in baseline["queries"]] + [
            item["id"] for item in holdout["queries"]
        ]
        self.assertEqual(len(combined), 52)
        order_sha = hashlib.sha256(
            json.dumps(combined, ensure_ascii=False).encode("utf-8")
        ).hexdigest()
        self.assertEqual(order_sha, module.EXPECTED_COMBINED_ORDER_SHA256)

    def test_harness_output_dir_must_be_outside_index_and_not_overwrite(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            index = root / "index"
            index.mkdir()
            current = index / "CURRENT"
            sqlite = index / "index.sqlite"
            manifest = index / "manifest.json"
            current.write_text("gen-abc-123456789\n", encoding="utf-8")
            sqlite.write_bytes(b"SQLITE_SENTINEL_BYTES")
            manifest.write_text("{\"sentinel\":true}\n", encoding="utf-8")
            before = (current.read_bytes(), sqlite.read_bytes(), manifest.read_bytes())

            for target in (
                index,
                index / "new-out",
                index / "CURRENT",
                index / "nested" / "out",
                root / "CURRENT",
                root / "index.sqlite",
                root / "manifest.json",
            ):
                with self.assertRaises(ValueError, msg=str(target)):
                    module.validate_harness_output_dir(index, target)
                if target not in (index, current, sqlite, manifest):
                    self.assertFalse(target.exists(), str(target))

            existing_file = root / "existing.json"
            existing_file.write_text("keep-me\n", encoding="utf-8")
            with self.assertRaises(ValueError):
                module.validate_harness_output_dir(index, existing_file)
            self.assertEqual(existing_file.read_text(encoding="utf-8"), "keep-me\n")

            nonempty = root / "nonempty"
            nonempty.mkdir()
            (nonempty / "old.txt").write_text("old\n", encoding="utf-8")
            with self.assertRaises(ValueError):
                module.validate_harness_output_dir(index, nonempty)
            self.assertEqual(
                (nonempty / "old.txt").read_text(encoding="utf-8"), "old\n"
            )

            empty = root / "empty-out"
            empty.mkdir()
            self.assertEqual(
                module.validate_harness_output_dir(index, empty), empty.resolve()
            )
            fresh = root / "fresh" / "nested-out"
            self.assertEqual(
                module.validate_harness_output_dir(index, fresh), fresh.resolve()
            )
            self.assertFalse(fresh.exists())
            self.assertEqual(
                (current.read_bytes(), sqlite.read_bytes(), manifest.read_bytes()),
                before,
            )


class RustValidatorNegativeControlTest(unittest.TestCase):
    def assert_invalid(self, actual, oracle, query, label):
        validation = module.validate_rust_result(actual, oracle, query, "gen-test")
        self.assertFalse(validation["consistent"], label)
        self.assertTrue(validation["issues"], label)
        self.assertTrue(all(isinstance(issue, str) for issue in validation["issues"]))

    def test_complete_must_match_all_oracle_matches_and_driver_exhaustion(self):
        entries = [entry(1, "dup_one"), entry(2, "dup_two")]
        oracle = oracle_for("dup", entries, 2)
        good = complete_result(
            "dup",
            entries,
            postings_entries_accessed=2,
            total_postings_reads=2,
            driver_postings_length=2,
        )
        validation = module.validate_rust_result(good, oracle, "dup", "gen-test")
        self.assertTrue(validation["consistent"], validation["issues"])
        self.assertTrue(validation["supported"])

        missing_match = copy_result(good)
        missing_oracle = oracle_for("dup", entries + [entry(3, "dup_three")], 3)
        self.assert_invalid(missing_match, missing_oracle, "dup", "complete missed oracle match")

        incomplete_driver = copy_result(good)
        incomplete_driver["work"]["postings_entries_accessed"] = 1
        incomplete_driver["work"]["total_postings_reads"] = 1
        self.assert_invalid(
            incomplete_driver, oracle, "dup", "complete did not consume driver postings"
        )

        wrong_order = copy_result(good)
        wrong_order["entries"] = list(reversed(entries))
        self.assert_invalid(wrong_order, oracle, "dup", "wrong entry order")

        wrong_snapshot = copy_result(good)
        wrong_snapshot["snapshot_id"] = "gen-other"
        self.assert_invalid(wrong_snapshot, oracle, "dup", "snapshot echo mismatch")

        wrong_relation = copy_result(good)
        wrong_relation["work"]["total_postings_reads"] = 3
        self.assert_invalid(wrong_relation, oracle, "dup", "read relation mismatch")

        over_budget = copy_result(good)
        over_budget["work"]["total_postings_reads"] = 4097
        self.assert_invalid(over_budget, oracle, "dup", "total reads over budget")

    def test_truncated_k_plus_one_and_partial_budget_checks(self):
        entries = [entry(index + 1, "dup_%02d" % index) for index in range(21)]
        oracle = oracle_for("dup", entries, 21)
        truncated = complete_result("dup", entries[:20], exact_matches_seen=21)
        truncated["outcome"] = "truncated"
        truncated["work"]["postings_entries_accessed"] = 21
        truncated["work"]["total_postings_reads"] = 21
        truncated["work"]["driver_postings_length"] = 21
        validation = module.validate_rust_result(truncated, oracle, "dup", "gen-test")
        self.assertTrue(validation["consistent"], validation["issues"])

        fewer = copy_result(truncated)
        fewer["entries"] = truncated["entries"][:19]
        fewer["work"]["entries_returned"] = 19
        self.assert_invalid(fewer, oracle, "dup", "truncated fewer than K")

        no_k_plus_one = copy_result(truncated)
        no_k_plus_one["work"]["exact_matches_seen"] = 20
        self.assert_invalid(no_k_plus_one, oracle, "dup", "truncated without K+1")

        partial_oracle = oracle_for("dup", entries[:4], 4)
        partial = complete_result(
            "dup",
            entries[:4],
            postings_entries_accessed=100,
            total_postings_reads=4096,
            postings_membership_probes=3000,
            postings_membership_equality_reads=996,
            driver_postings_length=200,
            exact_matches_seen=4,
        )
        partial["outcome"] = "partial"
        partial["partial_reason"] = "postings_budget_exhausted"
        validation = module.validate_rust_result(partial, partial_oracle, "dup", "gen-test")
        self.assertTrue(validation["consistent"], validation["issues"])
        self.assertTrue(validation["partial"])

        no_budget_hit = copy_result(partial)
        no_budget_hit["work"]["total_postings_reads"] = 100
        no_budget_hit["work"]["postings_membership_probes"] = 0
        no_budget_hit["work"]["postings_membership_equality_reads"] = 0
        no_budget_hit["work"]["postings_entries_accessed"] = 100
        self.assert_invalid(
            no_budget_hit, partial_oracle, "dup", "partial without budget hit"
        )

        candidate_partial = complete_result(
            "dup",
            [],
            postings_entries_accessed=2,
            total_postings_reads=2,
            driver_postings_length=2,
            candidate_rows_accessed=4096,
            exact_matches_seen=0,
        )
        candidate_partial["outcome"] = "partial"
        candidate_partial["partial_reason"] = "candidate_budget_exhausted"
        empty_oracle = oracle_for("dup", entries[:1], 1)
        validation = module.validate_rust_result(
            candidate_partial, empty_oracle, "dup", "gen-test"
        )
        self.assertTrue(validation["consistent"], validation["issues"])

        bad_candidate = copy_result(candidate_partial)
        bad_candidate["work"]["candidate_rows_accessed"] = 10
        self.assert_invalid(
            bad_candidate, empty_oracle, "dup", "candidate partial under candidate cap"
        )

    def test_unsupported_is_explicit_and_not_no_match(self):
        oracle = oracle_for("_t", [entry(1, "_t_symbol")], 1)
        unsupported_work = work_for("_t")
        unsupported_work["driver_gram_hex"] = None
        unsupported = {
            "id": "short",
            "query": "_t",
            "snapshot_id": "gen-test",
            "outcome": "unsupported",
            "partial_reason": None,
            "entries": [],
            "work": unsupported_work,
        }
        validation = module.validate_rust_result(
            unsupported, oracle, "_t", "gen-test"
        )
        self.assertTrue(validation["consistent"], validation["issues"])
        self.assertTrue(validation["unsupported"])
        self.assertFalse(validation["supported"])

        fake_complete = copy_result(unsupported)
        fake_complete["outcome"] = "complete"
        self.assert_invalid(fake_complete, oracle, "_t", "short query claimed complete")

        fake_complete_with_entry = copy_result(fake_complete)
        fake_complete_with_entry["entries"] = [entry(1, "_t_symbol")]
        self.assert_invalid(
            fake_complete_with_entry, oracle, "_t", "short query returned entry"
        )

        long_oracle = oracle_for("dup", [entry(1, "dup_one")], 1)
        long = complete_result(
            "dup",
            [entry(1, "dup_one")],
            postings_entries_accessed=1,
            total_postings_reads=1,
            driver_postings_length=1,
        )
        long["outcome"] = "unsupported"
        long["entries"] = []
        long["work"]["entries_returned"] = 0
        long["work"]["exact_matches_seen"] = 0
        self.assert_invalid(long, long_oracle, "dup", "supported query unsupported")


def copy_result(value):
    return json.loads(json.dumps(value))


if __name__ == "__main__":
    unittest.main()
