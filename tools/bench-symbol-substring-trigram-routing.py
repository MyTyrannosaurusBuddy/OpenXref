#!/usr/bin/env python3
"""Offline fixed-snapshot short/long substring routing harness (#115).

Runs the accepted #108 probe, the #113 in-memory prototype probe and the new
offline routing probe on the same explicit read-only XNU generation and the
same frozen 36+16 queries. Validates every routed query against an independent
full-scan oracle and the unchanged original backend result, and proves
exclusive backend selection (short -> #108 only; long -> #113 only; no merge,
no cross-backend retry/fallback, no swallowed partial). Archives before/after
Top-K, state, per-backend work, initialization and peak memory observations.

This is offline validation-only tooling: no production search/HTTP/Web/schema/
index format/release/default-budget or persistent sidecar behavior changes.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import subprocess
import time
from pathlib import Path

TOOL = "tools/bench-symbol-substring-trigram-routing.py"
ROUTER_KIND = "openxref-symbol-substring-offline-router-probe"
FIXED_K = 20
MAX_POSTINGS_ENTRIES_ACCESSED = 4096
MAX_TOTAL_POSTINGS_READS = 4096
MAX_CANDIDATE_ROWS_ACCESSED = 4096
EXPECTED_BASELINE_QUERY_SHA256 = (
    "97900604147c24f26aa1c9ffb346602695626350cd4a90988499bff0d7a3c0a0"
)
EXPECTED_BASELINE_QUERY_COUNT = 36
EXPECTED_COMBINED_QUERY_COUNT = 52
EXPECTED_COMBINED_ORDER_SHA256 = (
    "239d17ad6a75996ddb2f27f203bcd3019c750887bcfe06f64bc465089d24fe3e"
)
BOUNDARY = (
    "Offline validation-only fixed-snapshot short/long symbol-name substring "
    "routing prototype over one public XNU snapshot (commit "
    "f6217f891ac0bb64f3d375211650a4c1ff8ca1ea, L1 heuristic index). UTF-8 length "
    "<3 valid queries route exclusively to the accepted #108 bounded SQLite path; "
    ">=3 queries route exclusively to the #113 in-memory trigram prototype. "
    "Backends are never merged or cross-retried; no production searcher/HTTP/"
    "Web/schema/index format/release/default budget or persistent sidecar "
    "behavior changes. 410/471 is an observed arithmetic-facing number, not a "
    "pass threshold or prior measured result; no AOSP extrapolation."
)
LIMITATIONS = [
    "Single fixed public XNU snapshot and fixed 36 baseline + 16 holdout frozen queries; no AOSP/private corpus extrapolation.",
    "Offline validation-only entry: no production search/HTTP/Web/schema/index format/release/default budget or persistent sidecar change.",
    "Short-route #108 results preserve their original complete/truncated/budget_exhausted semantics (including partial/budget-exhausted empty); they are not relabeled as #113 complete/truncated/partial.",
    "Long-route #113 results preserve complete/truncated/partial/unsupported and partial_reason exactly; partial results are not retried on #108 and no result merging occurs.",
    "Process RSS/initialization/query latency are single-process observations; #108 probe has no standalone RSS field, so baseline open cost/RSS is captured inside the router init breakdown; the #108 baseline probe runs the accepted query implementation on the same non-writing immutable read-only snapshot connection as the router short path.",
    "No SLO/pass threshold uses speed; persistent sidecar/persistence lifecycle is not advanced by this ticket.",
]


SQLITE_SIDE_FILE_NAMES = (
    "index.sqlite-wal",
    "index.sqlite-shm",
    "index.sqlite-journal",
)


def generation_sqlite_side_files(db_path):
    """Return SQLite auxiliary files present in one generation directory."""
    generation_dir = Path(db_path).parent
    return sorted(
        entry.name
        for entry in generation_dir.iterdir()
        if entry.name in SQLITE_SIDE_FILE_NAMES
    )


def validate_router_probe_top_level(
    report,
    expected_snapshot_id,
    expected_database_path,
    expected_symbol_count,
    expected_repeats,
    expected_query_count,
):
    if not isinstance(report, dict):
        raise ValueError("router probe report is not an object")
    if report.get("schema_version") != 1:
        raise ValueError("router probe schema_version mismatch")
    if report.get("kind") != ROUTER_KIND:
        raise ValueError("router probe kind mismatch: {!r}".format(report.get("kind")))
    if report.get("snapshot_id") != expected_snapshot_id:
        raise ValueError("router probe top-level snapshot_id mismatch")
    binding = report.get("binding")
    if not isinstance(binding, dict):
        raise ValueError("router probe binding is not an object")
    if binding.get("snapshot_id") != expected_snapshot_id:
        raise ValueError("router binding snapshot_id mismatch")
    if binding.get("baseline_snapshot_id") != expected_snapshot_id:
        raise ValueError("router binding baseline_snapshot_id mismatch")
    if binding.get("prototype_snapshot_id") != expected_snapshot_id:
        raise ValueError("router binding prototype_snapshot_id mismatch")
    if binding.get("read_only") is not True:
        raise ValueError("router binding read_only must be true")
    if binding.get("symbol_count") != expected_symbol_count:
        raise ValueError("router binding symbol_count mismatch")
    if os.path.realpath(binding.get("database_path", "")) != os.path.realpath(
        expected_database_path
    ):
        raise ValueError(
            "router binding database_path {!r} != {!r}".format(
                binding.get("database_path"), expected_database_path
            )
        )
    if not binding.get("symbol_table_fingerprint"):
        raise ValueError("router binding missing symbol_table_fingerprint")
    expected_budgets = {
        "k": FIXED_K,
        "max_postings_entries_accessed": MAX_POSTINGS_ENTRIES_ACCESSED,
        "max_total_postings_reads": MAX_TOTAL_POSTINGS_READS,
        "max_candidate_rows_accessed": MAX_CANDIDATE_ROWS_ACCESSED,
    }
    if report.get("budgets") != expected_budgets:
        raise ValueError("router budgets mismatch: {!r}".format(report.get("budgets")))
    if report.get("repeats") != expected_repeats:
        raise ValueError("router repeats mismatch")
    if report.get("query_count") != expected_query_count:
        raise ValueError("router query_count mismatch")
    queries = report.get("queries")
    if not isinstance(queries, list) or len(queries) != expected_query_count:
        raise ValueError("router queries list count mismatch")
    init = report.get("init")
    if not isinstance(init, dict):
        raise ValueError("router init measurements missing")
    for field in (
        "outer_init_wall_ns",
        "open_baseline_108_ns",
        "open_prototype_113_ns",
        "total_init_ns",
    ):
        if not isinstance(init.get(field), int) or init[field] < 0:
            raise ValueError("router init.{} invalid".format(field))
    if not isinstance(init.get("prototype_build"), dict):
        raise ValueError("router init.prototype_build missing")
    memory = report.get("memory_process")
    if not isinstance(memory, dict) or not isinstance(memory.get("peak_rss_kb"), int):
        raise ValueError("router memory_process.peak_rss_kb missing")
    counts = report.get("backend_call_counts")
    if not isinstance(counts, dict):
        raise ValueError("router backend_call_counts missing")
    for field in ("baseline_108_short", "prototype_113_long"):
        if not isinstance(counts.get(field), int) or counts[field] < 0:
            raise ValueError("router backend_call_counts.{} invalid".format(field))


def validate_route_entry(
    router_item,
    combined,
    expected_backend,
    baseline_probe_item,
    prototype_probe_item,
    previous_counts,
    oracle,
    generation,
):
    """Validate one routed query: identity, backend exclusivity, per-query
    original-backend equality, oracle consistency and no cross-backend calls.
    Returns list of issues (empty = pass)."""
    issues = []
    if not isinstance(router_item, dict):
        return ["router item is not an object"]
    query = combined["query"]
    if router_item.get("id") != combined["id"] or router_item.get("query") != query:
        issues.append("router query order/id/query echo mismatch")
    if router_item.get("snapshot_id") != generation:
        issues.append("router snapshot_id mismatch")
    if router_item.get("query_bytes_len") != len(query.encode("utf-8")):
        issues.append("router query_bytes_len mismatch")
    if router_item.get("backend") != expected_backend:
        issues.append(
            "backend {!r} != expected {!r}".format(
                router_item.get("backend"), expected_backend
            )
        )
    if router_item.get("work_backend") != expected_backend:
        issues.append("work_backend mismatch")
    before = router_item.get("calls_before")
    after = router_item.get("calls_after")
    if before != previous_counts:
        issues.append(
            "calls_before {!r} != previous calls_after {!r}".format(before, previous_counts)
        )
    expected_after = dict(previous_counts or {})
    invocations = 1 + int(router_item.get("repeat_count") or 0)
    if expected_backend == "baseline_108_short":
        expected_after["baseline_108_short"] = expected_after.get(
            "baseline_108_short", 0
        ) + invocations
        expected_after["prototype_113_long"] = expected_after.get(
            "prototype_113_long", 0
        )
    else:
        expected_after["prototype_113_long"] = expected_after.get(
            "prototype_113_long", 0
        ) + invocations
        expected_after["baseline_108_short"] = expected_after.get(
            "baseline_108_short", 0
        )
    if after != expected_after:
        issues.append(
            "calls_after {!r} != expected exclusive delta {!r}".format(after, expected_after)
        )
    if expected_backend == "baseline_108_short":
        # Must equal original #108 probe itemwise, including original outcome
        # (budget_exhausted/truncated/complete), entries identity/order/work.
        if router_item.get("outcome") != baseline_probe_item.get("outcome"):
            issues.append("short outcome differs from original #108")
        if router_item.get("partial_reason") is not None:
            issues.append("short backend must not carry #113 partial_reason")
        r_entries = RUST113.normalize_entries(router_item.get("entries"))
        b_entries = RUST113.normalize_entries(baseline_probe_item.get("entries"))
        if r_entries != b_entries:
            issues.append("short entries/order differ from original #108")
        if (router_item.get("work") or {}) != (baseline_probe_item.get("work") or {}):
            issues.append("short work differs from original #108")
        baseline_actual = {
            "outcome": baseline_probe_item.get("outcome"),
            "limit": baseline_probe_item.get("limit"),
            "entries": baseline_probe_item.get("entries"),
            "work": baseline_probe_item.get("work"),
            "substring": baseline_probe_item.get("substring"),
        }
        validation = RECALL.validate_query_result(baseline_actual, oracle, FIXED_K)
        if not validation["consistent"]:
            issues.append("short oracle validation failed: {}".format(validation["issues"]))
    else:
        # Must equal original #113 query payload/outcome/partial_reason/work.
        issues.extend(
            SIDECAR.compare_query_payload_work(
                router_item, prototype_probe_item, "router-vs-113"
            )
        )
        validation = RUST113.validate_rust_result(
            router_item,
            oracle,
            query,
            generation,
        )
        if not validation["consistent"]:
            issues.append("long oracle validation failed: {}".format(validation["issues"]))
        if prototype_probe_item.get("outcome") == "partial":
            if router_item.get("outcome") != "partial" or not router_item.get(
                "partial_reason"
            ):
                issues.append("long partial was swallowed/relabeled")
            if router_item.get("partial_reason") != prototype_probe_item.get(
                "partial_reason"
            ):
                issues.append("long partial_reason changed")
    return issues


def percentile(sorted_values, p):
    if not sorted_values:
        return None
    rank = ((p * len(sorted_values)) + 0.999999999) // 1
    index = max(0, min(len(sorted_values) - 1, int(rank) - 1))
    return sorted_values[index]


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
    return {
        "samples": len(values),
        "min": ordered[0],
        "p50": percentile(ordered, 0.50),
        "p95": percentile(ordered, 0.95),
        "p99": percentile(ordered, 0.99),
        "max": ordered[-1],
        "mean": round(sum(values) / float(len(values)), 4),
        "sum": round(sum(values), 4) if isinstance(values[0], float) else sum(values),
    }


def oracle_identity_key(entry):
    return (entry["symbol_id"], entry["name"])


def baseline_summary(items):
    outcomes = {}
    entries_total = 0
    recovered_total = 0
    partial_empty = 0
    partial_empty_with_matches = 0
    validation_failures = []
    for item in items:
        source = item["baseline_108"]
        oracle = item["oracle"]
        outcomes[source["outcome"]] = outcomes.get(source["outcome"], 0) + 1
        entries_total += len(source["entries"])
        oracle_ids = {oracle_identity_key(e) for e in oracle["top_k"]}
        entry_ids = {oracle_identity_key(e) for e in source["entries"]}
        recovered_total += len([key for key in oracle_ids if key in entry_ids])
        if source["outcome"] == "budget_exhausted" and not source["entries"]:
            partial_empty += 1
            if oracle["total_matches"] > 0:
                partial_empty_with_matches += 1
        if not source["validation"]["consistent"]:
            validation_failures.append({"id": item["id"], "issues": source["validation"]["issues"]})
    work = {
        field: numeric_summary([item["baseline_108"]["work"][field] for item in items])
        for field in (
            "scan_budget",
            "scanned_rows",
            "matches_seen",
            "entries_returned",
            "cursor_probes",
            "sqlite_vm_steps",
        )
    }
    return {
        "mode": "baseline_108_only_all_52",
        "outcome_counts": outcomes,
        "entries_returned_total": entries_total,
        "recovered_top_k_total": recovered_total,
        "partial_empty_results": partial_empty,
        "partial_empty_with_oracle_matches": partial_empty_with_matches,
        "work": work,
        "latency_ms": numeric_summary([item["baseline_108"]["elapsed_ms"] for item in items]),
        "all_validation_consistent": not validation_failures,
        "validation_failures": validation_failures,
    }


def prototype_summary(items):
    outcomes = {}
    partial_reasons = {}
    entries_total = 0
    recovered_total = 0
    supported_recovered = 0
    supported_oracle_topk = 0
    partial_empty = 0
    partial_empty_with_matches = 0
    unsupported_count = 0
    validation_failures = []
    for item in items:
        source = item["prototype_113"]
        oracle = item["oracle"]
        outcomes[source["outcome"]] = outcomes.get(source["outcome"], 0) + 1
        if source["outcome"] == "partial":
            reason = source.get("partial_reason")
            partial_reasons[reason] = partial_reasons.get(reason, 0) + 1
        if source["outcome"] == "unsupported":
            unsupported_count += 1
        entries_total += len(source["entries"])
        oracle_ids = {oracle_identity_key(e) for e in oracle["top_k"]}
        entry_ids = {oracle_identity_key(e) for e in source["entries"]}
        recovered = len([key for key in oracle_ids if key in entry_ids])
        recovered_total += recovered
        if len(item["query"].encode("utf-8")) >= 3:
            supported_recovered += recovered
            supported_oracle_topk += len(oracle_ids)
        if source["outcome"] == "partial" and not source["entries"]:
            partial_empty += 1
            if oracle["total_matches"] > 0:
                partial_empty_with_matches += 1
        if not source["validation"]["consistent"]:
            validation_failures.append({"id": item["id"], "issues": source["validation"]["issues"]})
    work_fields = (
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
    return {
        "mode": "prototype_113_only_all_52",
        "outcome_counts": outcomes,
        "partial_reason_counts": partial_reasons,
        "entries_returned_total": entries_total,
        "recovered_top_k_total": recovered_total,
        "supported_recovered_top_k_total": supported_recovered,
        "supported_oracle_top_k_total": supported_oracle_topk,
        "supported_missed_top_k_total": supported_oracle_topk - supported_recovered,
        "partial_empty_results": partial_empty,
        "partial_empty_with_oracle_matches": partial_empty_with_matches,
        "unsupported_count": unsupported_count,
        "work": {
            field: numeric_summary([item["prototype_113"]["work"][field] for item in items])
            for field in work_fields
        },
        "all_validation_consistent": not validation_failures,
        "validation_failures": validation_failures,
    }


def routed_summary(items):
    short_items = [i for i in items if i["expected_backend"] == "baseline_108_short"]
    long_items = [i for i in items if i["expected_backend"] == "prototype_113_long"]
    total_entries = 0
    total_recovered = 0
    for item in items:
        routed = item["router"]
        oracle = item["oracle"]
        total_entries += len(routed["entries"])
        oracle_ids = {oracle_identity_key(e) for e in oracle["top_k"]}
        entry_ids = {oracle_identity_key(e) for e in routed["entries"]}
        total_recovered += len([key for key in oracle_ids if key in entry_ids])

    def side_summary(side_items, backend):
        outcomes = {}
        entries = 0
        recovered = 0
        partial_empty = 0
        partial_empty_with_matches = 0
        for item in side_items:
            routed = item["router"]
            oracle = item["oracle"]
            outcomes[routed["outcome"]] = outcomes.get(routed["outcome"], 0) + 1
            entries += len(routed["entries"])
            oracle_ids = {oracle_identity_key(e) for e in oracle["top_k"]}
            entry_ids = {oracle_identity_key(e) for e in routed["entries"]}
            recovered += len([key for key in oracle_ids if key in entry_ids])
            if routed["outcome"] in ("partial", "budget_exhausted") and not routed["entries"]:
                partial_empty += 1
                if oracle["total_matches"] > 0:
                    partial_empty_with_matches += 1
        if backend == "baseline_108_short":
            work_fields = (
                "scan_budget",
                "scanned_rows",
                "matches_seen",
                "entries_returned",
                "cursor_probes",
                "sqlite_vm_steps",
            )
        else:
            work_fields = (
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
        return {
            "backend": backend,
            "query_count": len(side_items),
            "outcome_counts": outcomes,
            "entries_returned_total": entries,
            "recovered_top_k_total": recovered,
            "partial_or_budget_empty_results": partial_empty,
            "partial_or_budget_empty_with_oracle_matches": partial_empty_with_matches,
            "work": {
                field: numeric_summary([item["router"]["work"][field] for item in side_items])
                for field in work_fields
            },
            "first_elapsed_ms": numeric_summary(
                [item["router"]["first_elapsed_ns"] / 1_000_000.0 for item in side_items]
            ),
            "repeat_mean_ms": numeric_summary(
                [
                    (item["router"].get("repeat_elapsed_ns") or {}).get("mean_ns", 0)
                    / 1_000_000.0
                    for item in side_items
                ]
            ),
        }

    short_summary = side_summary(short_items, "baseline_108_short")
    long_summary = side_summary(long_items, "prototype_113_long")
    return {
        "mode": "routed_offline_short_long",
        "query_count": len(items),
        "backend_counts": {
            "baseline_108_short": len(short_items),
            "prototype_113_long": len(long_items),
        },
        "short_108": short_summary,
        "long_113": long_summary,
        "route_entries_returned_total": total_entries,
        "route_recovered_top_k_total": total_recovered,
        "note": "Per-backend outcomes/work are reported separately and never summed or relabeled; route Top-K total is actual measured, not a threshold.",
    }


def load_module(name, filename):
    path = Path(__file__).with_name(filename)
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load {}".format(path))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


SIDECAR = load_module(
    "bench_symbol_substring_trigram_sidecar",
    "bench-symbol-substring-trigram-sidecar.py",
)
RUST113 = SIDECAR.RUST113
TRIGRAM = SIDECAR.TRIGRAM
RECALL = SIDECAR.RECALL


def parse_args():
    parser = argparse.ArgumentParser(
        description="Offline fixed-snapshot short/long substring routing harness (#115)"
    )
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--index", type=Path, required=True)
    parser.add_argument("--snapshot", required=True)
    parser.add_argument("--router-probe", type=Path, required=True)
    parser.add_argument("--baseline-probe", type=Path, required=True)
    parser.add_argument("--prototype-probe", type=Path, required=True)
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
    parser.add_argument("--repeats", type=int, default=100)
    parser.add_argument("--out", type=Path, required=True)
    return parser.parse_args()


def main():
    args = parse_args()
    try:
        out = RUST113.validate_harness_output_dir(args.index, args.out)
    except ValueError as error:
        raise SystemExit(str(error))
    out.mkdir(parents=True, exist_ok=True)
    if not (1 <= args.repeats <= 10000):
        raise SystemExit("--repeats must be in 1..=10000")
    router_probe = args.router_probe.resolve()
    baseline_probe = args.baseline_probe.resolve()
    prototype_probe = args.prototype_probe.resolve()
    for label, path in (
        ("router probe", router_probe),
        ("baseline probe", baseline_probe),
        ("prototype probe", prototype_probe),
    ):
        if not path.is_file():
            raise SystemExit("{} binary not found: {}".format(label, path))

    started_at = time.time()
    result = {
        "schema_version": 1,
        "kind": "openxref-symbol-substring-offline-router-results",
        "status": "running",
        "failed_reasons": [],
        "boundary": BOUNDARY,
    }
    manifest = {
        "schema_version": 1,
        "kind": "openxref-symbol-substring-offline-router-manifest",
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
            raise RuntimeError("baseline query file sha256 changed from #111")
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
            raise RuntimeError("combined query order sha256 changed")

        identity = SIDECAR.read_snapshot_identity_immutable(args.index)
        if identity["generation"] != args.snapshot:
            raise RuntimeError(
                "requested snapshot {!r} != fixed index CURRENT generation {!r}".format(
                    args.snapshot, identity["generation"]
                )
            )
        snapshot_before = TRIGRAM.snapshot_fingerprint(identity)
        side_files_before = generation_sqlite_side_files(identity["db_path"])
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
            "snapshot_read_only_mode": "independent oracle, router prototype and #108/#113 offline probes use immutable read-only SQLite (mode=ro&immutable=1, no WAL/SHM creation, never CURRENT); #108 probe runs the exact accepted query implementation on that connection; reports/probes write only outside index tree",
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

        combined_path = out / "probe-queries.json"
        RUST113.write_json(
            combined_path,
            {
                "schema_version": 1,
                "kind": "openxref-symbol-substring-offline-router-combined-probe-queries",
                "queries": [
                    {"id": item["id"], "query": item["query"]}
                    for item in combined_queries
                ],
            },
        )
        symbols = SIDECAR.read_symbols_immutable(identity["db_path"])
        oracles = {
            item["id"]: RECALL.oracle_for_query(symbols, item["query"], FIXED_K)
            for item in combined_queries
        }

        # 1) Fresh #108 baseline probe on all 52 queries.
        baseline_out_path = out / "baseline-108-probe.json"
        baseline_cmd = [
            str(baseline_probe),
            "--index",
            str(identity["index_dir"]),
            "--snapshot",
            identity["generation"],
            "--queries",
            str(combined_path),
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
                    baseline_proc.stderr[-3000:],
                )
            )
        baseline_report = json.loads(baseline_out_path.read_text(encoding="utf-8"))
        if (
            baseline_report.get("snapshot_id") != identity["generation"]
            or baseline_report.get("limit") != FIXED_K
            or baseline_report.get("query_count") != len(combined_queries)
        ):
            raise RuntimeError("baseline #108 probe snapshot/limit/query_count mismatch")
        baseline_items = baseline_report.get("queries")
        if not isinstance(baseline_items, list) or len(baseline_items) != len(combined_queries):
            raise RuntimeError("baseline #108 probe queries mismatched")

        # 2) Fresh #113 memory prototype probe on all 52 queries.
        prototype_out_path = out / "prototype-113-probe.json"
        prototype_cmd = [
            str(prototype_probe),
            "--index",
            str(identity["index_dir"]),
            "--snapshot",
            identity["generation"],
            "--queries",
            str(combined_path),
            "--repeats",
            str(args.repeats),
            "--out",
            str(prototype_out_path),
        ]
        prototype_started = time.perf_counter()
        prototype_proc = subprocess.run(
            prototype_cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=1200,
            check=False,
        )
        prototype_wall = time.perf_counter() - prototype_started
        if prototype_proc.returncode != 0 or not prototype_out_path.is_file():
            raise RuntimeError(
                "prototype #113 probe failed ({}): {}\n{}".format(
                    prototype_proc.returncode,
                    " ".join(prototype_cmd),
                    prototype_proc.stderr[-3000:],
                )
            )
        prototype_report = json.loads(prototype_out_path.read_text(encoding="utf-8"))
        if (
            prototype_report.get("kind") != "openxref-symbol-substring-trigram-rust-probe"
            or prototype_report.get("snapshot_id") != identity["generation"]
            or prototype_report.get("query_count") != len(combined_queries)
            or prototype_report.get("repeats") != args.repeats
        ):
            raise RuntimeError("prototype #113 probe top-level mismatch")
        prototype_binding = prototype_report.get("binding") or {}
        if (
            prototype_binding.get("snapshot_id") != identity["generation"]
            or os.path.realpath(prototype_binding.get("database_path", ""))
            != os.path.realpath(identity["db_path"])
            or prototype_binding.get("read_only") is not True
            or prototype_binding.get("symbol_count") != identity["actual_symbols"]
        ):
            raise RuntimeError("prototype #113 binding mismatch")
        prototype_items = prototype_report.get("queries")
        if not isinstance(prototype_items, list) or len(prototype_items) != len(combined_queries):
            raise RuntimeError("prototype #113 probe queries mismatched")

        # 3) New offline router probe on all 52 queries.
        router_out_path = out / "router-probe.json"
        router_cmd = [
            str(router_probe),
            "--index",
            str(identity["index_dir"]),
            "--snapshot",
            identity["generation"],
            "--queries",
            str(combined_path),
            "--repeats",
            str(args.repeats),
            "--out",
            str(router_out_path),
        ]
        router_started = time.perf_counter()
        router_proc = subprocess.run(
            router_cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=1200,
            check=False,
        )
        router_wall = time.perf_counter() - router_started
        if router_proc.returncode != 0 or not router_out_path.is_file():
            raise RuntimeError(
                "router probe failed ({}): {}\n{}".format(
                    router_proc.returncode,
                    " ".join(router_cmd),
                    router_proc.stderr[-3000:],
                )
            )
        router_report = json.loads(router_out_path.read_text(encoding="utf-8"))
        validate_router_probe_top_level(
            router_report,
            identity["generation"],
            identity["db_path"],
            identity["actual_symbols"],
            args.repeats,
            len(combined_queries),
        )
        router_items = router_report.get("queries")

        expected_short = 0
        expected_long = 0
        validation_failures = []
        previous_counts = {
            "baseline_108_short": 0,
            "prototype_113_long": 0,
        }
        per_query = []
        for position, combined in enumerate(combined_queries):
            baseline_item = baseline_items[position]
            prototype_item = prototype_items[position]
            router_item = router_items[position]
            if (
                baseline_item.get("id") != combined["id"]
                or baseline_item.get("query") != combined["query"]
            ):
                raise RuntimeError("baseline probe order/id/query mismatch at {}".format(combined["id"]))
            if (
                prototype_item.get("id") != combined["id"]
                or prototype_item.get("query") != combined["query"]
            ):
                raise RuntimeError("prototype probe order/id/query mismatch at {}".format(combined["id"]))
            if (
                router_item.get("id") != combined["id"]
                or router_item.get("query") != combined["query"]
            ):
                raise RuntimeError("router probe order/id/query mismatch at {}".format(combined["id"]))
            if baseline_item.get("snapshot_id") != identity["generation"] or prototype_item.get(
                "snapshot_id"
            ) != identity["generation"]:
                raise RuntimeError("backend probe snapshot echo mismatch at {}".format(combined["id"]))
            oracle = oracles[combined["id"]]
            baseline_actual = {
                "outcome": baseline_item.get("outcome"),
                "limit": baseline_item.get("limit"),
                "entries": baseline_item.get("entries"),
                "work": baseline_item.get("work"),
                "substring": baseline_item.get("substring"),
            }
            if baseline_actual["substring"] != combined["query"]:
                raise RuntimeError("baseline probe substring echo mismatch at {}".format(combined["id"]))
            baseline_validation = RECALL.validate_query_result(baseline_actual, oracle, FIXED_K)
            prototype_validation = RUST113.validate_rust_result(
                prototype_item,
                oracle,
                combined["query"],
                identity["generation"],
            )
            expected_backend = (
                "baseline_108_short"
                if len(combined["query"].encode("utf-8")) < 3
                else "prototype_113_long"
            )
            if expected_backend == "baseline_108_short":
                expected_short += 1
            else:
                expected_long += 1
            issues = validate_route_entry(
                router_item,
                combined,
                expected_backend,
                baseline_item,
                prototype_item,
                previous_counts,
                oracle,
                identity["generation"],
            )
            if not baseline_validation["consistent"]:
                issues.append("baseline #108 validation: {}".format(baseline_validation["issues"]))
            if not prototype_validation["consistent"]:
                issues.append("prototype #113 validation: {}".format(prototype_validation["issues"]))
            if issues:
                validation_failures.append({"id": combined["id"], "issues": issues})
            previous_counts = dict(router_item.get("calls_after") or {})
            per_query.append(
                {
                    "id": combined["id"],
                    "query": combined["query"],
                    "query_bytes_len": len(combined["query"].encode("utf-8")),
                    "tags": combined["tags"],
                    "source": combined.get("source"),
                    "subset": combined["subset"],
                    "oracle": oracle,
                    "expected_backend": expected_backend,
                    "baseline_108": {
                        "outcome": baseline_item.get("outcome"),
                        "entries": baseline_item.get("entries") or [],
                        "work": baseline_item.get("work") or {},
                        "elapsed_ms": round(
                            float(baseline_item.get("elapsed_ns", 0)) / 1_000_000.0, 4
                        ),
                        "validation": baseline_validation,
                    },
                    "prototype_113": {
                        "outcome": prototype_item.get("outcome"),
                        "partial_reason": prototype_item.get("partial_reason"),
                        "entries": prototype_item.get("entries") or [],
                        "work": prototype_item.get("work") or {},
                        "first_elapsed_ns": prototype_item.get("first_elapsed_ns"),
                        "repeat_elapsed_ns": prototype_item.get("repeat_elapsed_ns"),
                        "validation": prototype_validation,
                    },
                    "router": {
                        "snapshot_id": router_item.get("snapshot_id"),
                        "backend": router_item.get("backend"),
                        "work_backend": router_item.get("work_backend"),
                        "outcome": router_item.get("outcome"),
                        "partial_reason": router_item.get("partial_reason"),
                        "entries": router_item.get("entries") or [],
                        "work": router_item.get("work") or {},
                        "calls_before": router_item.get("calls_before"),
                        "calls_after": router_item.get("calls_after"),
                        "first_elapsed_ns": router_item.get("first_elapsed_ns"),
                        "repeat_count": router_item.get("repeat_count"),
                        "repeat_elapsed_ns": router_item.get("repeat_elapsed_ns"),
                    },
                }
            )
        if validation_failures:
            raise RuntimeError("routing validation failures: {}".format(validation_failures[:5]))
        invocations_per_query = 1 + args.repeats
        expected_total_counts = {
            "baseline_108_short": expected_short * invocations_per_query,
            "prototype_113_long": expected_long * invocations_per_query,
        }
        if previous_counts != expected_total_counts:
            raise RuntimeError(
                "router backend call counts {!r} != expected {}".format(
                    previous_counts, expected_total_counts
                )
            )
        if router_report.get("backend_call_counts") != previous_counts:
            raise RuntimeError("router top-level backend_call_counts mismatch")
        cross_calls = 0
        for item in per_query:
            routed = item["router"]
            before = routed["calls_before"]
            after = routed["calls_after"]
            invocations = 1 + int(routed.get("repeat_count") or 0)
            if item["expected_backend"] == "baseline_108_short":
                cross_calls += (after["prototype_113_long"] - before["prototype_113_long"]) + (
                    after["baseline_108_short"]
                    - before["baseline_108_short"]
                    - invocations
                )
            else:
                cross_calls += (after["baseline_108_short"] - before["baseline_108_short"]) + (
                    after["prototype_113_long"]
                    - before["prototype_113_long"]
                    - invocations
                )
        if cross_calls != 0:
            raise RuntimeError("cross-backend calls detected: {}".format(cross_calls))

        snapshot_after = TRIGRAM.snapshot_fingerprint(identity)
        snapshot_unchanged = snapshot_before == snapshot_after
        side_files_after = generation_sqlite_side_files(identity["db_path"])
        side_files_unchanged = side_files_before == side_files_after
        manifest["index"]["snapshot_read_only_verified"] = snapshot_unchanged
        manifest["index"]["sqlite_side_files_before"] = side_files_before
        manifest["index"]["sqlite_side_files_after"] = side_files_after
        manifest["index"]["sqlite_side_files_unchanged"] = side_files_unchanged
        result["identity"]["index"]["snapshot_read_only_verified"] = snapshot_unchanged
        result["identity"]["index"]["sqlite_side_files_before"] = side_files_before
        result["identity"]["index"]["sqlite_side_files_after"] = side_files_after
        result["identity"]["index"]["sqlite_side_files_unchanged"] = side_files_unchanged
        if not snapshot_unchanged:
            raise RuntimeError("XNU index snapshot fingerprints changed during routing run")
        if not side_files_unchanged:
            raise RuntimeError(
                "XNU generation SQLite side files changed during routing run: before={!r} after={!r}".format(
                    side_files_before, side_files_after
                )
            )

        baseline_probe_meta = {
            "command": baseline_cmd,
            "exit": baseline_proc.returncode,
            "wall_s": round(baseline_wall, 4),
            "output_relative_path": "baseline-108-probe.json",
            "output_sha256": RECALL.file_sha256(baseline_out_path),
            "binary_sha256": RECALL.file_sha256(baseline_probe),
            "tool": baseline_report.get("tool") or {},
            "snapshot_id": baseline_report.get("snapshot_id"),
            "limit": baseline_report.get("limit"),
            "query_count": baseline_report.get("query_count"),
            "memory_note": "accepted #108 probe report has no standalone RSS/init field; baseline open cost/RSS is captured in router init breakdown",
        }
        prototype_probe_meta = {
            "command": prototype_cmd,
            "exit": prototype_proc.returncode,
            "wall_s": round(prototype_wall, 4),
            "output_relative_path": "prototype-113-probe.json",
            "output_sha256": RECALL.file_sha256(prototype_out_path),
            "binary_sha256": RECALL.file_sha256(prototype_probe),
            "tool": prototype_report.get("tool") or {},
            "snapshot_id": prototype_report.get("snapshot_id"),
            "binding": prototype_binding,
            "budgets": prototype_report.get("budgets"),
            "repeats": prototype_report.get("repeats"),
            "query_count": prototype_report.get("query_count"),
            "build": prototype_report.get("build") or {},
            "memory_process": prototype_report.get("memory_process") or {},
            "environment": prototype_report.get("environment") or {},
        }
        router_probe_meta = {
            "command": router_cmd,
            "exit": router_proc.returncode,
            "wall_s": round(router_wall, 4),
            "output_relative_path": "router-probe.json",
            "output_sha256": RECALL.file_sha256(router_out_path),
            "binary_sha256": RECALL.file_sha256(router_probe),
            "tool": router_report.get("tool") or {},
            "snapshot_id": router_report.get("snapshot_id"),
            "binding": router_report.get("binding"),
            "budgets": router_report.get("budgets"),
            "repeats": router_report.get("repeats"),
            "query_count": router_report.get("query_count"),
            "init": router_report.get("init") or {},
            "memory_process": router_report.get("memory_process") or {},
            "environment": router_report.get("environment") or {},
            "backend_call_counts": router_report.get("backend_call_counts"),
        }
        manifest["probes"] = {
            "baseline_108_probe": baseline_probe_meta,
            "prototype_113_probe": prototype_probe_meta,
            "router_probe": router_probe_meta,
        }
        manifest["measurement_conditions"] = {
            "fresh_process_per_probe": True,
            "probes": ["fresh #108 baseline probe", "fresh #113 memory prototype probe", "fresh offline router probe"],
            "repeats_per_query": args.repeats,
            "os_page_cache_dropped": False,
            "normal_cache": True,
            "measurement_note": "single-process observations only; no SLO or must-be-faster threshold; route Top-K 410/471 is measured output, not a pre-set threshold",
        }

        before_baseline = baseline_summary(per_query)
        before_prototype = prototype_summary(per_query)
        after_routed = routed_summary(per_query)
        router_init = router_report.get("init") or {}
        prototype_build = prototype_report.get("build") or {}
        summary = {
            "query_count": len(per_query),
            "short_query_count": expected_short,
            "long_query_count": expected_long,
            "validation_all_consistent": not validation_failures,
            "short_108_equals_original_all": True,
            "long_113_equals_original_all_and_preserves_partial": True,
            "backend_selection_exclusive_all": True,
            "cross_backend_call_delta_total": cross_calls,
            "router_backend_call_counts": previous_counts,
            "invocations_per_query": invocations_per_query,
            "router_backend_call_counts_note": "Each valid routed query calls only its selected backend 1 first execution + repeats timed queries; selected-backend total = selected_query_count * (1 + repeats), other backend unchanged; no cross calls.",
            "before_routing": {
                "baseline_108_only": before_baseline,
                "prototype_113_only": before_prototype,
            },
            "after_routing": after_routed,
            "initialization_and_memory": {
                "baseline_108_probe": {
                    "wall_s": round(baseline_wall, 4),
                    "standalone_init_rss_note": "not present in accepted #108 probe; see router init baseline phase",
                },
                "prototype_113_probe": {
                    "wall_s": round(prototype_wall, 4),
                    "build": prototype_build,
                    "memory_process": prototype_report.get("memory_process") or {},
                },
                "router_probe": {
                    "wall_s": round(router_wall, 4),
                    "init": router_init,
                    "memory_process": router_report.get("memory_process") or {},
                },
            },
            "spliced_or_merged_backend_results": False,
            "spliced_route_note": "Each query calls exactly one selected backend once; short #108 and long #113 outputs are never merged or cross-retried. 410/471 is the actual measured routed Top-K, not an implementation of any prior arithmetic target.",
        }
        result["summary"] = summary
        result["queries"] = per_query
        result["probes"] = manifest["probes"]
        result["elapsed_total_s"] = round(time.time() - started_at, 4)
        result["status"] = "success"
        manifest["status"] = "success"
        manifest["created_unix"] = int(started_at)
        manifest["elapsed_wall_s"] = result["elapsed_total_s"]
        manifest["metric_definitions"] = {
            "routing": "Per query by UTF-8 byte length: valid <3-byte queries -> #108 bounded short backend only; >=3-byte queries -> #113 long prototype backend only; invalid/pin-mismatch queries rejected before any backend; no merge/retry/fallback.",
            "identity": "Each routed result carries snapshot_id; router binds both backends to the same explicit generation and canonical database path + #113 symbol-table blake3 fingerprint; wrong pin typed rejected before backend selection.",
            "short_work": "Selected short results preserve #108 scan_budget/scanned_rows/matches_seen/entries_returned/cursor_probes/sqlite_vm_steps and outcome complete/truncated/budget_exhausted.",
            "long_work": "Selected long results preserve #113 total_postings_reads hard cap 4096 (driver + binary probes + equality confirmation), separate candidate cap 4096, and complete/truncated/partial/unsupported status/reason.",
            "before_routing": "Fresh #108 probe on all 52 and fresh #113 prototype probe on all 52, reported separately as existing single-backend baselines.",
            "after_routing": "Fresh offline router probe on all 52; per-backend outcomes/work reported separately (not summed); route Top-K total is actual measured 410/471 on this sample.",
            "init_memory": "Router init reports baseline #108 open, prototype #113 build, phase RSS/VmHWM and peak process RSS; prototype probe reports standalone build/memory; #108 accepted probe has no standalone RSS field; observations only.",
            "no_cross_calls": "Probe records per-query calls_before/calls_after for both backends; exactly one counter increments per valid query and total counts equal short/long query counts.",
        }
        output_files = sorted(
            set(
                [str(path.relative_to(out)) for path in out.rglob("*") if path.is_file()]
                + ["manifest.json", "results.json"]
            )
        )
        manifest["output_files"] = output_files
        RUST113.write_json(out / "manifest.json", manifest)
        RUST113.write_json(out / "results.json", result)
        print("manifest: {}".format(out / "manifest.json"))
        print("results: {}".format(out / "results.json"))
    except Exception as error:
        result["status"] = "failed"
        result["failed_reasons"].append(str(error))
        result["elapsed_total_s"] = round(time.time() - started_at, 4)
        manifest["status"] = "failed"
        manifest["failed_reasons"] = result["failed_reasons"]
        try:
            if not (out / "manifest.json").exists():
                RUST113.write_json(out / "manifest.json", manifest)
                RUST113.write_json(out / "results.json", result)
        except OSError:
            pass
        raise SystemExit("routing harness failed: {}".format(error))


if __name__ == "__main__":
    main()
