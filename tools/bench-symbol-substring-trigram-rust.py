#!/usr/bin/env python3
"""Offline Rust trigram probe harness and comparison measurement (#113).

This harness drives the Rust offline probe example
(`crates/xref-index/examples/symbol_substring_trigram_probe.rs`) and the
accepted #108 probe over the same explicit read-only XNU snapshot, validates
every result against an independent full-scan oracle, compares item-by-item
with the archived #112 Python prototype results, and archives structured
measurements. It writes no persistent sidecar and never changes production
schema/index format/default paths/service/API/Web.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import platform
import shutil
import subprocess
import sys
import time
from pathlib import Path

TOOL = "tools/bench-symbol-substring-trigram-rust.py"
RUST_ALGORITHM = "rust_offline_utf8_trigram_probe"
PYTHON_ALGORITHM = "python_offline_utf8_trigram_probe"
FIXED_K = 20
MAX_POSTINGS_ENTRIES_ACCESSED = 4096
MAX_TOTAL_POSTINGS_READS = 4096
MAX_CANDIDATE_ROWS_ACCESSED = 4096
RUST_OUTCOMES = ("complete", "truncated", "partial", "unsupported")
PARTIAL_REASONS = ("postings_budget_exhausted", "candidate_budget_exhausted")
EXPECTED_BASELINE_QUERY_SHA256 = (
    "97900604147c24f26aa1c9ffb346602695626350cd4a90988499bff0d7a3c0a0"
)
EXPECTED_BASELINE_QUERY_COUNT = 36
EXPECTED_COMBINED_QUERY_COUNT = 52
EXPECTED_COMBINED_ORDER_SHA256 = (
    "239d17ad6a75996ddb2f27f203bcd3019c750887bcfe06f64bc465089d24fe3e"
)
BOUNDARY = (
    "Offline Rust trigram probe and memory/build/query cost measurement over one "
    "fixed public XNU snapshot (commit f6217f891ac0bb64f3d375211650a4c1ff8ca1ea, L1 "
    "heuristic index). It does not write a persistent sidecar and does not change "
    "production schema, index format, default paths, service/API/Web, release paths, "
    "default budgets or existing #108 short-query behavior. Results are not an AOSP "
    "extrapolation, not a production performance/SLO claim and no spliced "
    "baseline+prototype routing is implemented or tested."
)
LIMITATIONS = [
    "Single fixed public XNU snapshot and fixed 36 baseline + 16 holdout queries; no AOSP/private corpus extrapolation.",
    "Rust offline probe is not wired into production; persistent sidecar suitability is left to the measured evidence and a separate decision.",
    "Process RSS includes binary/runtime/allocator/SQLite open history and is reported separately from the explicit structural logical-memory estimate.",
    "Queries shorter than 3 UTF-8 bytes are explicitly unsupported by the trigram prototype; existing #108 behavior is preserved and reported separately, not spliced into a routed result.",
    "Partial under the prototype total postings-read or candidate-row budgets is an explicit partial result, never a no-match/completeness claim.",
    "Latency and memory are single-process observations with recorded environment/repeats; no SLO/pass threshold uses timing.",
]


def load_module(name, filename):
    path = Path(__file__).with_name(filename)
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load {}".format(path))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


TRIGRAM = load_module("bench_symbol_substring_trigram", "bench-symbol-substring-trigram.py")
RECALL = TRIGRAM.RECALL


def validate_harness_output_dir(index_dir, out_dir):
    """Reject harness --out inside the index tree, reserved names or existing
    non-empty/file paths before creating/writing anything."""
    out = Path(out_dir).resolve()
    index = Path(index_dir).resolve()
    if out == index or index in out.parents:
        raise ValueError(
            "output directory {} must be outside the read-only index tree {}".format(
                out, index
            )
        )
    if out.name in ("CURRENT", "index.sqlite", "manifest.json"):
        raise ValueError(
            "output directory {} uses reserved index file name".format(out)
        )
    if out.exists():
        if not out.is_dir():
            raise ValueError(
                "output path {} exists and is not a directory".format(out)
            )
        if any(out.iterdir()):
            raise ValueError(
                "output directory exists and is not empty: {}; choose a fresh --out".format(
                    out
                )
            )
    return out


def write_json(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("x", encoding="utf-8") as handle:
        handle.write(json.dumps(value, ensure_ascii=False, indent=2) + "\n")


def normalize_entries(entries):
    if not isinstance(entries, list):
        return None
    normalized = []
    for entry in entries:
        if not isinstance(entry, dict):
            return None
        try:
            normalized.append(RECALL.public_identity(entry))
        except (KeyError, TypeError, ValueError):
            return None
    return normalized


def validate_rust_result(
    actual,
    oracle,
    query,
    expected_snapshot_id,
    k=FIXED_K,
    max_postings=MAX_POSTINGS_ENTRIES_ACCESSED,
    max_total_postings_reads=MAX_TOTAL_POSTINGS_READS,
    max_candidates=MAX_CANDIDATE_ROWS_ACCESSED,
):
    """Strict validator for one Rust offline probe query result.

    Verifies identity, ordering, three-state/unsupported semantics and all work
    counters. Complete results must equal all oracle matches; truncated
    results must equal the complete oracle Top-K with K+1 observed; partial
    results must retain an ordered oracle Top-K prefix and have actually hit a
    declared budget; unsupported results must be <3 UTF-8 bytes with zero work.
    """
    issues = []
    if not isinstance(actual, dict):
        return {
            "consistent": False,
            "issues": ["actual result is not an object"],
            "supported": False,
            "outcome": None,
        }
    if actual.get("snapshot_id") != expected_snapshot_id:
        issues.append(
            "snapshot_id {!r} != expected {!r}".format(
                actual.get("snapshot_id"), expected_snapshot_id
            )
        )
    if actual.get("query") != query:
        issues.append("query echo mismatch: {!r}".format(actual.get("query")))
    query_bytes = query.encode("utf-8")
    outcome = actual.get("outcome")
    partial_reason = actual.get("partial_reason")
    work = actual.get("work")
    if not isinstance(work, dict):
        issues.append("work is not an object")
        work = {}
    entries = normalize_entries(actual.get("entries"))
    if entries is None:
        issues.append("entries must be a list of complete identity objects")
        entries = []
    if outcome not in RUST_OUTCOMES:
        issues.append("invalid outcome {!r}".format(outcome))

    if work.get("algorithm") != RUST_ALGORITHM:
        issues.append("work.algorithm mismatch: {!r}".format(work.get("algorithm")))
    if work.get("trigram_bytes") != 3:
        issues.append("work.trigram_bytes must be 3")
    if work.get("k") != k:
        issues.append("work.k must be {}".format(k))
    if work.get("max_postings_entries_accessed") != max_postings:
        issues.append("work.max_postings_entries_accessed budget mismatch")
    if work.get("max_total_postings_reads") != max_total_postings_reads:
        issues.append("work.max_total_postings_reads budget mismatch")
    if work.get("max_candidate_rows_accessed") != max_candidates:
        issues.append("work.max_candidate_rows_accessed budget mismatch")
    if work.get("query_bytes_len") != len(query_bytes):
        issues.append("work.query_bytes_len mismatch")
    if work.get("entries_returned") != len(entries):
        issues.append("work.entries_returned != len(entries)")
    if len(entries) > k:
        issues.append("returned {} entries > K {}".format(len(entries), k))

    int_fields = (
        "query_trigram_occurrences",
        "distinct_query_trigrams",
        "postings_lists_fetched",
        "missing_trigram_count",
        "postings_entries_accessed",
        "total_postings_reads",
        "postings_membership_probes",
        "postings_membership_equality_reads",
        "gram_membership_checks",
        "candidate_rows_accessed",
        "exact_matches_seen",
        "entries_returned",
        "driver_postings_length",
    )
    for field in int_fields:
        value = work.get(field)
        if not isinstance(value, int) or isinstance(value, bool) or value < 0:
            issues.append("work.{} invalid non-negative integer".format(field))
    if not isinstance(work.get("driver_gram_hex"), (str, type(None))):
        issues.append("work.driver_gram_hex must be string or null")
    driver_hex = work.get("driver_gram_hex")
    if isinstance(driver_hex, str) and (
        len(driver_hex) != 6
        or any(char not in "0123456789abcdef" for char in driver_hex)
    ):
        issues.append("work.driver_gram_hex must be 6 lowercase hex chars")

    driver_accessed = work.get("postings_entries_accessed")
    total_reads = work.get("total_postings_reads")
    probes = work.get("postings_membership_probes")
    equality = work.get("postings_membership_equality_reads")
    candidates_accessed = work.get("candidate_rows_accessed")
    entries_returned = work.get("entries_returned")
    exact_matches = work.get("exact_matches_seen")
    driver_length = work.get("driver_postings_length")
    all_ints = all(
        isinstance(value, int) and not isinstance(value, bool)
        for value in (
            driver_accessed,
            total_reads,
            probes,
            equality,
            candidates_accessed,
            entries_returned,
            exact_matches,
            driver_length,
        )
    )
    if all_ints:
        if total_reads != driver_accessed + probes + equality:
            issues.append(
                "total_postings_reads != postings_entries_accessed + membership probes + equality reads"
            )
        if total_reads > max_total_postings_reads:
            issues.append(
                "total_postings_reads {} > hard budget {}".format(
                    total_reads, max_total_postings_reads
                )
            )
        if driver_accessed > max_postings:
            issues.append(
                "postings_entries_accessed {} > budget {}".format(
                    driver_accessed, max_postings
                )
            )
        if candidates_accessed > max_candidates:
            issues.append(
                "candidate_rows_accessed {} > budget {}".format(
                    candidates_accessed, max_candidates
                )
            )
        if entries_returned is not None and entries_returned > len(entries):
            issues.append("entries_returned exceeds entries list")

    if len(query_bytes) < 3:
        if outcome != "unsupported":
            issues.append("query <3 UTF-8 bytes must be unsupported, got {!r}".format(outcome))
        if partial_reason is not None:
            issues.append("unsupported query must not carry partial_reason")
        if entries:
            issues.append("unsupported query must not return entries")
        for field in (
            "query_trigram_occurrences",
            "distinct_query_trigrams",
            "postings_lists_fetched",
            "missing_trigram_count",
            "postings_entries_accessed",
            "total_postings_reads",
            "postings_membership_probes",
            "postings_membership_equality_reads",
            "gram_membership_checks",
            "candidate_rows_accessed",
            "exact_matches_seen",
            "entries_returned",
            "driver_postings_length",
        ):
            if work.get(field) != 0:
                issues.append("unsupported work.{} must be 0".format(field))
        if driver_hex is not None:
            issues.append("unsupported driver_gram_hex must be null")
        return {
            "consistent": not issues,
            "issues": issues,
            "supported": False,
            "outcome": outcome,
            "partial": False,
            "unsupported": True,
        }

    if outcome == "unsupported":
        issues.append("query >=3 UTF-8 bytes cannot be unsupported")
    oracle_top_k = oracle.get("top_k", [])
    expected_top = normalize_entries(oracle_top_k) or []
    prefix = expected_top[: len(entries)]
    entries_match_prefix = entries == prefix
    if not entries_match_prefix:
        issues.append(
            "entries/order do not equal oracle Top-K prefix (actual_ids={!r}, expected_ids={!r})".format(
                [entry["symbol_id"] for entry in entries],
                [entry["symbol_id"] for entry in prefix],
            )
        )
    if len(entries) > len(expected_top):
        issues.append("entries exceed oracle Top-K count")
    if oracle.get("total_matches", 0) < len(entries):
        issues.append("oracle total_matches < entries")

    if outcome == "complete":
        if partial_reason is not None:
            issues.append("complete must not carry partial_reason")
        if oracle.get("total_matches") != len(entries):
            issues.append(
                "complete must return all oracle matches (entries={}, oracle_total={})".format(
                    len(entries), oracle.get("total_matches")
                )
            )
        if exact_matches != len(entries):
            issues.append("complete exact_matches_seen must equal entries")
        if all_ints and driver_accessed != driver_length:
            issues.append("complete must consume all driver postings")
    elif outcome == "truncated":
        if partial_reason is not None:
            issues.append("truncated must not carry partial_reason")
        if len(entries) != k:
            issues.append("truncated must return K={} entries".format(k))
        if oracle.get("total_matches", 0) < k + 1:
            issues.append("truncated requires oracle total >= K+1")
        if exact_matches != k + 1:
            issues.append("truncated exact_matches_seen must be K+1")
    elif outcome == "partial":
        if partial_reason not in PARTIAL_REASONS:
            issues.append("partial has invalid partial_reason {!r}".format(partial_reason))
        if exact_matches != len(entries):
            issues.append("partial exact_matches_seen must equal entries")
        if all_ints:
            if partial_reason == "postings_budget_exhausted":
                driver_budget_hit = driver_accessed == max_postings
                total_budget_hit = total_reads == max_total_postings_reads
                if not (driver_budget_hit or total_budget_hit):
                    issues.append(
                        "postings partial requires driver or total postings read budget reached"
                    )
                if driver_budget_hit and not total_budget_hit and driver_accessed >= driver_length:
                    issues.append(
                        "driver-budget postings partial requires remaining driver postings"
                    )
            elif partial_reason == "candidate_budget_exhausted":
                if candidates_accessed != max_candidates:
                    issues.append(
                        "candidate partial requires candidate_rows_accessed == max_candidates"
                    )
    return {
        "consistent": not issues,
        "issues": issues,
        "supported": True,
        "outcome": outcome,
        "partial": outcome == "partial",
        "unsupported": False,
        "entries_match_oracle_prefix": entries_match_prefix,
    }


def source_entries(source):
    return source.get("entries") or []


def top_k_keys(oracle):
    return {RECALL.identity_key(entry) for entry in oracle["top_k"]}


def recovered_count(oracle, entries):
    oracle_keys = top_k_keys(oracle)
    entry_keys = {RECALL.identity_key(entry) for entry in entries}
    return len([key for key in oracle_keys if key in entry_keys])


def source_summary(items, source_name):
    outcomes = {}
    partial_reasons = {}
    recovered_total = 0
    supported_recovered = 0
    missed_total = 0
    supported_missed = 0
    covered_items = 0
    unsupported_entries_total = 0
    entries_total = 0
    partial_results = 0
    partial_empty = []
    partial_empty_with_matches = []
    unsupported_count = 0
    unsupported_with_matches = []
    validation_failures = []
    recovered_from_baseline_miss_total = 0
    for item in items:
        query = item["query"]
        oracle = item["oracle"]
        source = item[source_name]
        entries = source_entries(source)
        entries_total += len(entries)
        recovered = recovered_count(oracle, entries)
        recovered_total += recovered
        missed = len(oracle["top_k"]) - recovered
        missed_total += missed
        if len(query.encode("utf-8")) >= 3:
            covered_items += 1
            supported_recovered += recovered
            supported_missed += missed
        else:
            unsupported_entries_total += len(entries)
        outcome = source.get("outcome")
        outcomes[outcome] = outcomes.get(outcome, 0) + 1
        if source_name == "baseline_108":
            if outcome == "budget_exhausted":
                partial_results += 1
                if not entries:
                    partial_empty.append(item["id"])
                    if oracle["total_matches"] > 0:
                        partial_empty_with_matches.append(item["id"])
        else:
            if outcome == "partial":
                partial_results += 1
                reason = source.get("partial_reason")
                partial_reasons[reason] = partial_reasons.get(reason, 0) + 1
                if not entries:
                    partial_empty.append(item["id"])
                    if oracle["total_matches"] > 0:
                        partial_empty_with_matches.append(item["id"])
            if outcome == "unsupported":
                unsupported_count += 1
                if oracle["total_matches"] > 0:
                    unsupported_with_matches.append(item["id"])
            baseline_entries = source_entries(item["baseline_108"])
            baseline_keys = {RECALL.identity_key(entry) for entry in baseline_entries}
            baseline_missed_keys = [key for key in top_k_keys(oracle) if key not in baseline_keys]
            actual_keys = {RECALL.identity_key(entry) for entry in entries}
            recovered_from_baseline_miss_total += len(
                [key for key in baseline_missed_keys if key in actual_keys]
            )
        validation = source.get("validation") or {}
        if not validation.get("consistent"):
            validation_failures.append({"id": item["id"], "issues": validation.get("issues")})
    fraction = (
        len(partial_empty_with_matches) / float(len(partial_empty))
        if partial_empty
        else None
    )
    summary = {
        "query_count": len(items),
        "trigram_supported_query_count": covered_items,
        "trigram_short_unsupported_query_count": len(items) - covered_items,
        "outcome_counts": outcomes,
        "entries_returned_total": entries_total,
        "recovered_top_k_total": recovered_total,
        "supported_recovered_top_k_total": supported_recovered,
        "missed_top_k_total": missed_total,
        "supported_missed_top_k_total": supported_missed,
        "partial_results": partial_results,
        "partial_empty_results": len(partial_empty),
        "partial_empty_with_oracle_matches": len(partial_empty_with_matches),
        "partial_empty_query_ids": partial_empty,
        "partial_empty_with_oracle_matches_query_ids": partial_empty_with_matches,
        "partial_empty_real_match_fraction": fraction,
        "all_validation_consistent": not validation_failures,
        "validation_failures": validation_failures,
    }
    if source_name == "baseline_108":
        summary["budget_exhausted_results"] = partial_results
        summary["budget_exhausted_empty_results"] = len(partial_empty)
        summary["budget_exhausted_empty_with_oracle_matches"] = len(
            partial_empty_with_matches
        )
        summary["short_query_entries_returned_total"] = unsupported_entries_total
    else:
        summary["partial_reason_counts"] = partial_reasons
        summary["unsupported_count"] = unsupported_count
        summary["unsupported_with_oracle_matches_count"] = len(unsupported_with_matches)
        summary["unsupported_with_oracle_matches_query_ids"] = unsupported_with_matches
        summary["entries_returned_on_short_queries_total"] = unsupported_entries_total
        summary["recovered_from_baseline_miss_top_k_total"] = (
            recovered_from_baseline_miss_total
        )
    return summary


def numeric_summary(values):
    if not values:
        return {
            "samples": 0,
            "min": None,
            "p50": None,
            "p95": None,
            "p99": None,
            "max": None,
            "mean": None,
            "sum": 0,
        }
    ordered = sorted(values)
    rank = lambda p: max(
        0,
        min(len(ordered) - 1, int((p * len(ordered) + 0.999999999) // 1) - 1),
    )
    return {
        "samples": len(values),
        "min": ordered[0],
        "p50": ordered[rank(0.50)],
        "p95": ordered[rank(0.95)],
        "p99": ordered[rank(0.99)],
        "max": ordered[-1],
        "mean": round(sum(values) / float(len(values)), 4),
        "sum": round(sum(values), 4) if isinstance(values[0], float) else sum(values),
    }


def queries_list_short(items):
    short = []
    for item in items:
        if len(item["query"].encode("utf-8")) >= 3:
            continue
        baseline = item["baseline_108"]
        python = item["python_112"]
        rust = item["rust_113"]
        short.append(
            {
                "id": item["id"],
                "query": item["query"],
                "query_bytes_len": len(item["query"].encode("utf-8")),
                "oracle_total_matches": item["oracle"]["total_matches"],
                "baseline_108": {
                    "outcome": baseline["outcome"],
                    "entries_returned": len(baseline["entries"]),
                    "entries_symbol_ids": [
                        entry["symbol_id"] for entry in baseline["entries"]
                    ],
                    "work": baseline["work"],
                },
                "python_112": {
                    "outcome": python["outcome"],
                    "entries_returned": len(python["entries"]),
                },
                "rust_113": {
                    "outcome": rust["outcome"],
                    "entries_returned": len(rust["entries"]),
                },
                "note": "baseline observation only; no spliced baseline+prototype routing implemented or tested",
            }
        )
    return short


def summarize_items(items):
    baseline_summary = source_summary(items, "baseline_108")
    python_summary = source_summary(items, "python_112")
    rust_summary = source_summary(items, "rust_113")
    short_ids = [
        item["id"] for item in items if len(item["query"].encode("utf-8")) < 3
    ]
    complete_or_truncated_ids = [
        item["id"]
        for item in items
        if item["rust_113"]["outcome"] in ("complete", "truncated")
    ]
    partial_ids = [
        item["id"] for item in items if item["rust_113"]["outcome"] == "partial"
    ]
    partial_empty_ids = [
        item["id"]
        for item in items
        if item["rust_113"]["outcome"] == "partial" and not item["rust_113"]["entries"]
    ]
    success_items = [
        item
        for item in items
        if item["rust_113"]["outcome"] in ("complete", "truncated")
    ]
    rust_match_python = [
        item["comparison"]["rust_matches_python_payload_and_work"] for item in items
    ]
    parity_mismatches = [
        {"id": item["id"], "issues": item["comparison"]["rust_python_mismatches"]}
        for item in items
        if item["comparison"]["rust_python_mismatches"]
    ]
    return {
        "query_count": len(items),
        "trigram_supported_query_count": len(items) - len(short_ids),
        "short_unsupported_query_ids": short_ids,
        "oracle_top_k_identities_total": sum(len(item["oracle"]["top_k"]) for item in items),
        "supported_oracle_top_k_identities_total": sum(
            len(item["oracle"]["top_k"])
            for item in items
            if len(item["query"].encode("utf-8")) >= 3
        ),
        "unsupported_oracle_top_k_identities_total": sum(
            len(item["oracle"]["top_k"])
            for item in items
            if len(item["query"].encode("utf-8")) < 3
        ),
        "sources": {
            "baseline_108": baseline_summary,
            "python_112": python_summary,
            "rust_113": rust_summary,
        },
        "rust_vs_python_parity": {
            "compared_queries": len(items),
            "all_match": all(rust_match_python),
            "mismatches": parity_mismatches,
        },
        "rust_complete_or_truncated_oracle_match_queries": len(success_items),
        "rust_complete_or_truncated_all_oracle_match": all(
            item["rust_113"]["validation"]["consistent"] for item in success_items
        ),
        "rust_complete_or_truncated_recovered_top_k_total": sum(
            recovered_count(item["oracle"], item["rust_113"]["entries"])
            for item in success_items
        ),
        "rust_complete_or_truncated_oracle_top_k_total": sum(
            len(item["oracle"]["top_k"]) for item in success_items
        ),
        "budget_groups": {
            "short_trigram_unsupported_query_ids": short_ids,
            "supported_complete_or_truncated_query_ids": complete_or_truncated_ids,
            "supported_partial_budget_exhausted_query_ids": partial_ids,
            "supported_partial_budget_exhausted_empty_query_ids": partial_empty_ids,
            "baseline_budget_exhausted_empty_query_ids": baseline_summary[
                "partial_empty_query_ids"
            ],
        },
        "short_queries": queries_list_short(items),
        "spliced_baseline_prototype_route_implemented": False,
        "spliced_route_note": (
            "No baseline+prototype spliced routing is implemented or tested; short-query "
            "#108 entries are baseline observations only, and baseline #108 behavior remains unchanged."
        ),
        "all_baseline_validation_consistent": baseline_summary["all_validation_consistent"],
        "all_python_112_validation_consistent": python_summary[
            "all_validation_consistent"
        ],
        "all_rust_113_validation_consistent": rust_summary["all_validation_consistent"],
    }


def parse_args():
    parser = argparse.ArgumentParser(
        description="Offline Rust trigram probe measurement and comparison (#113)"
    )
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--index", type=Path, required=True)
    parser.add_argument("--snapshot", required=True)
    parser.add_argument("--rust-probe", type=Path, required=True)
    parser.add_argument("--baseline-probe", type=Path, required=True)
    parser.add_argument(
        "--baseline-queries",
        type=Path,
        default=Path(__file__).with_name("symbol-substring-recall-queries.json"),
    )
    parser.add_argument(
        "--holdout-queries",
        type=Path,
        default=Path(__file__).with_name("symbol-substring-trigram-holdout-queries.json"),
    )
    parser.add_argument("--python-results", type=Path, required=True)
    parser.add_argument("--recall-results", type=Path, default=None)
    parser.add_argument("--repeats", type=int, default=100)
    parser.add_argument("--out", type=Path, required=True)
    return parser.parse_args()


def main():
    args = parse_args()
    try:
        out = validate_harness_output_dir(args.index, args.out)
    except ValueError as error:
        raise SystemExit(str(error))
    out.mkdir(parents=True, exist_ok=True)
    if not (1 <= args.repeats <= 10000):
        raise SystemExit("--repeats must be in 1..=10000")
    rust_probe = args.rust_probe.resolve()
    baseline_probe = args.baseline_probe.resolve()
    for label, path in (("rust probe", rust_probe), ("baseline probe", baseline_probe)):
        if not path.is_file():
            raise SystemExit("{} binary not found: {}".format(label, path))

    started_at = time.time()
    result = {
        "schema_version": 1,
        "kind": "openxref-symbol-substring-trigram-rust-results",
        "status": "running",
        "failed_reasons": [],
        "boundary": BOUNDARY,
    }
    manifest = {
        "schema_version": 1,
        "kind": "openxref-symbol-substring-trigram-rust-manifest",
        "tool": TOOL,
        "boundary": BOUNDARY,
        "limitations": LIMITATIONS,
    }
    try:
        corpus_info = RECALL.validate_corpus(args.corpus)
        baseline_info = RECALL.load_query_file(args.baseline_queries)
        if len(baseline_info["queries"]) != EXPECTED_BASELINE_QUERY_COUNT:
            raise RuntimeError("baseline query count changed from #111 36")
        if baseline_info["sha256"] != EXPECTED_BASELINE_QUERY_SHA256:
            raise RuntimeError(
                "baseline query file sha256 changed from #111 ({})".format(
                    baseline_info["sha256"]
                )
            )
        holdout_info = TRIGRAM.load_holdout_file(
            args.holdout_queries, baseline_info["queries"]
        )
        combined_queries = []
        for item in baseline_info["queries"]:
            combined_queries.append(
                {
                    "id": item["id"],
                    "query": item["query"],
                    "tags": item["tags"],
                    "source": item.get("source"),
                    "subset": "baseline_111_36",
                }
            )
        for item in holdout_info["queries"]:
            combined_queries.append(
                {
                    "id": item["id"],
                    "query": item["query"],
                    "tags": item["tags"],
                    "source": item.get("source"),
                    "subset": "holdout_16",
                }
            )
        query_order = [item["id"] for item in combined_queries]
        combined_order_sha256 = hashlib.sha256(
            json.dumps(query_order, ensure_ascii=False).encode("utf-8")
        ).hexdigest()
        if len(combined_queries) != EXPECTED_COMBINED_QUERY_COUNT:
            raise RuntimeError("combined query count changed from 52")
        if combined_order_sha256 != EXPECTED_COMBINED_ORDER_SHA256:
            raise RuntimeError(
                "combined query order sha256 changed: {}".format(combined_order_sha256)
            )

        identity = TRIGRAM.read_snapshot_identity(args.index)
        if identity["generation"] != args.snapshot:
            raise RuntimeError(
                "requested snapshot {!r} != fixed index CURRENT generation {!r}".format(
                    args.snapshot, identity["generation"]
                )
            )
        snapshot_before = TRIGRAM.snapshot_fingerprint(identity)
        public_identity = {
            key: value
            for key, value in identity.items()
            if key not in ("db_path", "manifest_path", "current_path")
        }
        env = TRIGRAM.environ(out)
        manifest["environment"] = env
        manifest["corpus"] = corpus_info
        manifest["index"] = {
            "artifact": public_identity,
            "snapshot_read_only_mode": "read-only SQLite URI + read-only snapshot inspection; Rust probe writes only its JSON report under --out (no persistent sidecar)",
        }
        manifest["query_sets"] = {
            "baseline_111": {
                "path": baseline_info["path"],
                "sha256": baseline_info["sha256"],
                "query_count": len(baseline_info["queries"]),
                "selection_rule": baseline_info["selection_rule"],
                "tag_counts": baseline_info["tag_counts"],
            },
            "holdout": {
                "path": holdout_info["path"],
                "sha256": holdout_info["sha256"],
                "query_count": len(holdout_info["queries"]),
                "selection_rule": holdout_info["selection_rule"],
                "tag_counts": holdout_info["tag_counts"],
            },
            "combined_order": {
                "query_count": len(query_order),
                "order_sha256": combined_order_sha256,
                "ids": query_order,
            },
        }
        result["identity"] = {
            "corpus": corpus_info,
            "index": {
                "generation": identity["generation"],
                "format": identity["format"],
                "extractor_version": identity["extractor_version"],
                "builder": identity["builder"],
                "manifest_sha256": identity["manifest_sha256"],
                "sqlite_sha256": identity["sqlite_sha256"],
                "sqlite_bytes": identity["sqlite_bytes"],
                "actual_symbols": identity["actual_symbols"],
            },
            "query_sets": manifest["query_sets"],
        }

        combined_probe_queries_path = out / "probe-queries.json"
        write_json(
            combined_probe_queries_path,
            {
                "schema_version": 1,
                "kind": "openxref-symbol-substring-trigram-rust-combined-probe-queries",
                "queries": [
                    {"id": item["id"], "query": item["query"]}
                    for item in combined_queries
                ],
            },
        )

        baseline_out_path = out / "probe-108.json"
        baseline_cmd = [
            str(baseline_probe),
            "--index",
            str(identity["index_dir"]),
            "--snapshot",
            identity["generation"],
            "--queries",
            str(combined_probe_queries_path),
            "--limit",
            str(FIXED_K),
            "--out",
            str(baseline_out_path),
        ]
        baseline_started = time.perf_counter()
        baseline_proc = subprocess.run(
            baseline_cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=600,
            check=False,
        )
        baseline_wall = time.perf_counter() - baseline_started
        if baseline_proc.returncode != 0 or not baseline_out_path.is_file():
            raise RuntimeError(
                "baseline #108 probe failed ({}): {}\n{}".format(
                    baseline_proc.returncode,
                    " ".join(baseline_cmd),
                    baseline_proc.stderr[-2000:],
                )
            )
        baseline_data = json.loads(baseline_out_path.read_text(encoding="utf-8"))
        if (
            baseline_data.get("snapshot_id") != identity["generation"]
            or baseline_data.get("limit") != FIXED_K
        ):
            raise RuntimeError("baseline #108 probe snapshot/limit mismatch")
        baseline_items = baseline_data.get("queries")
        if not isinstance(baseline_items, list) or len(baseline_items) != len(
            combined_queries
        ):
            raise RuntimeError("baseline #108 probe query count mismatch")
        manifest["baseline_108_probe"] = {
            "command": baseline_cmd,
            "exit": baseline_proc.returncode,
            "wall_s": round(baseline_wall, 4),
            "output_relative_path": "probe-108.json",
            "output_sha256": RECALL.file_sha256(baseline_out_path),
            "tool": baseline_data.get("tool") or {},
            "snapshot_id": baseline_data["snapshot_id"],
            "limit": baseline_data["limit"],
            "query_count": baseline_data["query_count"],
        }

        rust_out_path = out / "rust-probe.json"
        rust_cmd = [
            str(rust_probe),
            "--index",
            str(identity["index_dir"]),
            "--snapshot",
            identity["generation"],
            "--queries",
            str(combined_probe_queries_path),
            "--repeats",
            str(args.repeats),
            "--out",
            str(rust_out_path),
        ]
        rust_started = time.perf_counter()
        rust_proc = subprocess.run(
            rust_cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=900,
            check=False,
        )
        rust_wall = time.perf_counter() - rust_started
        if rust_proc.returncode != 0 or not rust_out_path.is_file():
            raise RuntimeError(
                "Rust trigram probe failed ({}): {}\n{}".format(
                    rust_proc.returncode, " ".join(rust_cmd), rust_proc.stderr[-3000:]
                )
            )
        rust_data = json.loads(rust_out_path.read_text(encoding="utf-8"))
        if rust_data.get("kind") != "openxref-symbol-substring-trigram-rust-probe":
            raise RuntimeError("Rust probe output kind mismatch")
        if rust_data.get("snapshot_id") != identity["generation"]:
            raise RuntimeError("Rust probe output snapshot mismatch")
        rust_binding = rust_data.get("binding") or {}
        if (
            rust_binding.get("snapshot_id") != identity["generation"]
            or rust_binding.get("read_only") is not True
            or rust_binding.get("symbol_count") != identity["actual_symbols"]
            or not rust_binding.get("symbol_table_fingerprint")
        ):
            raise RuntimeError("Rust probe binding identity mismatch")
        if os.path.realpath(rust_binding.get("database_path", "")) != os.path.realpath(
            identity["db_path"]
        ):
            raise RuntimeError(
                "Rust probe bound database path {!r} != {!r}".format(
                    rust_binding.get("database_path"), identity["db_path"]
                )
            )
        rust_budgets = rust_data.get("budgets") or {}
        if rust_budgets != {
            "k": FIXED_K,
            "max_postings_entries_accessed": MAX_POSTINGS_ENTRIES_ACCESSED,
            "max_total_postings_reads": MAX_TOTAL_POSTINGS_READS,
            "max_candidate_rows_accessed": MAX_CANDIDATE_ROWS_ACCESSED,
        }:
            raise RuntimeError("Rust probe budgets mismatch: {!r}".format(rust_budgets))
        if rust_data.get("repeats") != args.repeats:
            raise RuntimeError("Rust probe repeats mismatch")
        rust_items = rust_data.get("queries")
        if not isinstance(rust_items, list) or len(rust_items) != len(combined_queries):
            raise RuntimeError("Rust probe query count mismatch")
        if rust_data.get("query_count") != len(combined_queries):
            raise RuntimeError("Rust probe query_count mismatch")
        for position, (rust_item, combined_item) in enumerate(
            zip(rust_items, combined_queries)
        ):
            if (
                not isinstance(rust_item, dict)
                or rust_item.get("id") != combined_item["id"]
                or rust_item.get("query") != combined_item["query"]
            ):
                raise RuntimeError(
                    "Rust probe query order/id/query mismatch at position {}".format(
                        position
                    )
                )
        manifest["rust_113_probe"] = {
            "command": rust_cmd,
            "exit": rust_proc.returncode,
            "wall_s": round(rust_wall, 4),
            "output_relative_path": "rust-probe.json",
            "output_sha256": RECALL.file_sha256(rust_out_path),
            "binary_sha256": RECALL.file_sha256(rust_probe),
            "binary_path": str(rust_probe),
            "tool": rust_data.get("tool") or {},
            "snapshot_id": rust_data["snapshot_id"],
            "binding": rust_binding,
            "budgets": rust_budgets,
            "repeats": rust_data["repeats"],
            "environment": rust_data.get("environment") or {},
            "query_count": rust_data.get("query_count"),
            "total_probe_wall_ns": rust_data.get("total_probe_wall_ns"),
        }
        manifest["persistent_sidecar_written"] = False

        python_results_path = args.python_results.resolve()
        python_archive = json.loads(python_results_path.read_text(encoding="utf-8"))
        if python_archive.get("kind") != "openxref-symbol-substring-trigram-results":
            raise RuntimeError("archived #112 results kind mismatch")
        archived_queries = python_archive.get("queries") or []
        archived_by_id = {item["id"]: item for item in archived_queries}
        if len(archived_queries) != len(combined_queries):
            raise RuntimeError("archived #112 results query count mismatch")
        archived_identity_index = (python_archive.get("identity") or {}).get("index") or {}
        for field in (
            "generation",
            "format",
            "extractor_version",
            "builder",
            "manifest_sha256",
            "sqlite_sha256",
            "sqlite_bytes",
            "actual_symbols",
        ):
            if archived_identity_index.get(field) != result["identity"]["index"].get(field):
                raise RuntimeError(
                    "archived #112 identity field {} mismatch".format(field)
                )
        archived_qsets = python_archive.get("identity", {}).get("query_sets", {})
        if (
            archived_qsets.get("baseline_111", {}).get("sha256")
            != baseline_info["sha256"]
            or archived_qsets.get("holdout", {}).get("sha256")
            != holdout_info["sha256"]
            or archived_qsets.get("combined_order", {}).get("order_sha256")
            != combined_order_sha256
        ):
            raise RuntimeError("archived #112 query set identity mismatch")
        manifest["python_112_archive"] = {
            "path": str(python_results_path),
            "sha256": RECALL.file_sha256(python_results_path),
            "query_count": len(archived_queries),
        }

        recall_archive_comparison = None
        if args.recall_results is not None:
            recall_path = args.recall_results.resolve()
            recall_archive = json.loads(recall_path.read_text(encoding="utf-8"))
            recall_by_id = {
                item["id"]: item for item in recall_archive.get("queries", [])
            }
            mismatches = []
            compared = 0
            for item in combined_queries:
                if item["subset"] != "baseline_111_36":
                    continue
                archived_item = recall_by_id.get(item["id"])
                if archived_item is None:
                    mismatches.append(
                        {"id": item["id"], "reason": "missing in archived #111"}
                    )
                    continue
                # Fresh baseline comparison occurs below once validated; store
                # the archive map for that check.
                compared += 1
            recall_archive_comparison = {
                "path": str(recall_path),
                "sha256": RECALL.file_sha256(recall_path),
                "compared_baseline_queries": compared,
                "all_match": None,
                "mismatches": mismatches,
                "archive_by_id": recall_by_id,
            }

        snapshot_symbols_started = time.perf_counter()
        symbols = RECALL.read_symbols(identity["db_path"])
        snapshot_symbols_wall = time.perf_counter() - snapshot_symbols_started
        manifest["oracle_symbol_read_wall_s"] = round(snapshot_symbols_wall, 4)

        rust_probe_report = {
            "schema_version": rust_data.get("schema_version"),
            "tool": rust_data.get("tool") or {},
            "snapshot_id": rust_data.get("snapshot_id"),
            "binding": rust_binding,
            "budgets": rust_budgets,
            "repeats": rust_data.get("repeats"),
            "environment": rust_data.get("environment") or {},
            "memory_process": rust_data.get("memory_process") or {},
            "build": rust_data.get("build") or {},
            "query_count": rust_data.get("query_count"),
            "total_probe_wall_ns": rust_data.get("total_probe_wall_ns"),
        }
        result["probe"] = rust_probe_report
        manifest["rust_113_probe"]["memory_process"] = rust_probe_report[
            "memory_process"
        ]
        manifest["rust_113_probe"]["build"] = rust_probe_report["build"]
        manifest["rust_113_probe"]["environment"] = rust_probe_report["environment"]

        per_query = []
        baseline_failures = []
        python_failures = []
        rust_failures = []
        baseline_archive_mismatches = []
        recall_archive_mismatches = []
        rust_items_by_id = {item.get("id"): item for item in rust_items}
        baseline_archived_compared = 0
        for position, item in enumerate(combined_queries):
            probe_item = baseline_items[position]
            if (
                probe_item.get("id") != item["id"]
                or probe_item.get("query") != item["query"]
            ):
                raise RuntimeError(
                    "baseline probe query order/id/query mismatch at {}".format(
                        item["id"]
                    )
                )
            if probe_item.get("snapshot_id") != identity["generation"]:
                raise RuntimeError(
                    "baseline probe snapshot mismatch at {}".format(item["id"])
                )
            oracle = RECALL.oracle_for_query(symbols, item["query"], FIXED_K)
            baseline_actual = {
                "outcome": probe_item.get("outcome"),
                "limit": probe_item.get("limit"),
                "entries": probe_item.get("entries"),
                "work": probe_item.get("work"),
                "substring": probe_item.get("substring"),
            }
            if baseline_actual["substring"] != item["query"]:
                raise RuntimeError(
                    "baseline probe echoed substring mismatch for {}".format(item["id"])
                )
            baseline_validation = RECALL.validate_query_result(
                baseline_actual, oracle, FIXED_K
            )
            if not baseline_validation["consistent"]:
                baseline_failures.append(
                    {"id": item["id"], "issues": baseline_validation["issues"]}
                )
            baseline_entry = {
                "outcome": baseline_actual["outcome"],
                "entries": baseline_actual["entries"],
                "work": baseline_actual["work"],
                "elapsed_ms": round(
                    float(probe_item.get("elapsed_ns", 0)) / 1_000_000.0, 4
                ),
                "validation": baseline_validation,
                "recovered_oracle_top_k_count": recovered_count(
                    oracle, baseline_actual["entries"]
                ),
                "missed_oracle_top_k_count": len(oracle["top_k"])
                - recovered_count(oracle, baseline_actual["entries"]),
            }

            archived_item = archived_by_id.get(item["id"])
            if archived_item is None:
                raise RuntimeError(
                    "archived #112 missing query {}".format(item["id"])
                )
            if archived_item.get("query") != item["query"]:
                raise RuntimeError(
                    "archived #112 query text mismatch for {}".format(item["id"])
                )
            archived_baseline = archived_item.get("baseline_108") or {}
            archived_proto = archived_item.get("prototype") or {}
            baseline_archived_compared += 1
            if (
                archived_baseline.get("outcome") != baseline_entry["outcome"]
                or archived_baseline.get("entries") != baseline_entry["entries"]
                or archived_baseline.get("work") != baseline_entry["work"]
            ):
                baseline_archive_mismatches.append(
                    {"id": item["id"], "reason": "fresh #108 baseline differs from archived #112 baseline"}
                )
            if recall_archive_comparison is not None:
                recall_item = recall_archive_comparison["archive_by_id"].get(item["id"])
                if item["subset"] == "baseline_111_36":
                    if recall_item is None:
                        recall_archive_mismatches.append(
                            {"id": item["id"], "reason": "missing in archived #111"}
                        )
                    else:
                        archived_actual = recall_item.get("actual") or {}
                        if (
                            archived_actual.get("outcome") != baseline_entry["outcome"]
                            or archived_actual.get("top_k") != baseline_entry["entries"]
                            or archived_actual.get("work") != baseline_entry["work"]
                        ):
                            recall_archive_mismatches.append(
                                {
                                    "id": item["id"],
                                    "reason": "fresh #108 baseline differs from archived #111",
                                }
                            )

            archived_proto_actual = {
                "outcome": archived_proto.get("outcome"),
                "partial_reason": archived_proto.get("partial_reason"),
                "entries": archived_proto.get("entries"),
                "work": archived_proto.get("work"),
            }
            python_validation = TRIGRAM.validate_prototype_result(
                archived_proto_actual, oracle, item["query"]
            )
            if not python_validation["consistent"]:
                python_failures.append(
                    {"id": item["id"], "issues": python_validation["issues"]}
                )
            python_entry = {
                "outcome": archived_proto.get("outcome"),
                "partial_reason": archived_proto.get("partial_reason"),
                "entries": archived_proto.get("entries") or [],
                "work": archived_proto.get("work") or {},
                "elapsed_ms": archived_proto.get("elapsed_ms"),
                "validation": python_validation,
                "recovered_oracle_top_k_count": recovered_count(
                    oracle, archived_proto.get("entries") or []
                ),
                "missed_oracle_top_k_count": len(oracle["top_k"])
                - recovered_count(oracle, archived_proto.get("entries") or []),
            }

            rust_probe_item = rust_items_by_id.get(item["id"])
            if rust_probe_item is None:
                raise RuntimeError("Rust probe missing query {}".format(item["id"]))
            if rust_probe_item.get("query") != item["query"]:
                raise RuntimeError(
                    "Rust probe query text mismatch for {}".format(item["id"])
                )
            rust_validation = validate_rust_result(
                rust_probe_item,
                oracle,
                item["query"],
                identity["generation"],
            )
            if not rust_validation["consistent"]:
                rust_failures.append(
                    {"id": item["id"], "issues": rust_validation["issues"]}
                )
            repeat_summary = rust_probe_item.get("repeat_elapsed_ns") or {}
            rust_entry = {
                "outcome": rust_probe_item.get("outcome"),
                "partial_reason": rust_probe_item.get("partial_reason"),
                "entries": rust_probe_item.get("entries") or [],
                "work": rust_probe_item.get("work") or {},
                "first_elapsed_ns": rust_probe_item.get("first_elapsed_ns"),
                "repeat_count": rust_probe_item.get("repeat_count"),
                "repeat_elapsed_ns": repeat_summary,
                "validation": rust_validation,
                "recovered_oracle_top_k_count": recovered_count(
                    oracle, rust_probe_item.get("entries") or []
                ),
                "missed_oracle_top_k_count": len(oracle["top_k"])
                - recovered_count(oracle, rust_probe_item.get("entries") or []),
            }

            rust_python_mismatches = []
            if rust_entry["outcome"] != python_entry["outcome"]:
                rust_python_mismatches.append("outcome mismatch")
            if rust_entry["partial_reason"] != python_entry["partial_reason"]:
                rust_python_mismatches.append("partial_reason mismatch")
            rust_entries_norm = normalize_entries(rust_entry["entries"])
            python_entries_norm = normalize_entries(python_entry["entries"])
            if rust_entries_norm != python_entries_norm:
                rust_python_mismatches.append("entries/identity mismatch")
            rust_work = dict(rust_entry["work"])
            python_work = dict(python_entry["work"])
            rust_work.pop("algorithm", None)
            python_work.pop("algorithm", None)
            if rust_work != python_work:
                keys = sorted(set(rust_work) | set(python_work))
                diff_keys = [
                    key
                    for key in keys
                    if rust_work.get(key) != python_work.get(key)
                ]
                rust_python_mismatches.append(
                    "work counters mismatch keys={}".format(diff_keys)
                )

            baseline_keys = {
                RECALL.identity_key(entry) for entry in baseline_entry["entries"]
            }
            baseline_missed_keys = [
                key for key in top_k_keys(oracle) if key not in baseline_keys
            ]
            python_keys = {
                RECALL.identity_key(entry) for entry in python_entry["entries"]
            }
            rust_keys = {
                RECALL.identity_key(entry) for entry in rust_entry["entries"]
            }
            comparison = {
                "oracle_top_k_count": len(oracle["top_k"]),
                "baseline_recovered_top_k_count": recovered_count(
                    oracle, baseline_entry["entries"]
                ),
                "python_112_recovered_top_k_count": recovered_count(
                    oracle, python_entry["entries"]
                ),
                "rust_113_recovered_top_k_count": recovered_count(
                    oracle, rust_entry["entries"]
                ),
                "recovered_from_baseline_miss_by_python_112_count": len(
                    [key for key in baseline_missed_keys if key in python_keys]
                ),
                "recovered_from_baseline_miss_by_rust_113_count": len(
                    [key for key in baseline_missed_keys if key in rust_keys]
                ),
                "rust_matches_python_payload_and_work": not rust_python_mismatches,
                "rust_python_mismatches": rust_python_mismatches,
            }
            page = {
                "id": item["id"],
                "query": item["query"],
                "tags": item["tags"],
                "source": item.get("source"),
                "subset": item["subset"],
                "oracle": oracle,
                "baseline_108": baseline_entry,
                "python_112": python_entry,
                "rust_113": rust_entry,
                "comparison": comparison,
            }
            per_query.append(page)

        if recall_archive_comparison is not None:
            recall_archive_comparison["all_match"] = (
                len(recall_archive_mismatches) == 0
                and recall_archive_comparison["compared_baseline_queries"]
                == EXPECTED_BASELINE_QUERY_COUNT
            )
            recall_archive_comparison["mismatches"] = recall_archive_mismatches
            recall_archive_comparison.pop("archive_by_id")
            manifest["archived_111_cross_check"] = recall_archive_comparison

        baseline_archive_comparison = {
            "compared_baseline_queries": baseline_archived_compared,
            "all_match": len(baseline_archive_mismatches) == 0
            and baseline_archived_compared == len(combined_queries),
            "mismatches": baseline_archive_mismatches,
        }
        manifest["archived_112_baseline_cross_check"] = baseline_archive_comparison

        snapshot_after = TRIGRAM.snapshot_fingerprint(identity)
        snapshot_unchanged = snapshot_before == snapshot_after
        manifest["index"]["snapshot_read_only_verified"] = snapshot_unchanged
        result["identity"]["index"]["snapshot_read_only_verified"] = snapshot_unchanged
        if not snapshot_unchanged:
            raise RuntimeError("XNU index snapshot changed during read-only measurement")

        base_items = [item for item in per_query if item["subset"] == "baseline_111_36"]
        holdout_items = [item for item in per_query if item["subset"] == "holdout_16"]
        summary = summarize_items(per_query)
        summary["by_subset"] = {
            "baseline_111_36": summarize_items(base_items),
            "holdout_16": summarize_items(holdout_items),
        }
        rust_work_fields = (
            "postings_entries_accessed",
            "total_postings_reads",
            "postings_membership_probes",
            "postings_membership_equality_reads",
            "gram_membership_checks",
            "candidate_rows_accessed",
            "exact_matches_seen",
            "entries_returned",
            "distinct_query_trigrams",
        )
        rust_work_summary = {}
        for field in rust_work_fields:
            rust_work_summary[field] = numeric_summary(
                [item["rust_113"]["work"].get(field, 0) for item in per_query]
            )
        first_ms = [
            item["rust_113"]["first_elapsed_ns"] / 1_000_000.0 for item in per_query
        ]
        repeat_mean_ms = [
            (item["rust_113"]["repeat_elapsed_ns"].get("mean_ns") or 0) / 1_000_000.0
            for item in per_query
        ]
        all_repeat_samples_ns = []
        for item in per_query:
            # Re-read samples from the probe output for the aggregate
            # distribution; archived results keep per-query summaries.
            probe_item = next(
                (entry for entry in rust_items if entry.get("id") == item["id"]), None
            )
            if probe_item is not None:
                all_repeat_samples_ns.extend(probe_item.get("repeat_samples_ns") or [])
        summary["rust_113_work"] = rust_work_summary
        summary["rust_113_latency"] = {
            "repeats_per_query": args.repeats,
            "first_ms_by_query": numeric_summary(first_ms),
            "repeat_mean_ms_by_query": numeric_summary(repeat_mean_ms),
            "all_repeat_samples_ms": numeric_summary(
                [value / 1_000_000.0 for value in all_repeat_samples_ns]
            ),
            "total_repeat_samples": len(all_repeat_samples_ns),
        }
        summary["validation"] = {
            "baseline_108_failures": baseline_failures,
            "python_112_failures": python_failures,
            "rust_113_failures": rust_failures,
            "all_consistent": not (
                baseline_failures or python_failures or rust_failures
            ),
        }
        summary["parity"] = {
            "rust_vs_python_all_match": all(
                item["comparison"]["rust_matches_python_payload_and_work"]
                for item in per_query
            ),
            "fresh_baseline_vs_archived_112": baseline_archive_comparison,
            "fresh_baseline_vs_archived_111": recall_archive_comparison,
        }
        if python_archive.get("prototype", {}).get("index_stats") is not None:
            summary["rust_index_stats_match_python_112"] = (
                rust_probe_report["build"].get("stats")
                == python_archive["prototype"]["index_stats"]
            )
        result["prototype"] = {
            "name": "rust_offline_utf8_trigram_probe",
            "trigram_bytes": 3,
            "budgets": rust_budgets,
            "index_stats": rust_probe_report["build"].get("stats"),
            "logical_memory": rust_probe_report["build"].get("logical_memory"),
            "build_measurements": {
                key: value
                for key, value in (rust_probe_report["build"] or {}).items()
                if key not in ("stats", "logical_memory")
            },
            "memory_process": rust_probe_report["memory_process"],
            "persistent_sidecar_written": False,
        }
        manifest["metric_definitions"] = {
            "unsupported": "Query UTF-8 byte length <3; explicit unsupported, never no-match; baseline #108 behavior is reported separately and unchanged.",
            "partial": "Rust offline prototype total postings-read/driver/candidate budget reached before K+1 match or driver exhaustion; entries are an ordered exact-match prefix; never complete/no-match.",
            "postings_entries_accessed": "Driver postings entries sequentially read.",
            "total_postings_reads": "Hard-capped total postings element reads = driver sequential reads + binary-search midpoint probes + final equality confirmation reads.",
            "postings_membership_probes": "Binary-search midpoint element reads.",
            "postings_membership_equality_reads": "Final equality confirmation element reads.",
            "candidate_rows_accessed": "Candidates surviving all gram membership checks that underwent original-name exact verification.",
            "exact_matches_seen": "Exact literal original-name matches observed (includes K+1 lookahead for truncated).",
            "logical_memory": "Structural estimate from string/ordinal payload lengths, struct sizes and HashMap bucket estimate; excludes allocator metadata/slack and SQLite buffers; kept separate from process RSS.",
            "process_rss": "Linux /proc/self/status VmRSS/VmHWM of the Rust probe process; includes binary/runtime/allocator/open history; observations only.",
            "latency": "Per-query first execution and repeated timed samples (repeat count recorded); observations only, no SLO/pass threshold.",
            "splicing": "No baseline+prototype spliced routing is implemented or tested; #108 short-query entries are reported as baseline observations only.",
        }
        result["summary"] = summary
        result["queries"] = per_query
        result["baseline_108_probe"] = manifest["baseline_108_probe"]
        result["rust_113_probe"] = manifest["rust_113_probe"]
        result["archived_112_baseline_cross_check"] = baseline_archive_comparison
        result["archived_111_cross_check"] = recall_archive_comparison
        result["status"] = "success"
        result["elapsed_total_s"] = round(time.time() - started_at, 4)
        manifest["status"] = "success"
        manifest["created_unix"] = int(started_at)
        manifest["elapsed_wall_s"] = result["elapsed_total_s"]
        if (
            baseline_failures
            or python_failures
            or rust_failures
            or not baseline_archive_comparison["all_match"]
            or (recall_archive_comparison is not None and not recall_archive_comparison["all_match"])
            or not summary["parity"]["rust_vs_python_all_match"]
        ):
            result["status"] = "failed"
            reasons = []
            if baseline_failures or python_failures or rust_failures:
                reasons.append(
                    "validation failures: baseline={} python={} rust={}".format(
                        [item["id"] for item in baseline_failures],
                        [item["id"] for item in python_failures],
                        [item["id"] for item in rust_failures],
                    )
                )
            if not baseline_archive_comparison["all_match"]:
                reasons.append("fresh #108 baseline differs from archived #112 baseline")
            if recall_archive_comparison is not None and not recall_archive_comparison["all_match"]:
                reasons.append("fresh #108 baseline differs from archived #111 baseline")
            if not summary["parity"]["rust_vs_python_all_match"]:
                reasons.append("Rust and Python #112 item results/work differ")
            result["failed_reasons"].extend(reasons)
        manifest["failed_reasons"] = result["failed_reasons"]
        output_files = sorted(
            set(
                [str(path.relative_to(out)) for path in out.rglob("*") if path.is_file()]
                + ["manifest.json", "results.json"]
            )
        )
        manifest["output_files"] = output_files
        sidecar_outputs = [
            path for path in output_files if path.endswith("trigram-index.bin")
        ]
        if sidecar_outputs:
            raise RuntimeError(
                "persistent sidecar must not be written: {}".format(sidecar_outputs)
            )
        manifest["persistent_sidecar_written"] = False
        write_json(out / "manifest.json", manifest)
        write_json(out / "results.json", result)
        print("manifest: {}".format(out / "manifest.json"))
        print("results: {}".format(out / "results.json"))
        if result["status"] != "success":
            raise SystemExit(1)
    except Exception as error:
        result["status"] = "failed"
        result["failed_reasons"].append(str(error))
        result["elapsed_total_s"] = round(time.time() - started_at, 4)
        manifest["status"] = "failed"
        manifest["failed_reasons"] = result["failed_reasons"]
        try:
            write_json(out / "manifest.json", manifest)
            write_json(out / "results.json", result)
        except OSError:
            pass
        raise SystemExit("Rust trigram probe harness failed: {}".format(error))


if __name__ == "__main__":
    main()
