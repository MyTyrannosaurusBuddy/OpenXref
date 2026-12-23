#!/usr/bin/env python3
"""Unit/negative-control tests for tools/bench-symbol-substring-trigram.py (#112)."""

import hashlib
import importlib.util
import tempfile
import unittest
from pathlib import Path

path = Path(__file__).with_name("bench-symbol-substring-trigram.py")
spec = importlib.util.spec_from_file_location("bench_symbol_substring_trigram", path)
assert spec is not None and spec.loader is not None
module = importlib.util.module_from_spec(spec)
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


def ids(entries):
    return [entry["symbol_id"] for entry in entries]


class QuerySetContractTest(unittest.TestCase):
    def test_baseline_36_is_unchanged_and_holdout_has_required_independent_queries(self):
        baseline_path = Path(__file__).with_name("symbol-substring-recall-queries.json")
        holdout_path = Path(__file__).with_name(
            "symbol-substring-trigram-holdout-queries.json"
        )
        baseline = module.RECALL.load_query_file(baseline_path)
        self.assertEqual(len(baseline["queries"]), 36)
        self.assertEqual(baseline["sha256"], module.EXPECTED_BASELINE_QUERY_SHA256)
        holdout = module.load_holdout_file(holdout_path, baseline["queries"])
        self.assertEqual(len(holdout["queries"]), 16)
        self.assertTrue(holdout["selection_rule"]["frozen_before_prototype_results"])
        for tag in holdout["required_coverage_tags"]:
            self.assertGreater(holdout["tag_counts"].get(tag, 0), 0, tag)
        by_id = {item["id"]: item for item in holdout["queries"]}
        self.assertEqual(len("ab".encode("utf-8")), 2)
        self.assertEqual(by_id["holdout_short_ab"]["query"], "ab")
        self.assertEqual(len(by_id["holdout_short_e_acute"]["query"].encode("utf-8")), 2)
        self.assertEqual(len(by_id["holdout_boundary_zhong"]["query"].encode("utf-8")), 3)
        self.assertEqual(by_id["holdout_nfc"]["query"], "caf\u00e9")
        self.assertEqual(by_id["holdout_nfd"]["query"], "cafe\u0301")
        self.assertNotEqual(
            by_id["holdout_nfc"]["query"].encode("utf-8"),
            by_id["holdout_nfd"]["query"].encode("utf-8"),
        )
        baseline_ids = {item["id"] for item in baseline["queries"]}
        baseline_literals = {item["query"] for item in baseline["queries"]}
        for item in holdout["queries"]:
            self.assertNotIn(item["id"], baseline_ids)
            self.assertNotIn(item["query"], baseline_literals)

    def test_build_index_dedupes_repeated_and_overlapping_grams(self):
        # Names sorted by UTF-8 bytes: aaaa < aaaaa < ab < baaaa.
        symbols = [symbol(2, "aaaa"), symbol(1, "aaaaa"), symbol(3, "baaaa"), symbol(4, "ab")]
        index = module.build_trigram_index(symbols)
        stats = index["stats"]
        self.assertEqual(stats["symbols_total"], 4)
        self.assertEqual(stats["symbols_skipped_short_than_3_bytes"], 1)
        self.assertEqual(stats["raw_trigram_occurrences"], 2 + 3 + 3)
        self.assertEqual(stats["distinct_grams"], 2)  # aaa, baa
        self.assertEqual(stats["postings_entries"], 4)  # aaa:[0,1,2], baa:[2]
        self.assertEqual(stats["duplicate_occurrences_removed_within_symbol"], 4)
        self.assertEqual(index["postings"][b"aaa"], [0, 1, 3])
        self.assertEqual(index["postings"][b"baa"], [3])
        self.assertEqual([entry["symbol_id"] for entry in index["symbols"]], [2, 1, 4, 3])

        result = module.query_trigram_index(index, "aaa")
        self.assertEqual(result["outcome"], "complete")
        self.assertEqual(ids(result["entries"]), [2, 1, 3])
        self.assertEqual(result["work"]["query_trigram_occurrences"], 1)
        self.assertEqual(result["work"]["postings_entries_accessed"], 3)
        self.assertEqual(result["work"]["candidate_rows_accessed"], 3)
        self.assertEqual(result["work"]["exact_matches_seen"], 3)

        result = module.query_trigram_index(index, "aaaa")
        self.assertEqual(result["outcome"], "complete")
        # `aaaa`, `aaaaa` and `baaaa` all contain contiguous aaaa.
        self.assertEqual(ids(result["entries"]), [2, 1, 3])
        self.assertEqual(result["work"]["query_trigram_occurrences"], 2)
        self.assertEqual(result["work"]["distinct_query_trigrams"], 1)  # repeated aaa
        self.assertEqual(result["work"]["postings_entries_accessed"], 3)
        self.assertEqual(result["work"]["candidate_rows_accessed"], 3)
        self.assertEqual(result["work"]["exact_matches_seen"], 3)

    def test_same_name_distinct_ids_keep_order_and_are_not_merged(self):
        symbols = [
            symbol(30, "dupx", scheme="scip", kind="external", lang=""),
            symbol(10, "dupx", scheme="l1", kind="function", lang="c"),
            symbol(20, "dupx", scheme="l1", kind="variable", lang="c", container="Outer"),
        ]
        index = module.build_trigram_index(symbols)
        result = module.query_trigram_index(index, "dup")
        oracle = module.RECALL.oracle_for_query(index["symbols"], "dup", module.FIXED_K)
        validation = module.validate_prototype_result(result, oracle, "dup")
        self.assertTrue(validation["consistent"], validation["issues"])
        self.assertEqual(result["outcome"], "complete")
        self.assertEqual(ids(result["entries"]), [10, 20, 30])
        self.assertEqual(
            [entry["container"] for entry in result["entries"]], [None, "Outer", None]
        )
        self.assertEqual(result["entries"][0]["scheme"], "l1")
        self.assertEqual(result["entries"][2]["scheme"], "scip")

    def test_false_candidates_are_exact_rechecked(self):
        # `abc_bcd_cde` contains all individual grams abc/bcd/cde but not the
        # contiguous literal `abcde`; exact original-name recheck must reject it.
        symbols = [
            symbol(1, "abc_bcd_cde"),
            symbol(2, "abcde"),
            symbol(3, "abcde_a"),
            symbol(4, "abcde_b"),
        ]
        index = module.build_trigram_index(symbols)
        result = module.query_trigram_index(index, "abcde")
        oracle = module.RECALL.oracle_for_query(index["symbols"], "abcde", module.FIXED_K)
        self.assertEqual(oracle["total_matches"], 3)
        validation = module.validate_prototype_result(result, oracle, "abcde")
        self.assertTrue(validation["consistent"], validation["issues"])
        self.assertEqual(result["outcome"], "complete")
        self.assertEqual(ids(result["entries"]), [2, 3, 4])
        self.assertNotIn(1, ids(result["entries"]))
        self.assertGreaterEqual(result["work"]["candidate_rows_accessed"], 4)
        self.assertEqual(result["work"]["exact_matches_seen"], 3)
        self.assertEqual(result["work"]["entries_returned"], 3)

    def test_literal_unicode_nfc_nfd_and_plus_percent_underscore_star(self):
        symbols = [
            symbol(1, "caf\u00e9_x"),
            symbol(2, "cafe\u0301_x"),
            symbol(3, "op+a"),
            symbol(4, "a%b"),
            symbol(5, "a_b"),
            symbol(6, "a*b"),
            symbol(7, "axb"),
        ]
        index = module.build_trigram_index(symbols)
        for query, expected in [
            ("caf\u00e9", [1]),
            ("cafe\u0301", [2]),
            ("op+", [3]),
            ("a%b", [4]),
            ("a_b", [5]),
            ("a*b", [6]),
        ]:
            oracle = module.RECALL.oracle_for_query(index["symbols"], query, module.FIXED_K)
            actual = module.query_trigram_index(index, query)
            validation = module.validate_prototype_result(actual, oracle, query)
            self.assertTrue(validation["consistent"], "{}: {}".format(query, validation["issues"]))
            self.assertEqual(actual["outcome"], "complete", query)
            self.assertEqual(ids(actual["entries"]), expected, query)
        # NFC and NFD byte sequences stay distinct; `%`/`_`/`*` are literal.
        nfc = module.query_trigram_index(index, "caf\u00e9")
        nfd = module.query_trigram_index(index, "cafe\u0301")
        self.assertEqual(ids(nfc["entries"]), [1])
        self.assertEqual(ids(nfd["entries"]), [2])
        self.assertEqual(ids(module.query_trigram_index(index, "a%b")["entries"]), [4])

    def test_k_plus_1_boundary_and_no_merge(self):
        twenty = [symbol(100 + i, "match_%02d" % i) for i in range(20)]
        index20 = module.build_trigram_index(twenty)
        result20 = module.query_trigram_index(index20, "match")
        oracle20 = module.RECALL.oracle_for_query(index20["symbols"], "match", module.FIXED_K)
        validation20 = module.validate_prototype_result(result20, oracle20, "match")
        self.assertTrue(validation20["consistent"], validation20["issues"])
        self.assertEqual(result20["outcome"], "complete")
        self.assertEqual(len(result20["entries"]), 20)
        self.assertEqual(result20["work"]["exact_matches_seen"], 20)

        twenty_one = [symbol(200 + i, "match_%02d" % i) for i in range(21)]
        index21 = module.build_trigram_index(twenty_one)
        result21 = module.query_trigram_index(index21, "match")
        oracle21 = module.RECALL.oracle_for_query(index21["symbols"], "match", module.FIXED_K)
        validation21 = module.validate_prototype_result(result21, oracle21, "match")
        self.assertTrue(validation21["consistent"], validation21["issues"])
        self.assertEqual(result21["outcome"], "truncated")
        self.assertEqual(len(result21["entries"]), 20)
        self.assertEqual(result21["work"]["exact_matches_seen"], 21)
        self.assertEqual(ids(result21["entries"]), list(range(200, 220)))
        self.assertNotIn(220, ids(result21["entries"]))

    def test_unsupported_short_queries_are_distinct_from_no_match(self):
        symbols = [symbol(1, "ab_contains_ab"), symbol(2, "abc"), symbol(3, "other")]
        index = module.build_trigram_index(symbols)
        for query in ["a", "ab", "\u00e9"]:  # 1/2/2 UTF-8 bytes
            actual = module.query_trigram_index(index, query)
            oracle = module.RECALL.oracle_for_query(index["symbols"], query, module.FIXED_K)
            validation = module.validate_prototype_result(actual, oracle, query)
            self.assertTrue(validation["consistent"], validation["issues"])
            self.assertFalse(validation["supported"], query)
            self.assertTrue(validation["unsupported"], query)
            self.assertEqual(actual["outcome"], "unsupported", query)
            self.assertEqual(actual["entries"], [], query)
            self.assertIsNone(actual["partial_reason"], query)
            for field in (
                "postings_entries_accessed",
                "candidate_rows_accessed",
                "gram_membership_checks",
                "exact_matches_seen",
            ):
                self.assertEqual(actual["work"][field], 0, (query, field))
        # 3-byte UTF-8 query is supported (not unsupported), even with no matches.
        actual = module.query_trigram_index(index, "\u4e2d")
        oracle = module.RECALL.oracle_for_query(index["symbols"], "\u4e2d", module.FIXED_K)
        validation = module.validate_prototype_result(actual, oracle, "\u4e2d")
        self.assertTrue(validation["consistent"], validation["issues"])
        self.assertTrue(validation["supported"])
        self.assertEqual(actual["outcome"], "complete")
        self.assertEqual(actual["entries"], [])
        self.assertEqual(actual["work"]["missing_trigram_count"], 1)
        self.assertEqual(actual["work"]["postings_entries_accessed"], 0)
        self.assertEqual(actual["work"]["candidate_rows_accessed"], 0)

        # Supported absent-gram query is a complete empty result with zero candidates.
        absent = module.query_trigram_index(index, "qzxv")
        oracle_absent = module.RECALL.oracle_for_query(index["symbols"], "qzxv", module.FIXED_K)
        self.assertEqual(absent["outcome"], "complete")
        self.assertEqual(absent["entries"], [])
        self.assertTrue(
            module.validate_prototype_result(absent, oracle_absent, "qzxv")["consistent"]
        )

    def test_postings_and_candidate_budgets_return_explicit_partial_never_empty_no_match(self):
        # Postings budget partial: 10 exact matches behind one gram, budget=3.
        symbols = [symbol(1 + i, "aaa_%02d" % i) for i in range(10)]
        index = module.build_trigram_index(symbols)
        oracle = module.RECALL.oracle_for_query(index["symbols"], "aaa", module.FIXED_K)
        partial_postings = module.query_trigram_index(
            index, "aaa", max_postings=3, max_candidates=10
        )
        validation = module.validate_prototype_result(
            partial_postings, oracle, "aaa", max_postings=3, max_candidates=10
        )
        self.assertTrue(validation["consistent"], validation["issues"])
        self.assertEqual(partial_postings["outcome"], "partial")
        self.assertEqual(partial_postings["partial_reason"], "postings_budget_exhausted")
        self.assertEqual(partial_postings["work"]["postings_entries_accessed"], 3)
        self.assertEqual(partial_postings["work"]["candidate_rows_accessed"], 3)
        self.assertEqual(len(partial_postings["entries"]), 3)
        self.assertEqual(ids(partial_postings["entries"]), [1, 2, 3])
        self.assertEqual(partial_postings["work"]["exact_matches_seen"], 3)

        # Candidate budget partial with false candidates first and an actual match
        # pushed outside the budget: partial empty entries, yet oracle has a match.
        symbols = [
            symbol(1, "abc_bcd_cde"),
            symbol(2, "abc_bcd_cde_2"),
            symbol(3, "abcde"),
        ]
        index = module.build_trigram_index(symbols)
        oracle = module.RECALL.oracle_for_query(index["symbols"], "abcde", module.FIXED_K)
        self.assertEqual(oracle["total_matches"], 1)
        partial_candidates = module.query_trigram_index(
            index, "abcde", max_postings=10, max_candidates=2
        )
        validation = module.validate_prototype_result(
            partial_candidates, oracle, "abcde", max_postings=10, max_candidates=2
        )
        self.assertTrue(validation["consistent"], validation["issues"])
        self.assertEqual(partial_candidates["outcome"], "partial")
        self.assertEqual(
            partial_candidates["partial_reason"], "candidate_budget_exhausted"
        )
        self.assertEqual(partial_candidates["entries"], [])
        self.assertEqual(partial_candidates["work"]["postings_entries_accessed"], 3)
        self.assertEqual(partial_candidates["work"]["candidate_rows_accessed"], 2)
        self.assertEqual(partial_candidates["work"]["exact_matches_seen"], 0)
        # Partial empty entries with an oracle match must never be validated as
        # complete/no-match.
        false_complete = dict(partial_candidates)
        false_complete["outcome"] = "complete"
        false_complete["partial_reason"] = None
        self.assertFalse(
            module.validate_prototype_result(
                false_complete, oracle, "abcde", max_postings=10, max_candidates=2
            )["consistent"]
        )

    def test_validator_negative_controls_are_structured_and_can_fail(self):
        symbols = [symbol(1 + i, "dup_%02d" % i) for i in range(25)]
        # query `dup` (3 bytes) matches all 25.
        index = module.build_trigram_index(symbols)
        oracle = module.RECALL.oracle_for_query(index["symbols"], "dup", module.FIXED_K)
        good = module.query_trigram_index(index, "dup")
        self.assertEqual(good["outcome"], "truncated")
        self.assertTrue(
            module.validate_prototype_result(good, oracle, "dup")["consistent"]
        )

        def assert_invalid(actual, query, label, max_postings=None, max_candidates=None):
            kwargs = {}
            if max_postings is not None:
                kwargs["max_postings"] = max_postings
            if max_candidates is not None:
                kwargs["max_candidates"] = max_candidates
            validation = module.validate_prototype_result(actual, oracle, query, **kwargs)
            self.assertFalse(validation["consistent"], label)
            self.assertTrue(validation["issues"], label)
            self.assertTrue(all(isinstance(issue, str) for issue in validation["issues"]), label)

        # Truncated result claimed complete / wrong entries / wrong order / too few.
        claimed_complete = dict(good)
        claimed_complete["outcome"] = "complete"
        assert_invalid(claimed_complete, "dup", "truncated claimed complete")
        fewer = dict(good)
        fewer["entries"] = good["entries"][:19]
        fewer["work"] = dict(good["work"])
        fewer["work"]["entries_returned"] = 19
        assert_invalid(fewer, "dup", "truncated with fewer entries")
        swapped = dict(good)
        swapped["entries"] = list(reversed(good["entries"]))
        assert_invalid(swapped, "dup", "reordered entries")
        merged = dict(good)
        merged_entries = list(good["entries"])
        merged_entries[1] = dict(merged_entries[0])
        merged["entries"] = merged_entries
        assert_invalid(merged, "dup", "merged same-name identities")
        # Wrong budget count / non-prefix entries / missing reason.
        # Use a query that matches the 25 rows and force small postings partial.
        partial = module.query_trigram_index(index, "dup", max_postings=5)
        self.assertEqual(partial["outcome"], "partial")
        bad_partial_count = dict(partial)
        bad_partial_count["work"] = dict(partial["work"])
        bad_partial_count["work"]["postings_entries_accessed"] = 4
        assert_invalid(
            bad_partial_count, "dup", "partial wrong postings count", max_postings=5
        )
        bad_partial_entry = dict(partial)
        bad_partial_entry["entries"] = [symbols[5]]  # not oracle prefix (oracle starts id1)
        assert_invalid(
            bad_partial_entry, "dup", "partial non-prefix entries", max_postings=5
        )
        no_reason = dict(partial)
        no_reason["partial_reason"] = None
        assert_invalid(no_reason, "dup", "partial missing reason", max_postings=5)
        # Unsupported/supported mismatch.
        short = module.query_trigram_index(index, "du")
        self.assertEqual(short["outcome"], "unsupported")
        short_claimed_complete = dict(short)
        short_claimed_complete["outcome"] = "complete"
        assert_invalid(short_claimed_complete, "du", "short query claimed complete")
        long_claimed_unsupported = dict(good)
        long_claimed_unsupported["outcome"] = "unsupported"
        long_claimed_unsupported["entries"] = []
        assert_invalid(long_claimed_unsupported, "dup", "long query claimed unsupported")
        # Budget exceed and work count mismatch.
        over_budget = dict(good)
        over_budget["work"] = dict(good["work"])
        over_budget["work"]["postings_entries_accessed"] = module.MAX_POSTINGS_ENTRIES_ACCESSED + 1
        assert_invalid(over_budget, "dup", "postings over budget")
        wrong_entries_returned = dict(good)
        wrong_entries_returned["work"] = dict(good["work"])
        wrong_entries_returned["work"]["entries_returned"] = 19
        assert_invalid(wrong_entries_returned, "dup", "wrong entries_returned")

    def test_sidecar_serialization_is_deterministic_and_measured(self):
        symbols = [symbol(1, "alpha"), symbol(2, "alphabet"), symbol(3, "beta")]
        first = module.build_trigram_index(symbols)
        second = module.build_trigram_index(list(reversed(symbols)))
        self.assertEqual(first["postings"], second["postings"])
        with tempfile.TemporaryDirectory() as tmp:
            path_a = Path(tmp) / "a.bin"
            path_b = Path(tmp) / "b.bin"
            info_a = module.serialize_trigram_sidecar(first, path_a)
            info_b = module.serialize_trigram_sidecar(second, path_b)
            self.assertEqual(info_a, info_b)
            self.assertEqual(info_a["bytes"], path_a.stat().st_size)
            self.assertEqual(info_a["sha256"], hashlib.sha256(path_a.read_bytes()).hexdigest())
            self.assertTrue(path_a.read_bytes().startswith(module.SIDECAR_MAGIC))
            self.assertGreater(info_a["bytes"], len(module.SIDECAR_MAGIC))


if __name__ == "__main__":
    unittest.main()
