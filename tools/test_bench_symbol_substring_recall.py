#!/usr/bin/env python3
"""Regression and negative-control tests for tools/bench-symbol-substring-recall.py."""

import importlib.util
import unittest
from pathlib import Path

path = Path(__file__).with_name("bench-symbol-substring-recall.py")
spec = importlib.util.spec_from_file_location("bench_symbol_substring_recall", path)
module = importlib.util.module_from_spec(spec)
assert spec.loader is not None
spec.loader.exec_module(module)


def symbol(symbol_id, name, scheme="l1", kind="function", lang="c", container=None):
    return {
        "symbol_id": symbol_id,
        "name": name,
        "scheme": scheme,
        "kind": kind,
        "lang": lang,
        "container": container,
    }


def actual_result(outcome, entries, scanned_rows=4096, matches_seen=None, vm_steps=10):
    if matches_seen is None:
        matches_seen = len(entries)
    return {
        "outcome": outcome,
        "limit": module.FIXED_K,
        "entries": entries,
        "work": {
            "algorithm": module.WORK_ALGORITHM,
            "scan_budget": module.SCAN_BUDGET,
            "scanned_rows": scanned_rows,
            "matches_seen": matches_seen,
            "entries_returned": len(entries),
            "cursor_probes": 1,
            "sqlite_vm_steps": vm_steps,
        },
    }


def per_query(symbols, qid, query, actual, tags=None):
    oracle = module.oracle_for_query(symbols, query, module.FIXED_K)
    comparison = module.validate_query_result(actual, oracle, module.FIXED_K)
    return {
        "id": qid,
        "query": query,
        "tags": tags or ["synthetic"],
        "oracle": oracle,
        "actual": {
            "outcome": actual["outcome"],
            "limit": actual["limit"],
            "top_k": actual["entries"],
            "work": actual["work"],
            "elapsed_ms": 1.25,
        },
        "comparison": comparison,
    }


def boundary_table(filler_count, last_name, last_id=5000):
    """True 4096/4097-row synthetic table: all filler rows sort before `zzz_*`."""
    rows = [symbol(1 + index, "aaa_filler_%04d" % index) for index in range(filler_count)]
    rows.append(symbol(last_id, last_name))
    return rows


class QuerySetContractTest(unittest.TestCase):
    def test_fixed_query_set_schema_count_and_required_coverage(self):
        info = module.load_query_file(Path(__file__).with_name("symbol-substring-recall-queries.json"))
        self.assertEqual(info["k"], 20)
        self.assertGreaterEqual(len(info["queries"]), 24)
        self.assertEqual(len(info["queries"]), 36)
        self.assertEqual(len(info["queries"]), len({q["id"] for q in info["queries"]}))
        self.assertTrue(info["selection_rule"]["frozen_before_108_results"])
        self.assertIn("Fixed 36", info["selection_rule"]["summary"])
        self.assertGreater(len(info["sha256"]), 32)
        for tag in info["required_coverage_tags"]:
            self.assertGreater(
                info["tag_counts"].get(tag, 0), 0, "required coverage tag missing: {}".format(tag)
            )
        queries = {q["id"]: q for q in info["queries"]}
        self.assertEqual(queries["no_hit_ascii_1"]["query"], "zzz_no_such_symbol_9f3a1c")
        self.assertIn("budget_boundary", queries["lex_boundary_inside_4096"]["tags"])
        self.assertIn("budget_boundary", queries["lex_boundary_outside_4097"]["tags"])
        self.assertIn("middle_match", queries["mid_RNO_EP"]["tags"])
        self.assertIn("end_match", queries["end_EPROCLIM"]["tags"])
        self.assertIn("36-query", module.BOUNDARY)
        self.assertTrue(any("36-query" in item for item in module.LIMITATIONS))


class OracleAndValidatorTest(unittest.TestCase):
    def test_oracle_uses_utf8_byte_order_literal_match_and_preserves_same_name_ids(self):
        symbols = [
            symbol(30, "dup", scheme="scip", kind="external", lang=""),
            symbol(10, "dup", scheme="l1", kind="function", lang="c"),
            symbol(20, "dup", scheme="l1", kind="variable", lang="c", container="Outer"),
            symbol(40, "a_b"),
            symbol(41, "alpha_beta"),
            symbol(42, "a%b"),
            symbol(43, "caf\u00e9_middle"),
            symbol(44, "cafe\u0301_middle"),
            symbol(45, "prefix_needle_tail"),
        ]
        symbols.sort(key=lambda entry: (entry["name"].encode("utf-8"), entry["symbol_id"]))
        dup = module.oracle_for_query(symbols, "dup", module.FIXED_K)
        self.assertEqual(dup["total_matches"], 3)
        self.assertEqual(dup["total_symbols"], len(symbols))
        self.assertIsNone(dup["k_plus_1_match_ordinal"])
        self.assertEqual([entry["symbol_id"] for entry in dup["top_k"]], [10, 20, 30])
        self.assertEqual([entry["container"] for entry in dup["top_k"]], [None, "Outer", None])
        self.assertEqual(dup["position_classes"]["whole"], 3)

        literal_under = module.oracle_for_query(symbols, "a_b", module.FIXED_K)
        self.assertEqual([entry["name"] for entry in literal_under["top_k"]], ["a_b", "alpha_beta"])
        literal_pct = module.oracle_for_query(symbols, "a%b", module.FIXED_K)
        self.assertEqual([entry["name"] for entry in literal_pct["top_k"]], ["a%b"])
        middle = module.oracle_for_query(symbols, "needle", module.FIXED_K)
        self.assertEqual(middle["position_classes"], {"whole": 0, "prefix": 0, "suffix": 0, "middle": 1})
        nfc = module.oracle_for_query(symbols, "caf\u00e9", module.FIXED_K)
        nfd = module.oracle_for_query(symbols, "cafe\u0301", module.FIXED_K)
        self.assertEqual([entry["name"] for entry in nfc["top_k"]], ["caf\u00e9_middle"])
        self.assertEqual([entry["name"] for entry in nfd["top_k"]], ["cafe\u0301_middle"])
        no_hit = module.oracle_for_query(symbols, "zzz_absent", module.FIXED_K)
        self.assertEqual(no_hit["total_matches"], 0)
        self.assertIsNone(no_hit["first_match_ordinal"])
        self.assertEqual(no_hit["top_k"], [])
        expected = module.expected_query_result(no_hit, module.FIXED_K)
        self.assertEqual(expected["outcome"], "complete")
        self.assertEqual(expected["entries"], [])
        self.assertEqual(expected["scanned_rows"], len(symbols))
        self.assertEqual(expected["matches_seen"], 0)

    def test_expected_state_and_true_4096_4097_row_boundaries(self):
        # 4096 total rows: 4095 filler + one match at ordinal 4096.
        inside = boundary_table(4095, "zzz_inside_needle", 5000)
        self.assertEqual(len(inside), 4096)
        oracle_inside = module.oracle_for_query(inside, "inside_needle", module.FIXED_K)
        self.assertEqual(oracle_inside["total_symbols"], 4096)
        self.assertEqual(oracle_inside["total_matches"], 1)
        self.assertEqual(oracle_inside["matches_within_scan_budget"], 1)
        self.assertEqual(oracle_inside["first_match_ordinal"], 4096)
        self.assertIsNone(oracle_inside["k_plus_1_match_ordinal"])
        self.assertEqual([entry["symbol_id"] for entry in oracle_inside["top_k"]], [5000])
        expected_inside = module.expected_query_result(oracle_inside, module.FIXED_K)
        self.assertEqual(expected_inside["outcome"], "budget_exhausted")
        self.assertEqual(
            [entry["symbol_id"] for entry in expected_inside["entries"]], [5000]
        )
        self.assertEqual(expected_inside["scanned_rows"], 4096)
        self.assertEqual(expected_inside["matches_seen"], 1)

        valid_inside = actual_result(
            "budget_exhausted", oracle_inside["top_k"], scanned_rows=4096, matches_seen=1
        )
        validated_inside = module.validate_query_result(
            valid_inside, oracle_inside, module.FIXED_K
        )
        self.assertTrue(validated_inside["consistent"], validated_inside["issues"])
        self.assertEqual(validated_inside["expected_outcome"], "budget_exhausted")
        self.assertEqual(validated_inside["budget_in_scope_missed_count"], 0)
        self.assertEqual(validated_inside["missed_oracle_top_k_count"], 0)

        # Negative control: empty entries when a match was inside the first 4096
        # rows is an IN-BUDGET RECALL MISS, not an acceptable budget partial.
        missed_inside = actual_result(
            "budget_exhausted", [], scanned_rows=4096, matches_seen=0
        )
        rejected_inside = module.validate_query_result(
            missed_inside, oracle_inside, module.FIXED_K
        )
        self.assertFalse(rejected_inside["consistent"])
        self.assertEqual(rejected_inside["budget_in_scope_missed_count"], 1)
        self.assertEqual(rejected_inside["budget_in_scope_missed_symbol_ids"], [5000])
        self.assertEqual(rejected_inside["expected_entries_count"], 1)
        self.assertTrue(
            any("in-budget recall miss" in issue for issue in rejected_inside["issues"]),
            rejected_inside["issues"],
        )
        # Claiming complete/truncated for the same 4096-row table is also rejected.
        false_truncated = actual_result(
            "truncated", oracle_inside["top_k"], scanned_rows=4096, matches_seen=21
        )
        self.assertFalse(
            module.validate_query_result(false_truncated, oracle_inside, module.FIXED_K)[
                "consistent"
            ]
        )

        # 4097 total rows: 4096 filler + one late match at ordinal 4097.
        outside = boundary_table(4096, "zzz_late_needle", 5001)
        self.assertEqual(len(outside), 4097)
        oracle_outside = module.oracle_for_query(outside, "late_needle", module.FIXED_K)
        self.assertEqual(oracle_outside["total_symbols"], 4097)
        self.assertEqual(oracle_outside["total_matches"], 1)
        self.assertEqual(oracle_outside["matches_within_scan_budget"], 0)
        self.assertEqual(oracle_outside["first_match_ordinal"], 4097)
        self.assertEqual([entry["symbol_id"] for entry in oracle_outside["top_k"]], [5001])
        expected_outside = module.expected_query_result(oracle_outside, module.FIXED_K)
        self.assertEqual(expected_outside["outcome"], "budget_exhausted")
        self.assertEqual(expected_outside["entries"], [])
        self.assertEqual(expected_outside["scanned_rows"], 4096)
        self.assertEqual(expected_outside["matches_seen"], 0)
        budget_empty = actual_result(
            "budget_exhausted", [], scanned_rows=4096, matches_seen=0
        )
        validated_outside = module.validate_query_result(
            budget_empty, oracle_outside, module.FIXED_K
        )
        self.assertTrue(validated_outside["consistent"], validated_outside["issues"])
        self.assertEqual(validated_outside["missed_oracle_top_k_count"], 1)
        self.assertEqual(validated_outside["missed_oracle_top_k_symbol_ids"], [5001])
        self.assertEqual(validated_outside["budget_in_scope_missed_count"], 0)
        self.assertEqual(validated_outside["oracle_matches_beyond_k_page"], 1)
        self.assertEqual(validated_outside["oracle_matches_beyond_top_k"], 0)
        self.assertTrue(validated_outside["partial_empty"])
        self.assertTrue(validated_outside["partial_empty_with_oracle_matches"])

        # Negative controls for the 4097-row table: lying that it is complete
        # (and giving the old buggy 4096-scanned complete branch) must return
        # structured issues instead of raising TypeError.
        false_complete = actual_result("complete", [], scanned_rows=4095, matches_seen=0)
        rejected_complete = module.validate_query_result(
            false_complete, oracle_outside, module.FIXED_K
        )
        self.assertFalse(rejected_complete["consistent"])
        self.assertTrue(
            any("complete" in issue for issue in rejected_complete["issues"]),
            rejected_complete["issues"],
        )
        complete_4096 = actual_result("complete", [], scanned_rows=4096, matches_seen=0)
        rejected_4096 = module.validate_query_result(
            complete_4096, oracle_outside, module.FIXED_K
        )
        self.assertFalse(rejected_4096["consistent"])
        self.assertTrue(all(isinstance(issue, str) for issue in rejected_4096["issues"]))
        self.assertTrue(
            any("outcome" in issue for issue in rejected_4096["issues"]),
            rejected_4096["issues"],
        )

    def test_k_plus_1_at_row_4096_is_truncated_and_oversized_complete_is_structured_rejection(self):
        # 4075 filler + 21 matches: the (K+1)-th match is exactly row 4096.
        rows = [symbol(1 + index, "aaa_filler_%04d" % index) for index in range(4075)]
        for index in range(21):
            rows.append(symbol(6000 + index, "zzz_needle_%02d" % index))
        self.assertEqual(len(rows), 4096)
        oracle = module.oracle_for_query(rows, "needle", module.FIXED_K)
        self.assertEqual(oracle["total_symbols"], 4096)
        self.assertEqual(oracle["total_matches"], 21)
        self.assertEqual(oracle["matches_within_scan_budget"], 21)
        self.assertEqual(oracle["k_plus_1_match_ordinal"], 4096)
        expected = module.expected_query_result(oracle, module.FIXED_K)
        self.assertEqual(expected["outcome"], "truncated")
        self.assertEqual(len(expected["entries"]), 20)
        self.assertEqual(expected["scanned_rows"], 4096)
        self.assertEqual(expected["matches_seen"], 21)
        valid = actual_result(
            "truncated", oracle["top_k"], scanned_rows=4096, matches_seen=21
        )
        validated = module.validate_query_result(valid, oracle, module.FIXED_K)
        self.assertTrue(validated["consistent"], validated["issues"])
        self.assertEqual(validated["budget_in_scope_missed_count"], 0)
        self.assertEqual(validated["missed_oracle_top_k_count"], 0)
        self.assertEqual(validated["oracle_matches_beyond_k_page"], 1)
        self.assertEqual(validated["oracle_matches_beyond_top_k"], 1)
        wrong_state = actual_result(
            "budget_exhausted", oracle["top_k"], scanned_rows=4096, matches_seen=20
        )
        rejected = module.validate_query_result(wrong_state, oracle, module.FIXED_K)
        self.assertFalse(rejected["consistent"])
        self.assertTrue(any("outcome" in issue for issue in rejected["issues"]))

        # Small table (<4096 rows) is the true complete case; a complete claim
        # with scanned_rows=4096 must fail with structured issues rather than
        # raising TypeError in the exception branch.
        small_rows = [symbol(1, "alpha"), symbol(2, "beta")]
        small_oracle = module.oracle_for_query(small_rows, "absent", module.FIXED_K)
        valid_complete = actual_result("complete", [], scanned_rows=2, matches_seen=0)
        self.assertTrue(
            module.validate_query_result(valid_complete, small_oracle, module.FIXED_K)[
                "consistent"
            ]
        )
        bad_complete = actual_result("complete", [], scanned_rows=4096, matches_seen=0)
        rejection = module.validate_query_result(bad_complete, small_oracle, module.FIXED_K)
        self.assertFalse(rejection["consistent"])
        self.assertTrue(all(isinstance(issue, str) for issue in rejection["issues"]))
        self.assertTrue(
            any("work.scanned_rows" in issue for issue in rejection["issues"]),
            rejection["issues"],
        )

    def test_partial_budget_distinguishes_budget_in_scope_misses_from_top_k_outside(self):
        # K=20, total matches=20: first 5 matches are inside the first 4096
        # rows, remaining 15 are beyond row 4096 (no K+1 match exists).
        rows = [symbol(1 + index, "aaa_filler_%04d" % index) for index in range(4091)]
        for index in range(5):
            rows.append(symbol(7000 + index, "bbb_needle_%02d" % index))
        for index in range(15):
            rows.append(symbol(7100 + index, "zzz_needle_%02d" % index))
        self.assertEqual(len(rows), 4111)
        oracle = module.oracle_for_query(rows, "needle", module.FIXED_K)
        self.assertEqual(oracle["total_matches"], 20)
        self.assertEqual(oracle["matches_within_scan_budget"], 5)
        self.assertEqual(oracle["k_plus_1_match_ordinal"], None)
        expected = module.expected_query_result(oracle, module.FIXED_K)
        self.assertEqual(expected["outcome"], "budget_exhausted")
        self.assertEqual(expected["entries"], oracle["top_k"][:5])
        self.assertEqual(expected["scanned_rows"], 4096)
        self.assertEqual(expected["matches_seen"], 5)
        valid = actual_result(
            "budget_exhausted", expected["entries"], scanned_rows=4096, matches_seen=5
        )
        result = module.validate_query_result(valid, oracle, module.FIXED_K)
        self.assertTrue(result["consistent"], result["issues"])
        self.assertEqual(result["budget_in_scope_missed_count"], 0)
        self.assertEqual(result["missed_oracle_top_k_count"], 15)
        self.assertEqual(result["oracle_matches_beyond_k_page"], 15)
        self.assertEqual(result["oracle_matches_beyond_top_k"], 0)

        # Returning only 4 of the 5 in-budget matches is an in-budget recall
        # miss (must fail), while the 15 Top-K-outside matches are not
        # budget_in_scope misses.
        missing_one = actual_result(
            "budget_exhausted",
            expected["entries"][:4],
            scanned_rows=4096,
            matches_seen=4,
        )
        rejected = module.validate_query_result(missing_one, oracle, module.FIXED_K)
        self.assertFalse(rejected["consistent"])
        self.assertEqual(rejected["budget_in_scope_missed_count"], 1)
        self.assertEqual(rejected["budget_in_scope_missed_symbol_ids"], [7004])
        self.assertEqual(rejected["missed_oracle_top_k_count"], 16)
        self.assertEqual(rejected["oracle_matches_beyond_top_k"], 0)

    def test_oracle_detects_budget_external_miss_and_same_name_duplicate_ids_are_not_merged(self):
        # Same-name 25 identities: Top-K (20) must keep distinct IDs; K+1 match
        # is ordinal 21, so the exact expected answer is truncated at row 21.
        same_name = [symbol(9000 + index, "dup", kind="function") for index in range(25)]
        same_name.sort(key=lambda entry: (entry["name"].encode("utf-8"), entry["symbol_id"]))
        oracle_dup = module.oracle_for_query(same_name, "dup", module.FIXED_K)
        self.assertEqual(oracle_dup["total_matches"], 25)
        self.assertEqual(oracle_dup["k_plus_1_match_ordinal"], 21)
        self.assertEqual(len(oracle_dup["top_k"]), 20)
        self.assertEqual(
            [entry["symbol_id"] for entry in oracle_dup["top_k"]],
            list(range(9000, 9020)),
        )
        valid_truncated = actual_result(
            "truncated",
            oracle_dup["top_k"],
            scanned_rows=21,
            matches_seen=21,
        )
        validated = module.validate_query_result(valid_truncated, oracle_dup, module.FIXED_K)
        self.assertTrue(validated["consistent"], validated["issues"])
        self.assertEqual(validated["budget_in_scope_missed_count"], 0)
        self.assertEqual(validated["missed_oracle_top_k_count"], 0)
        self.assertEqual(validated["oracle_matches_beyond_k_page"], 5)
        self.assertEqual(validated["oracle_matches_beyond_top_k"], 5)

        # True 4097-row boundary: 4096 filler rows sort before one late match.
        boundary = boundary_table(4096, "zzz_late_needle", 5000)
        self.assertEqual(len(boundary), 4097)
        oracle_boundary = module.oracle_for_query(boundary, "late_needle", module.FIXED_K)
        self.assertEqual(oracle_boundary["total_matches"], 1)
        self.assertEqual(oracle_boundary["matches_within_scan_budget"], 0)
        self.assertEqual(oracle_boundary["first_match_ordinal"], 4097)
        self.assertEqual([entry["symbol_id"] for entry in oracle_boundary["top_k"]], [5000])
        budget_empty = actual_result("budget_exhausted", [], scanned_rows=4096, matches_seen=0)
        validated_boundary = module.validate_query_result(
            budget_empty, oracle_boundary, module.FIXED_K
        )
        self.assertTrue(validated_boundary["consistent"], validated_boundary["issues"])
        self.assertEqual(validated_boundary["budget_in_scope_missed_count"], 0)
        self.assertEqual(validated_boundary["missed_oracle_top_k_count"], 1)
        self.assertEqual(validated_boundary["missed_oracle_top_k_symbol_ids"], [5000])
        self.assertEqual(validated_boundary["oracle_matches_beyond_k_page"], 1)
        self.assertEqual(validated_boundary["oracle_matches_beyond_top_k"], 0)
        self.assertTrue(validated_boundary["partial_empty"])
        self.assertTrue(validated_boundary["partial_empty_with_oracle_matches"])

        items = [
            per_query(same_name, "dup", "dup", valid_truncated, tags=["high_frequency"]),
            per_query(boundary, "late", "late_needle", budget_empty, tags=["sparse", "no_hit"]),
        ]
        summary = module.summarize_results(items)
        self.assertEqual(summary["outcome_counts"], {"truncated": 1, "budget_exhausted": 1})
        self.assertEqual(summary["partial_empty_results"], 1)
        self.assertEqual(summary["partial_empty_with_oracle_matches"], 1)
        self.assertEqual(summary["partial_empty_real_match_fraction"], 1.0)
        self.assertEqual(summary["missed_oracle_top_k_total"], 1)
        self.assertEqual(summary["budget_in_scope_missed_total"], 0)
        self.assertEqual(summary["queries_with_budget_in_scope_misses"], [])
        self.assertEqual(summary["oracle_matches_beyond_k_page_total"], 6)
        self.assertEqual(summary["oracle_matches_beyond_top_k_total"], 5)
        self.assertEqual(summary["complete_empty_no_match"], 0)
        self.assertEqual(summary["all_validation_consistent"], True)

        # Negative control: calling the budget-exhausted empty answer "complete"
        # must fail validation rather than silently treating it as no-match.
        false_complete = actual_result("complete", [], scanned_rows=4095, matches_seen=0)
        bad = module.validate_query_result(false_complete, oracle_boundary, module.FIXED_K)
        self.assertFalse(bad["consistent"])
        self.assertTrue(any("expected" in issue for issue in bad["issues"]))

        # Negative control: merging same-name distinct IDs (duplicate/replacement)
        # must fail validation and lose count/order consistency.
        merged_entries = [dict(oracle_dup["top_k"][0]) for _ in range(20)]
        merged = actual_result("truncated", merged_entries, scanned_rows=21, matches_seen=21)
        bad_merge = module.validate_query_result(merged, oracle_dup, module.FIXED_K)
        self.assertFalse(bad_merge["consistent"])
        self.assertGreater(bad_merge["missed_oracle_top_k_count"], 0)
        self.assertGreater(bad_merge["budget_in_scope_missed_count"], 0)

    def test_validator_negative_controls_for_outcome_identity_work_and_order(self):
        symbols = [symbol(9000 + index, "dup", kind="function") for index in range(25)]
        oracle = module.oracle_for_query(symbols, "dup", module.FIXED_K)
        good_entries = oracle["top_k"]
        good = actual_result("truncated", good_entries, scanned_rows=21, matches_seen=21)
        self.assertTrue(module.validate_query_result(good, oracle, module.FIXED_K)["consistent"])

        def assert_invalid(actual, label):
            result = module.validate_query_result(actual, oracle, module.FIXED_K)
            self.assertFalse(result["consistent"], label)
            self.assertTrue(result["issues"], label)
            self.assertTrue(all(isinstance(issue, str) for issue in result["issues"]), label)

        # Reordered entries (same identities, wrong order).
        swapped = list(good_entries)
        swapped[0], swapped[1] = swapped[1], swapped[0]
        assert_invalid(
            actual_result("truncated", swapped, scanned_rows=21, matches_seen=21),
            "swapped order",
        )
        # Substituted/merged identity.
        merged = list(good_entries)
        merged[1] = dict(merged[0])
        assert_invalid(
            actual_result("truncated", merged, scanned_rows=21, matches_seen=21),
            "merged identity",
        )
        # Wrong outcome state.
        assert_invalid(
            actual_result("complete", good_entries, scanned_rows=21, matches_seen=20),
            "truncated reported complete",
        )
        assert_invalid(
            actual_result("truncated", good_entries[:19], scanned_rows=21, matches_seen=21),
            "truncated fewer than K",
        )
        assert_invalid(
            actual_result("budget_exhausted", good_entries[:5], scanned_rows=4095, matches_seen=5),
            "budget_exhausted wrong outcome/scanned rows",
        )
        assert_invalid(
            actual_result("budget_exhausted", good_entries[:5], scanned_rows=4096, matches_seen=6),
            "budget_exhausted wrong matches_seen",
        )
        # Wrong work counters and unknown outcome.
        wrong_work = actual_result("truncated", good_entries, scanned_rows=21, matches_seen=21)
        wrong_work["work"]["cursor_probes"] = 2
        assert_invalid(wrong_work, "wrong cursor probes")
        wrong_work2 = actual_result("truncated", good_entries, scanned_rows=21, matches_seen=21)
        wrong_work2["work"]["entries_returned"] = 19
        assert_invalid(wrong_work2, "wrong entries_returned")
        wrong_work3 = actual_result("truncated", good_entries, scanned_rows=20, matches_seen=21)
        assert_invalid(wrong_work3, "wrong scanned_rows")
        wrong_work4 = actual_result("truncated", good_entries, scanned_rows=21, matches_seen=20)
        assert_invalid(wrong_work4, "wrong matches_seen")
        unknown = actual_result("complete", [], scanned_rows=0, matches_seen=0)
        unknown["outcome"] = "mystery"
        assert_invalid(unknown, "unknown outcome")

        # Valid partial budget_exhausted case with 5 in-budget entries and 15
        # Top-K-outside matches: consistent, in-scope misses 0, Top-K misses 15.
        rows = [symbol(1 + index, "aaa_filler_%04d" % index) for index in range(4091)]
        for index in range(5):
            rows.append(symbol(7000 + index, "bbb_needle_%02d" % index))
        for index in range(15):
            rows.append(symbol(7100 + index, "zzz_needle_%02d" % index))
        budget_oracle = module.oracle_for_query(rows, "needle", module.FIXED_K)
        expected_entries = module.expected_query_result(budget_oracle, module.FIXED_K)["entries"]
        partial = actual_result(
            "budget_exhausted", expected_entries, scanned_rows=4096, matches_seen=5
        )
        partial_result = module.validate_query_result(partial, budget_oracle, module.FIXED_K)
        self.assertTrue(partial_result["consistent"], partial_result["issues"])
        self.assertEqual(partial_result["budget_in_scope_missed_count"], 0)
        self.assertEqual(partial_result["missed_oracle_top_k_count"], 15)
        self.assertEqual(partial_result["missed_oracle_top_k_symbol_ids"], list(range(7100, 7115)))

        # Same valid partial with wrong work counters is rejected.
        partial_wrong_probe = actual_result(
            "budget_exhausted", expected_entries, scanned_rows=4096, matches_seen=5
        )
        partial_wrong_probe["work"]["cursor_probes"] = 2
        rejected = module.validate_query_result(partial_wrong_probe, budget_oracle, module.FIXED_K)
        self.assertFalse(rejected["consistent"])
        self.assertTrue(any("cursor_probes" in issue for issue in rejected["issues"]))

    def test_declared_tag_audit_rejects_unsupported_or_unknown_tags(self):
        symbols = [symbol(9000 + index, "dup", kind="function") for index in range(25)]
        oracle = module.oracle_for_query(symbols, "dup", module.FIXED_K)
        # 25 same-name rows are medium-frequency whole-name matches, not middle matches.
        self.assertEqual(
            module.validate_declared_tags(
                {"tags": ["medium_frequency", "lex_early", "within_budget", "whole_name"]},
                oracle,
                len(symbols),
            ),
            [],
        )
        issues = module.validate_declared_tags(
            {"tags": ["sparse", "middle_match", "unknown_tag"]}, oracle, len(symbols)
        )
        self.assertEqual(len(issues), 3)
        self.assertTrue(any("sparse" in issue for issue in issues))
        self.assertTrue(any("middle_match" in issue for issue in issues))
        self.assertTrue(any("unknown_tag" in issue for issue in issues))

    def test_summary_distinguishes_complete_empty_from_budget_exhausted_and_computes_fraction(self):
        no_hit_symbols = [symbol(1, "alpha"), symbol(2, "beta")]
        oracle_empty = module.oracle_for_query(no_hit_symbols, "missing", module.FIXED_K)
        complete_empty = actual_result("complete", [], scanned_rows=2, matches_seen=0)
        item_complete = {
            "id": "no_hit",
            "tags": ["no_hit"],
            "oracle": oracle_empty,
            "actual": {
                "outcome": "complete",
                "limit": 20,
                "top_k": [],
                "work": complete_empty["work"],
                "elapsed_ms": 0.5,
            },
            "comparison": module.validate_query_result(complete_empty, oracle_empty, module.FIXED_K),
        }
        late_symbols = boundary_table(4096, "zzz_needle", 5000)
        oracle_late = module.oracle_for_query(late_symbols, "needle", module.FIXED_K)
        budget_empty = actual_result("budget_exhausted", [], scanned_rows=4096, matches_seen=0)
        item_partial_hit = {
            "id": "partial_hit_exists",
            "tags": ["sparse"],
            "oracle": oracle_late,
            "actual": {
                "outcome": "budget_exhausted",
                "limit": 20,
                "top_k": [],
                "work": budget_empty["work"],
                "elapsed_ms": 0.6,
            },
            "comparison": module.validate_query_result(budget_empty, oracle_late, module.FIXED_K),
        }
        oracle_absent = module.oracle_for_query(late_symbols, "absent", module.FIXED_K)
        item_partial_no_match = {
            "id": "partial_hit_missing",
            "tags": ["no_hit"],
            "oracle": oracle_absent,
            "actual": {
                "outcome": "budget_exhausted",
                "limit": 20,
                "top_k": [],
                "work": budget_empty["work"],
                "elapsed_ms": 0.7,
            },
            "comparison": module.validate_query_result(budget_empty, oracle_absent, module.FIXED_K),
        }
        summary = module.summarize_results([item_complete, item_partial_hit, item_partial_no_match])
        self.assertEqual(summary["complete_empty_results"], 1)
        self.assertEqual(summary["complete_empty_no_match"], 1)
        self.assertEqual(summary["complete_empty_with_oracle_matches"], 0)
        self.assertEqual(summary["budget_exhausted_count"], 2)
        self.assertEqual(summary["budget_exhausted_empty"], 2)
        self.assertEqual(summary["partial_empty_results"], 2)
        self.assertEqual(summary["partial_empty_with_oracle_matches"], 1)
        self.assertEqual(summary["partial_empty_real_match_fraction"], 0.5)
        self.assertEqual(summary["partial_empty_real_match_query_ids"], ["partial_hit_exists"])
        self.assertEqual(summary["queries_with_missed_oracle_top_k"], 1)
        self.assertEqual(summary["missed_oracle_top_k_total"], 1)
        self.assertEqual(summary["budget_in_scope_missed_total"], 0)
        self.assertEqual(summary["queries_with_budget_in_scope_misses"], [])
        self.assertEqual(summary["all_validation_consistent"], True)
        self.assertIn("no_hit", summary["by_tag"])
        self.assertIn("sparse", summary["by_tag"])


if __name__ == "__main__":
    unittest.main()
