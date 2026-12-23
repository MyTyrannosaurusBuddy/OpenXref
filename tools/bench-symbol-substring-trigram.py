#!/usr/bin/env python3
"""Offline UTF-8 trigram candidate prototype for symbol-name substring queries (#112).

This is an offline reproducible prototype and measurement harness, not a
production schema/runtime/API/Web change. It reads the fixed read-only XNU
snapshot, builds an independent in-memory/sidecar trigram candidate index,
runs the fixed #111 36-query set (same members/order) plus at least 12 frozen
independent holdout queries, and compares each supported result against an
independent full-scan oracle and the accepted #108 baseline.

Prototype rules:
- UTF-8 3-byte grams are candidate generation only. Original-name exact literal
  byte containment is always rechecked (case-sensitive, no trim, no Unicode
  normalization; +%_* ordinary).
- Queries shorter than 3 UTF-8 bytes are explicitly `unsupported`, never
  "no match".
- Query order is the global (name UTF-8 bytes, symbol_id) ordinal order; same
  names keep distinct IDs.
- Postings reads (driver sequential reads, binary-search membership probes and
  final equality confirmation reads), candidate-row accesses and exact matches
  are counted separately. A per-query total postings-read/candidate budget
  returns explicit `partial` state, never complete/no-result, and query
  execution never materializes all postings or scans all names.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import platform
import shutil
import sqlite3
import subprocess
import sys
import time
from pathlib import Path

try:
    import resource
except ImportError:  # pragma: no cover - non-Linux fallback
    resource = None

TOOL = "tools/bench-symbol-substring-trigram.py"
TRIGRAM_BYTES = 3
FIXED_K = 20
MAX_POSTINGS_ENTRIES_ACCESSED = 4096
MAX_TOTAL_POSTINGS_READS = 4096
MAX_CANDIDATE_ROWS_ACCESSED = 4096
SIDECAR_MAGIC = b"OXTRIG1\n"
PROTOTYPE_ALGORITHM = "python_offline_utf8_trigram_probe"
EXPECTED_BASELINE_QUERY_SHA256 = (
    "97900604147c24f26aa1c9ffb346602695626350cd4a90988499bff0d7a3c0a0"
)
EXPECTED_BASELINE_QUERY_COUNT = 36
MIN_HOLDOUT_QUERIES = 12
MIN_SYMBOLS = 100000
VALID_PROTO_OUTCOMES = ("complete", "truncated", "partial", "unsupported")
PARTIAL_REASONS = ("postings_budget_exhausted", "candidate_budget_exhausted")
BOUNDARY = (
    "Offline Python prototype and measurement over one fixed public XNU snapshot "
    "(commit f6217f891ac0bb64f3d375211650a4c1ff8ca1ea, L1 heuristic index). It evaluates "
    "an independent UTF-8 3-byte trigram candidate index and bounded query prototype "
    "without changing production schema, index format, runtime, API, Web or default "
    "budget. Results are not an AOSP extrapolation, not a production performance/SLO "
    "claim, and not a full-index coverage promise."
)
LIMITATIONS = [
    "Single fixed public XNU snapshot and fixed 36 baseline + 16 holdout query sample; no AOSP/private corpus extrapolation.",
    "Python offline prototype, not production Rust: build time, query latency and process peak RSS include Python/interpreter overhead and are observations only.",
    "Sidecar format is prototype-only varint delta postings; it is not written into the production index schema or served by the product.",
    "Queries shorter than 3 UTF-8 bytes are explicitly unsupported and are not counted as no-match.",
    "Partial under the prototype total postings-read/candidate budgets is a partial result, never a no-match/completeness claim.",
    "No SLO/pass threshold uses timing; oracle is offline validation only, never wired into a service.",
]


def load_recall_module():
    path = Path(__file__).with_name("bench-symbol-substring-recall.py")
    spec = importlib.util.spec_from_file_location("bench_symbol_substring_recall", path)
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load {}".format(path))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


RECALL = load_recall_module()


def round_ms(seconds):
    return round(seconds * 1000.0, 4)


def percentile(values, p):
    if not values:
        return None
    ordered = sorted(values)
    rank = max(0, min(len(ordered) - 1, int((p * len(ordered) + 0.999999999) // 1) - 1))
    return ordered[rank]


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
    return {
        "samples": len(values),
        "min": min(values),
        "p50": percentile(values, 0.50),
        "p95": percentile(values, 0.95),
        "p99": percentile(values, 0.99),
        "max": max(values),
        "mean": round(sum(values) / float(len(values)), 4),
        "sum": round(sum(values), 4) if isinstance(values[0], float) else sum(values),
    }


def proc_status_kb():
    """Return (VmRSS_kb, VmHWM_kb) on Linux, else (None, None)."""
    rss = None
    hwm = None
    try:
        for line in Path("/proc/self/status").read_text().splitlines():
            if line.startswith("VmRSS:"):
                rss = int(line.split()[1])
            elif line.startswith("VmHWM:"):
                hwm = int(line.split()[1])
    except (OSError, ValueError):
        pass
    return rss, hwm


def peak_rss_kb_fallback():
    if resource is not None:
        try:
            # Linux reports kilobytes; macOS reports bytes.
            value = int(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss)
            return value if sys.platform.startswith("linux") else value // 1024
        except (ValueError, OSError):
            pass
    return None


def environ(out):
    ram_kb = None
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemTotal:"):
                ram_kb = int(line.split()[1])
                break
    except OSError:
        pass
    load = None
    try:
        load = [round(value, 2) for value in os.getloadavg()]
    except (AttributeError, OSError):
        pass
    disk = shutil.disk_usage(str(out))
    cpu_model = None
    try:
        for line in Path("/proc/cpuinfo").read_text(
            encoding="utf-8", errors="replace"
        ).splitlines():
            if line.lower().startswith("model name"):
                cpu_model = line.split(":", 1)[1].strip()
                break
    except OSError:
        pass
    return {
        "platform": platform.platform(),
        "system": platform.system(),
        "machine": platform.machine(),
        "kernel": platform.release(),
        "cpu_model": cpu_model,
        "cpu_count": os.cpu_count(),
        "ram_total_kb": ram_kb,
        "load_average_start": load,
        "disk_path": str(out),
        "disk_free_bytes": disk.free,
        "disk_total_bytes": disk.total,
        "python": sys.version.split()[0],
        "os_page_cache_dropped": False,
        "timing_note": "Python prototype single-process wall/library-call observations; no cache drop, no SLO/pass threshold",
    }


def read_snapshot_identity(index_dir):
    index_dir = Path(index_dir).resolve()
    current_path = index_dir / "CURRENT"
    if not current_path.is_file():
        raise RuntimeError("index CURRENT missing: {}".format(current_path))
    generation = current_path.read_text(encoding="utf-8").strip()
    if not generation:
        raise RuntimeError("index CURRENT is empty")
    generation_dir = index_dir / "generations" / generation
    manifest_path = generation_dir / "manifest.json"
    db_path = generation_dir / "index.sqlite"
    if not manifest_path.is_file() or not db_path.is_file():
        raise RuntimeError("index generation artifacts missing for {}".format(generation))
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    conn = RECALL.open_readonly(db_path)
    try:
        symbols = conn.execute("SELECT COUNT(*) FROM symbols").fetchone()[0]
        files = conn.execute("SELECT COUNT(*) FROM files").fetchone()[0]
        refs = conn.execute("SELECT COUNT(*) FROM refs").fetchone()[0]
    finally:
        conn.close()
    if symbols < MIN_SYMBOLS:
        raise RuntimeError("actual symbols {} < required {}".format(symbols, MIN_SYMBOLS))
    if manifest.get("symbols") is not None and manifest.get("symbols") != symbols:
        raise RuntimeError(
            "manifest symbols {} != SQLite symbols {}".format(manifest.get("symbols"), symbols)
        )
    return {
        "index_dir": str(index_dir),
        "generation": generation,
        "format": manifest.get("format"),
        "extractor_version": manifest.get("extractor_version"),
        "builder": manifest.get("builder") or {},
        "manifest_sha256": RECALL.file_sha256(manifest_path),
        "sqlite_sha256": RECALL.file_sha256(db_path),
        "sqlite_bytes": db_path.stat().st_size,
        "sqlite_counts": {"files": files, "symbols": symbols, "refs": refs},
        "actual_symbols": symbols,
        "db_path": str(db_path),
        "manifest_path": str(manifest_path),
        "current_path": str(current_path),
    }


def snapshot_fingerprint(identity):
    return {
        "current": Path(identity["current_path"]).read_bytes(),
        "sqlite_sha256": RECALL.file_sha256(identity["db_path"]),
        "manifest_sha256": RECALL.file_sha256(identity["manifest_path"]),
    }


def load_holdout_file(path, baseline_queries):
    path = Path(path)
    raw = path.read_text(encoding="utf-8")
    value = json.loads(raw)
    if value.get("schema_version") != 1:
        raise RuntimeError("holdout query file schema_version must be 1")
    if value.get("kind") != "openxref-symbol-substring-trigram-holdout-queries":
        raise RuntimeError("holdout query file kind mismatch")
    corpus = value.get("corpus") or {}
    if corpus.get("commit") != RECALL.XNU_COMMIT:
        raise RuntimeError("holdout query file corpus commit does not match pinned XNU")
    if value.get("k") != FIXED_K:
        raise RuntimeError("holdout query file k must be {}".format(FIXED_K))
    rule = value.get("selection_rule") or {}
    if not rule.get("frozen_before_prototype_results"):
        raise RuntimeError("holdout selection_rule must declare frozen_before_prototype_results=true")
    queries = value.get("queries")
    if not isinstance(queries, list) or len(queries) < MIN_HOLDOUT_QUERIES:
        raise RuntimeError(
            "holdout query file must contain at least {} queries".format(MIN_HOLDOUT_QUERIES)
        )
    baseline_ids = {item["id"] for item in baseline_queries}
    baseline_queries_text = {item["query"] for item in baseline_queries}
    seen_ids = set()
    seen_queries = set()
    parsed = []
    tag_counts = {}
    for index, item in enumerate(queries):
        if not isinstance(item, dict):
            raise RuntimeError("holdout queries[{}] must be an object".format(index))
        qid = item.get("id")
        query = item.get("query")
        tags = item.get("tags")
        if not isinstance(qid, str) or not qid or qid in baseline_ids or qid in seen_ids:
            raise RuntimeError("holdout query id {!r} is missing/duplicated/conflicts with baseline".format(qid))
        seen_ids.add(qid)
        if not isinstance(query, str) or not query:
            raise RuntimeError("holdout query {!r} must be non-empty".format(qid))
        if query in baseline_queries_text or query in seen_queries:
            raise RuntimeError("holdout query {!r} duplicates baseline or another holdout literal".format(qid))
        seen_queries.add(query)
        if not isinstance(tags, list) or not tags or not all(isinstance(tag, str) for tag in tags):
            raise RuntimeError("holdout query {!r} tags must be a non-empty string list".format(qid))
        for tag in tags:
            tag_counts[tag] = tag_counts.get(tag, 0) + 1
        parsed.append(
            {
                "id": qid,
                "query": query,
                "tags": list(tags),
                "source": item.get("source"),
            }
        )
    required = value.get("required_coverage_tags")
    if not isinstance(required, list) or not required:
        raise RuntimeError("holdout required_coverage_tags missing")
    missing = [tag for tag in required if tag_counts.get(tag, 0) == 0]
    if missing:
        raise RuntimeError("holdout query file lacks required coverage tags: {}".format(missing))
    return {
        "path": str(path.resolve()),
        "sha256": hashlib.sha256(raw.encode("utf-8")).hexdigest(),
        "k": FIXED_K,
        "selection_rule": rule,
        "required_coverage_tags": required,
        "tag_counts": tag_counts,
        "queries": parsed,
    }


def build_trigram_index(symbols):
    """Build deterministic UTF-8 3-byte gram postings over sorted symbols.

    Postings store sorted 0-based ordinals in (name UTF-8 bytes, symbol_id)
    order; repeated grams inside one name are stored once per symbol while
    overlapping grams at different byte positions are all generated.
    """
    ordered = sorted(
        symbols, key=lambda entry: (entry["name"].encode("utf-8"), entry["symbol_id"])
    )
    names_bytes = [entry["name"].encode("utf-8") for entry in ordered]
    postings = {}
    raw_occurrences = 0
    short_symbols_skipped = 0
    duplicates_removed = 0
    for ordinal, name_bytes in enumerate(names_bytes):
        if len(name_bytes) < TRIGRAM_BYTES:
            short_symbols_skipped += 1
            continue
        raw_occurrences += len(name_bytes) - TRIGRAM_BYTES + 1
        for start in range(0, len(name_bytes) - TRIGRAM_BYTES + 1):
            gram = name_bytes[start : start + TRIGRAM_BYTES]
            postings_list = postings.get(gram)
            if postings_list is None:
                postings[gram] = [ordinal]
            elif postings_list[-1] == ordinal:
                duplicates_removed += 1
            else:
                postings_list.append(ordinal)
    lengths = [len(lst) for lst in postings.values()]
    stats = {
        "symbols_total": len(ordered),
        "symbols_skipped_short_than_3_bytes": short_symbols_skipped,
        "symbols_indexed_with_trigrams": len(ordered) - short_symbols_skipped,
        "raw_trigram_occurrences": raw_occurrences,
        "duplicate_occurrences_removed_within_symbol": duplicates_removed,
        "distinct_grams": len(postings),
        "postings_entries": sum(lengths),
        "min_postings_length": min(lengths) if lengths else 0,
        "max_postings_length": max(lengths) if lengths else 0,
        "mean_postings_length": round(sum(lengths) / float(len(lengths)), 4)
        if lengths
        else 0.0,
    }
    return {
        "symbols": ordered,
        "names_bytes": names_bytes,
        "postings": postings,
        "stats": stats,
    }


def append_varint(buffer, value):
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            buffer.append(byte | 0x80)
        else:
            buffer.append(byte)
            return


def serialize_trigram_sidecar(index, path):
    """Write prototype-only sidecar and return byte count + sha256."""
    path = Path(path)
    grams = sorted(index["postings"].keys())
    digest = hashlib.sha256()
    total_bytes = 0
    with open(path, "wb") as handle:
        buffer = bytearray()

        def flush():
            nonlocal total_bytes
            if buffer:
                handle.write(buffer)
                digest.update(buffer)
                total_bytes += len(buffer)
                buffer.clear()

        buffer.extend(SIDECAR_MAGIC)
        append_varint(buffer, len(grams))
        for gram in grams:
            buffer.extend(gram)
            postings_list = index["postings"][gram]
            append_varint(buffer, len(postings_list))
            previous = 0
            for ordinal in postings_list:
                append_varint(buffer, ordinal - previous)
                previous = ordinal
            if len(buffer) >= 1024 * 1024:
                flush()
        flush()
    return {"bytes": total_bytes, "sha256": digest.hexdigest()}


def query_trigram_index(
    index,
    query,
    k=FIXED_K,
    max_postings=MAX_POSTINGS_ENTRIES_ACCESSED,
    max_total_postings_reads=MAX_TOTAL_POSTINGS_READS,
    max_candidates=MAX_CANDIDATE_ROWS_ACCESSED,
):
    query_bytes = query.encode("utf-8")
    if len(query_bytes) < TRIGRAM_BYTES:
        return {
            "outcome": "unsupported",
            "partial_reason": None,
            "entries": [],
            "work": {
                "algorithm": PROTOTYPE_ALGORITHM,
                "trigram_bytes": TRIGRAM_BYTES,
                "k": k,
                "max_postings_entries_accessed": max_postings,
                "max_total_postings_reads": max_total_postings_reads,
                "max_candidate_rows_accessed": max_candidates,
                "query_bytes_len": len(query_bytes),
                "query_trigram_occurrences": 0,
                "distinct_query_trigrams": 0,
                "postings_lists_fetched": 0,
                "missing_trigram_count": 0,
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
            },
        }
    occurrences = len(query_bytes) - TRIGRAM_BYTES + 1
    seen = set()
    grams = []
    for start in range(0, occurrences):
        gram = query_bytes[start : start + TRIGRAM_BYTES]
        if gram not in seen:
            seen.add(gram)
            grams.append(gram)
    postings_lists = []
    missing = 0
    for gram in grams:
        postings_list = index["postings"].get(gram)
        if postings_list is None:
            missing += 1
            postings_lists.append(None)
        else:
            postings_lists.append(postings_list)
    base_work = {
        "algorithm": PROTOTYPE_ALGORITHM,
        "trigram_bytes": TRIGRAM_BYTES,
        "k": k,
        "max_postings_entries_accessed": max_postings,
        "max_total_postings_reads": max_total_postings_reads,
        "max_candidate_rows_accessed": max_candidates,
        "query_bytes_len": len(query_bytes),
        "query_trigram_occurrences": occurrences,
        "distinct_query_trigrams": len(grams),
        "postings_lists_fetched": len(grams),
        "missing_trigram_count": missing,
    }
    if missing:
        base_work.update(
            {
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
        )
        return {"outcome": "complete", "partial_reason": None, "entries": [], "work": base_work}

    driver_position = min(
        range(len(grams)),
        key=lambda position: (len(postings_lists[position]), grams[position]),
    )
    driver_gram = grams[driver_position]
    driver = postings_lists[driver_position]
    other_lists = [
        postings_lists[position]
        for position in range(len(grams))
        if position != driver_position
    ]
    entries = []
    postings_entries_accessed = 0
    total_postings_reads = 0
    membership_probes = 0
    membership_equality_reads = 0
    gram_membership_checks = 0
    candidate_rows_accessed = 0
    matches_seen = 0
    truncated = False
    partial_reason = None
    cursor = 0

    def membership_contains(ordered_list, ordinal):
        """Count every postings element read: probes and final equality confirm."""
        nonlocal total_postings_reads, membership_probes, membership_equality_reads
        low = 0
        high = len(ordered_list)
        while low < high:
            if total_postings_reads >= max_total_postings_reads:
                return None
            middle = (low + high) // 2
            value = ordered_list[middle]
            total_postings_reads += 1
            membership_probes += 1
            if value < ordinal:
                low = middle + 1
            else:
                high = middle
        if low < len(ordered_list):
            if total_postings_reads >= max_total_postings_reads:
                return None
            value = ordered_list[low]
            total_postings_reads += 1
            membership_equality_reads += 1
            return value == ordinal
        return False

    while cursor < len(driver):
        if (
            postings_entries_accessed >= max_postings
            or total_postings_reads >= max_total_postings_reads
        ):
            partial_reason = "postings_budget_exhausted"
            break
        ordinal = driver[cursor]
        cursor += 1
        postings_entries_accessed += 1
        total_postings_reads += 1
        all_present = True
        for other in other_lists:
            if total_postings_reads >= max_total_postings_reads:
                partial_reason = "postings_budget_exhausted"
                break
            gram_membership_checks += 1
            present = membership_contains(other, ordinal)
            if present is None:
                partial_reason = "postings_budget_exhausted"
                break
            if not present:
                all_present = False
                break
        if partial_reason is not None:
            break
        if not all_present:
            continue
        if candidate_rows_accessed >= max_candidates:
            partial_reason = "candidate_budget_exhausted"
            break
        candidate_rows_accessed += 1
        if query_bytes in index["names_bytes"][ordinal]:
            matches_seen += 1
            if len(entries) == k:
                truncated = True
                break
            entries.append(RECALL.public_identity(index["symbols"][ordinal]))

    if truncated:
        outcome = "truncated"
    elif partial_reason is not None:
        outcome = "partial"
    else:
        outcome = "complete"
    base_work.update(
        {
            "postings_entries_accessed": postings_entries_accessed,
            "total_postings_reads": total_postings_reads,
            "postings_membership_probes": membership_probes,
            "postings_membership_equality_reads": membership_equality_reads,
            "gram_membership_checks": gram_membership_checks,
            "candidate_rows_accessed": candidate_rows_accessed,
            "exact_matches_seen": matches_seen,
            "entries_returned": len(entries),
            "driver_gram_hex": driver_gram.hex(),
            "driver_postings_length": len(driver),
        }
    )
    return {
        "outcome": outcome,
        "partial_reason": partial_reason,
        "entries": entries,
        "work": base_work,
    }


def validate_prototype_result(
    actual,
    oracle,
    query,
    k=FIXED_K,
    max_postings=MAX_POSTINGS_ENTRIES_ACCESSED,
    max_candidates=MAX_CANDIDATE_ROWS_ACCESSED,
    max_total_postings_reads=MAX_TOTAL_POSTINGS_READS,
):
    issues = []
    query_bytes = query.encode("utf-8")
    outcome = actual.get("outcome")
    partial_reason = actual.get("partial_reason")
    entries = actual.get("entries")
    work = actual.get("work") or {}
    if outcome not in VALID_PROTO_OUTCOMES:
        issues.append("unsupported prototype outcome {!r}".format(outcome))
    if not isinstance(entries, list):
        issues.append("prototype entries is not a list")
        entries = []
    clean_entries = []
    for index, entry in enumerate(entries):
        if not isinstance(entry, dict):
            issues.append("prototype entries[{}] is not an object".format(index))
            continue
        try:
            clean_entries.append(RECALL.public_identity(entry))
        except (KeyError, TypeError, ValueError):
            issues.append("prototype entries[{}] missing identity fields".format(index))
    if len(query_bytes) < TRIGRAM_BYTES:
        if outcome != "unsupported":
            issues.append(
                "query has {} UTF-8 bytes (<3) and must be unsupported, got {!r}".format(
                    len(query_bytes), outcome
                )
            )
        if clean_entries:
            issues.append("unsupported query must not return entries")
        if partial_reason is not None:
            issues.append("unsupported query must not carry partial_reason")
        if work.get("max_total_postings_reads") != max_total_postings_reads:
            issues.append("prototype work.max_total_postings_reads budget mismatch")
        for field in (
            "postings_entries_accessed",
            "total_postings_reads",
            "postings_membership_probes",
            "postings_membership_equality_reads",
            "candidate_rows_accessed",
            "gram_membership_checks",
            "exact_matches_seen",
            "entries_returned",
        ):
            if work.get(field) != 0:
                issues.append("unsupported query work.{} must be 0".format(field))
        return {
            "consistent": len(issues) == 0,
            "issues": issues,
            "supported": False,
            "outcome": outcome,
            "expected_outcome": "unsupported",
            "partial": False,
            "unsupported": True,
        }

    if outcome == "unsupported":
        issues.append("query has {} UTF-8 bytes (>=3) and cannot be unsupported".format(len(query_bytes)))
    if len(clean_entries) > k:
        issues.append("prototype returned {} entries > K {}".format(len(clean_entries), k))
    oracle_top_k = oracle["top_k"]
    prefix_expected = oracle_top_k[: len(clean_entries)]
    prefix_matches = clean_entries == prefix_expected
    if not prefix_matches:
        issues.append(
            "prototype entries/order do not equal oracle Top-K prefix (actual_ids={!r}, oracle_prefix_ids={!r})".format(
                [entry["symbol_id"] for entry in clean_entries],
                [entry["symbol_id"] for entry in prefix_expected],
            )
        )
    if len(clean_entries) > len(oracle_top_k):
        issues.append("prototype returned more entries than oracle Top-K count")
    if oracle["total_matches"] < len(clean_entries):
        issues.append("oracle total matches smaller than prototype entries")

    if work.get("algorithm") != PROTOTYPE_ALGORITHM:
        issues.append("prototype work.algorithm mismatch")
    if work.get("query_bytes_len") != len(query_bytes):
        issues.append("prototype work.query_bytes_len mismatch")
    if work.get("trigram_bytes") != TRIGRAM_BYTES or work.get("k") != k:
        issues.append("prototype work trigram_bytes/k mismatch")
    if work.get("max_postings_entries_accessed") != max_postings:
        issues.append("prototype work max_postings budget mismatch")
    if work.get("max_total_postings_reads") != max_total_postings_reads:
        issues.append("prototype work max_total_postings_reads budget mismatch")
    if work.get("max_candidate_rows_accessed") != max_candidates:
        issues.append("prototype work max_candidates budget mismatch")
    if work.get("entries_returned") != len(clean_entries):
        issues.append("prototype work.entries_returned != len(entries)")
    for field in (
        "postings_lists_fetched",
        "postings_entries_accessed",
        "total_postings_reads",
        "postings_membership_probes",
        "postings_membership_equality_reads",
        "gram_membership_checks",
        "candidate_rows_accessed",
        "exact_matches_seen",
    ):
        value = work.get(field)
        if not isinstance(value, int) or value < 0:
            issues.append("prototype work.{} invalid".format(field))
    postings_accessed = work.get("postings_entries_accessed")
    total_reads = work.get("total_postings_reads")
    membership_probes = work.get("postings_membership_probes")
    membership_equality_reads = work.get("postings_membership_equality_reads")
    candidates_accessed = work.get("candidate_rows_accessed")
    if isinstance(postings_accessed, int) and postings_accessed > max_postings:
        issues.append("postings_entries_accessed {} > budget {}".format(postings_accessed, max_postings))
    if isinstance(total_reads, int) and total_reads > max_total_postings_reads:
        issues.append(
            "total_postings_reads {} > budget {}".format(
                total_reads, max_total_postings_reads
            )
        )
    if (
        isinstance(postings_accessed, int)
        and isinstance(total_reads, int)
        and isinstance(membership_probes, int)
        and isinstance(membership_equality_reads, int)
        and total_reads
        != postings_accessed + membership_probes + membership_equality_reads
    ):
        issues.append(
            "total_postings_reads != postings_entries_accessed + membership probes + equality reads"
        )
    if isinstance(candidates_accessed, int) and candidates_accessed > max_candidates:
        issues.append("candidate_rows_accessed {} > budget {}".format(candidates_accessed, max_candidates))
    driver_length = work.get("driver_postings_length")
    if outcome in ("complete", "truncated", "partial") and isinstance(driver_length, int):
        if postings_accessed > driver_length:
            issues.append("postings_entries_accessed > driver_postings_length")

    if outcome == "complete":
        if partial_reason is not None:
            issues.append("complete outcome must not have partial_reason")
        if oracle["total_matches"] != len(clean_entries):
            issues.append(
                "complete outcome misses oracle matches (entries={}, oracle_total={})".format(
                    len(clean_entries), oracle["total_matches"]
                )
            )
        if work.get("exact_matches_seen") != len(clean_entries):
            issues.append("complete exact_matches_seen mismatch")
        if isinstance(driver_length, int) and postings_accessed != driver_length:
            issues.append("complete outcome must consume all driver postings")
    elif outcome == "truncated":
        if partial_reason is not None:
            issues.append("truncated outcome must not have partial_reason")
        if len(clean_entries) != k:
            issues.append("truncated must return K={} entries, got {}".format(k, len(clean_entries)))
        if oracle["total_matches"] < k + 1:
            issues.append("truncated requires oracle total >= K+1")
        if work.get("exact_matches_seen") != k + 1:
            issues.append("truncated exact_matches_seen must be K+1")
    elif outcome == "partial":
        if partial_reason not in PARTIAL_REASONS:
            issues.append("partial outcome has invalid partial_reason {!r}".format(partial_reason))
        if work.get("exact_matches_seen") != len(clean_entries):
            issues.append("partial exact_matches_seen must equal entries")
        if partial_reason == "postings_budget_exhausted":
            driver_budget_hit = postings_accessed == max_postings
            total_budget_hit = total_reads == max_total_postings_reads
            if not (driver_budget_hit or total_budget_hit):
                issues.append(
                    "postings partial requires driver or total postings read budget reached"
                )
            if driver_budget_hit and not total_budget_hit:
                if not isinstance(driver_length, int) or postings_accessed >= driver_length:
                    issues.append("driver-budget postings partial requires remaining driver postings")
        if partial_reason == "candidate_budget_exhausted":
            if candidates_accessed != max_candidates:
                issues.append("candidate partial requires candidate_rows_accessed == budget")

    return {
        "consistent": len(issues) == 0,
        "issues": issues,
        "supported": True,
        "outcome": outcome,
        "expected_outcome": None,
        "partial": outcome == "partial",
        "unsupported": False,
        "entries_match_oracle_prefix": prefix_matches,
    }


def prototype_query_entry(actual, oracle, baseline_actual, query):
    oracle_top_k = oracle["top_k"]
    oracle_top_keys = {RECALL.identity_key(entry): entry for entry in oracle_top_k}
    baseline_entries = baseline_actual["entries"]
    prototype_entries = actual["entries"]
    baseline_key_set = {RECALL.identity_key(entry) for entry in baseline_entries}
    prototype_key_set = {RECALL.identity_key(entry) for entry in prototype_entries}
    baseline_recovered = len([key for key in oracle_top_keys if key in baseline_key_set])
    prototype_recovered = len([key for key in oracle_top_keys if key in prototype_key_set])
    baseline_missed_keys = [key for key in oracle_top_keys if key not in baseline_key_set]
    baseline_missed_symbol_ids = [oracle_top_keys[key]["symbol_id"] for key in baseline_missed_keys]
    prototype_recovered_from_missed_keys = [
        key for key in baseline_missed_keys if key in prototype_key_set
    ]
    recovered_from_baseline_miss_count = len(prototype_recovered_from_missed_keys)
    prototype_missed_symbol_ids = [
        oracle_top_keys[key]["symbol_id"]
        for key in oracle_top_keys
        if key not in prototype_key_set
    ]
    prototype_supported = bool(actual["validation"]["supported"])
    prototype_partial_empty = (
        actual["outcome"] == "partial" and len(prototype_entries) == 0
    )
    baseline_partial_empty = (
        baseline_actual["outcome"] == "budget_exhausted" and len(baseline_entries) == 0
    )
    return {
        "oracle": oracle,
        "baseline_108": {
            "outcome": baseline_actual["outcome"],
            "entries": baseline_entries,
            "work": baseline_actual["work"],
            "elapsed_ms": baseline_actual["elapsed_ms"],
            "recovered_oracle_top_k_count": baseline_recovered,
            "missed_oracle_top_k_count": len(oracle_top_k) - baseline_recovered,
            "missed_oracle_top_k_symbol_ids": [
                oracle_top_keys[key]["symbol_id"]
                for key in oracle_top_keys
                if key not in baseline_key_set
            ],
            "partial_empty": baseline_partial_empty,
            "partial_empty_with_oracle_matches": baseline_partial_empty
            and oracle["total_matches"] > 0,
            "validation": baseline_actual["validation"],
        },
        "prototype": {
            "outcome": actual["outcome"],
            "partial_reason": actual["partial_reason"],
            "entries": prototype_entries,
            "work": actual["work"],
            "elapsed_ms": actual["elapsed_ms"],
            "supported": prototype_supported,
            "recovered_oracle_top_k_count": prototype_recovered,
            "missed_oracle_top_k_count": len(oracle_top_k) - prototype_recovered,
            "missed_oracle_top_k_symbol_ids": prototype_missed_symbol_ids,
            "recovered_from_baseline_miss_count": recovered_from_baseline_miss_count,
            "recovered_from_baseline_miss_symbol_ids": [
                oracle_top_keys[key]["symbol_id"]
                for key in prototype_recovered_from_missed_keys
            ],
            "partial_empty": prototype_partial_empty,
            "partial_empty_with_oracle_matches": prototype_partial_empty
            and oracle["total_matches"] > 0,
            "validation": actual["validation"],
        },
        "comparison": {
            "oracle_top_k_count": len(oracle_top_k),
            "baseline_recovered_top_k_count": baseline_recovered,
            "prototype_recovered_top_k_count": prototype_recovered,
            "recovered_from_baseline_miss_count": recovered_from_baseline_miss_count,
            "producer_over_baseline_recovered_gain": prototype_recovered - baseline_recovered,
            "prototype_recovers_all_oracle_top_k": prototype_supported
            and prototype_recovered == len(oracle_top_k),
            "baseline_missed_top_k_count": len(oracle_top_k) - baseline_recovered,
            "prototype_missed_top_k_count": len(oracle_top_k) - prototype_recovered,
        },
    }


def subset_summary(items):
    oracle_top_k_total = sum(item["comparison"]["oracle_top_k_count"] for item in items)
    baseline_recovered_total = sum(
        item["comparison"]["baseline_recovered_top_k_count"] for item in items
    )
    prototype_recovered_total = sum(
        item["comparison"]["prototype_recovered_top_k_count"] for item in items
    )
    recovered_from_baseline_miss_total = sum(
        item["comparison"]["recovered_from_baseline_miss_count"] for item in items
    )
    supported_items = [item for item in items if item["prototype"]["supported"]]
    unsupported_items = [item for item in items if not item["prototype"]["supported"]]
    supported_oracle_top_k_total = sum(
        item["comparison"]["oracle_top_k_count"] for item in supported_items
    )
    supported_baseline_recovered_total = sum(
        item["comparison"]["baseline_recovered_top_k_count"] for item in supported_items
    )
    supported_prototype_recovered_total = sum(
        item["comparison"]["prototype_recovered_top_k_count"] for item in supported_items
    )
    unsupported_oracle_top_k_total = sum(
        item["comparison"]["oracle_top_k_count"] for item in unsupported_items
    )
    baseline_outcomes = {}
    prototype_outcomes = {}
    prototype_partial_reasons = {}
    unsupported_ids = []
    unsupported_with_oracle_matches = []
    prototype_partial_empty = []
    prototype_partial_empty_with_matches = []
    baseline_partial_empty = []
    baseline_partial_empty_with_matches = []
    fully_recovered = []
    baseline_misses_recovered_queries = []
    for item in items:
        baseline_outcome = item["baseline_108"]["outcome"]
        prototype_outcome = item["prototype"]["outcome"]
        baseline_outcomes[baseline_outcome] = baseline_outcomes.get(baseline_outcome, 0) + 1
        prototype_outcomes[prototype_outcome] = prototype_outcomes.get(prototype_outcome, 0) + 1
        if prototype_outcome == "partial":
            reason = item["prototype"]["partial_reason"]
            prototype_partial_reasons[reason] = prototype_partial_reasons.get(reason, 0) + 1
        if prototype_outcome == "unsupported":
            unsupported_ids.append(item["id"])
            if item["oracle"]["total_matches"] > 0:
                unsupported_with_oracle_matches.append(item["id"])
        if item["prototype"]["partial_empty"]:
            prototype_partial_empty.append(item["id"])
            if item["prototype"]["partial_empty_with_oracle_matches"]:
                prototype_partial_empty_with_matches.append(item["id"])
        if item["baseline_108"]["partial_empty"]:
            baseline_partial_empty.append(item["id"])
            if item["baseline_108"]["partial_empty_with_oracle_matches"]:
                baseline_partial_empty_with_matches.append(item["id"])
        if item["comparison"]["prototype_recovers_all_oracle_top_k"]:
            fully_recovered.append(item["id"])
        if item["comparison"]["recovered_from_baseline_miss_count"] > 0:
            baseline_misses_recovered_queries.append(item["id"])
    fraction = None
    if prototype_partial_empty:
        fraction = len(prototype_partial_empty_with_matches) / float(
            len(prototype_partial_empty)
        )
    prototype_work = [item["prototype"]["work"] for item in items]
    baseline_work = [item["baseline_108"]["work"] for item in items]
    return {
        "query_count": len(items),
        "supported_query_count": sum(1 for item in items if item["prototype"]["supported"]),
        "unsupported_count": len(unsupported_ids),
        "unsupported_query_ids": unsupported_ids,
        "unsupported_with_oracle_matches_count": len(unsupported_with_oracle_matches),
        "unsupported_with_oracle_matches_query_ids": unsupported_with_oracle_matches,
        "oracle_top_k_identities_total": oracle_top_k_total,
        "supported_oracle_top_k_identities_total": supported_oracle_top_k_total,
        "unsupported_oracle_top_k_identities_total": unsupported_oracle_top_k_total,
        "baseline_108_recovered_top_k_total": baseline_recovered_total,
        "baseline_108_missed_top_k_total": oracle_top_k_total - baseline_recovered_total,
        "baseline_108_supported_recovered_top_k_total": supported_baseline_recovered_total,
        "baseline_108_supported_missed_top_k_total": supported_oracle_top_k_total
        - supported_baseline_recovered_total,
        "prototype_recovered_top_k_total": prototype_recovered_total,
        "prototype_missed_top_k_total": oracle_top_k_total - prototype_recovered_total,
        "prototype_supported_recovered_top_k_total": supported_prototype_recovered_total,
        "prototype_supported_missed_top_k_total": supported_oracle_top_k_total
        - supported_prototype_recovered_total,
        "recovered_from_baseline_miss_total": recovered_from_baseline_miss_total,
        "queries_fully_recovering_oracle_top_k": len(fully_recovered),
        "queries_fully_recovering_oracle_top_k_ids": fully_recovered,
        "queries_recovering_baseline_misses": len(baseline_misses_recovered_queries),
        "queries_recovering_baseline_misses_ids": baseline_misses_recovered_queries,
        "baseline_108_outcome_counts": baseline_outcomes,
        "prototype_outcome_counts": prototype_outcomes,
        "prototype_partial_reason_counts": prototype_partial_reasons,
        "baseline_108_partial_empty_results": len(baseline_partial_empty),
        "baseline_108_partial_empty_with_oracle_matches": len(
            baseline_partial_empty_with_matches
        ),
        "baseline_108_partial_empty_query_ids": baseline_partial_empty,
        "prototype_partial_results": sum(
            1 for item in items if item["prototype"]["outcome"] == "partial"
        ),
        "prototype_partial_empty_results": len(prototype_partial_empty),
        "prototype_partial_empty_with_oracle_matches": len(
            prototype_partial_empty_with_matches
        ),
        "prototype_partial_empty_real_match_fraction": fraction,
        "prototype_partial_empty_query_ids": prototype_partial_empty,
        "prototype_partial_empty_with_oracle_matches_query_ids": (
            prototype_partial_empty_with_matches
        ),
        "work": {
            "postings_entries_accessed": numeric_summary(
                [w["postings_entries_accessed"] for w in prototype_work]
            ),
            "total_postings_reads": numeric_summary(
                [w["total_postings_reads"] for w in prototype_work]
            ),
            "postings_membership_probes": numeric_summary(
                [w["postings_membership_probes"] for w in prototype_work]
            ),
            "postings_membership_equality_reads": numeric_summary(
                [w["postings_membership_equality_reads"] for w in prototype_work]
            ),
            "gram_membership_checks": numeric_summary(
                [w["gram_membership_checks"] for w in prototype_work]
            ),
            "candidate_rows_accessed": numeric_summary(
                [w["candidate_rows_accessed"] for w in prototype_work]
            ),
            "exact_matches_seen": numeric_summary(
                [w["exact_matches_seen"] for w in prototype_work]
            ),
            "entries_returned": numeric_summary(
                [w["entries_returned"] for w in prototype_work]
            ),
            "postings_lists_fetched": numeric_summary(
                [w["postings_lists_fetched"] for w in prototype_work]
            ),
            "distinct_query_trigrams": numeric_summary(
                [w["distinct_query_trigrams"] for w in prototype_work]
            ),
            "baseline_scanned_rows": numeric_summary(
                [w["scanned_rows"] for w in baseline_work]
            ),
            "baseline_sqlite_vm_steps": numeric_summary(
                [w["sqlite_vm_steps"] for w in baseline_work]
            ),
        },
        "latency_ms": {
            "prototype": numeric_summary(
                [item["prototype"]["elapsed_ms"] for item in items]
            ),
            "baseline_108": numeric_summary(
                [item["baseline_108"]["elapsed_ms"] for item in items]
            ),
        },
        "all_prototype_validation_consistent": all(
            item["prototype"]["validation"]["consistent"] for item in items
        ),
        "all_baseline_validation_consistent": all(
            item["baseline_108"]["validation"]["consistent"] for item in items
        ),
    }


def write_json(path, value):
    path.write_text(
        json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )


def main():
    parser = argparse.ArgumentParser(
        description="Offline UTF-8 trigram symbol-name substring prototype (#112)"
    )
    parser.add_argument("--corpus", type=Path, required=True, help="clean pinned XNU checkout")
    parser.add_argument("--index", type=Path, required=True, help="read-only fixed XNU index directory")
    parser.add_argument(
        "--probe",
        default="target/release/examples/symbol_substring_probe",
        help="accepted #108 offline probe binary for baseline comparison",
    )
    parser.add_argument(
        "--baseline-queries",
        type=Path,
        default=Path(__file__).with_name("symbol-substring-recall-queries.json"),
        help="frozen #111 36-query file (members/order must be unchanged)",
    )
    parser.add_argument(
        "--holdout-queries",
        type=Path,
        default=Path(__file__).with_name("symbol-substring-trigram-holdout-queries.json"),
        help="frozen independent holdout query file (>=12 queries)",
    )
    parser.add_argument(
        "--recall-results",
        type=Path,
        default=None,
        help="optional archived #111 results.json to cross-check the 36 baseline answers",
    )
    parser.add_argument("--out", type=Path, required=True, help="fresh output directory")
    args = parser.parse_args()

    out = args.out.resolve()
    if out.exists() and any(out.iterdir()):
        raise SystemExit(
            "output directory exists and is not empty: {}; choose a fresh --out".format(out)
        )
    out.mkdir(parents=True, exist_ok=True)
    probe = Path(args.probe).resolve()
    if not probe.is_file():
        raise SystemExit("probe binary not found: {}".format(probe))
    corpus_info = RECALL.validate_corpus(args.corpus)

    started_at = time.time()
    result = {
        "schema_version": 1,
        "kind": "openxref-symbol-substring-trigram-results",
        "status": "running",
        "failed_reasons": [],
        "boundary": BOUNDARY,
    }
    manifest = {
        "schema_version": 1,
        "kind": "openxref-symbol-substring-trigram-manifest",
        "tool": TOOL,
        "boundary": BOUNDARY,
        "limitations": LIMITATIONS,
    }
    try:
        baseline_info = RECALL.load_query_file(args.baseline_queries)
        if len(baseline_info["queries"]) != EXPECTED_BASELINE_QUERY_COUNT:
            raise RuntimeError("baseline query count changed from #111 36")
        if baseline_info["sha256"] != EXPECTED_BASELINE_QUERY_SHA256:
            raise RuntimeError(
                "baseline query file sha256 changed from #111 ({})".format(
                    baseline_info["sha256"]
                )
            )
        holdout_info = load_holdout_file(args.holdout_queries, baseline_info["queries"])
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

        identity = read_snapshot_identity(args.index)
        snapshot_before = snapshot_fingerprint(identity)
        public_identity = {
            key: value
            for key, value in identity.items()
            if key not in ("db_path", "manifest_path", "current_path")
        }
        env = environ(out)
        manifest["environment"] = env
        manifest["corpus"] = corpus_info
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
                "ids": query_order,
                "order_sha256": combined_order_sha256,
            },
        }
        manifest["index"] = {
            "artifact": public_identity,
            "snapshot_read_only_mode": "read-only SQLite URI + read-only snapshot inspection; sidecar written only under --out",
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

        probe_queries_path = out / "probe-queries.json"
        write_json(
            probe_queries_path,
            {
                "schema_version": 1,
                "kind": "openxref-symbol-substring-trigram-combined-probe-queries",
                "queries": [
                    {"id": item["id"], "query": item["query"]}
                    for item in combined_queries
                ],
            },
        )
        probe_out_path = out / "probe-108.json"
        probe_cmd = [
            str(probe),
            "--index",
            str(identity["index_dir"]),
            "--snapshot",
            identity["generation"],
            "--queries",
            str(probe_queries_path),
            "--limit",
            str(FIXED_K),
            "--out",
            str(probe_out_path),
        ]
        probe_started = time.perf_counter()
        probe_proc = subprocess.run(
            probe_cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=600,
            check=False,
        )
        probe_wall = time.perf_counter() - probe_started
        if probe_proc.returncode != 0 or not probe_out_path.is_file():
            raise RuntimeError(
                "baseline #108 probe failed ({}): {}\n{}".format(
                    probe_proc.returncode, " ".join(probe_cmd), probe_proc.stderr[-2000:]
                )
            )
        probe_data = json.loads(probe_out_path.read_text(encoding="utf-8"))
        if probe_data.get("snapshot_id") != identity["generation"] or probe_data.get("limit") != FIXED_K:
            raise RuntimeError("baseline #108 probe snapshot/limit mismatch")
        probe_items = probe_data.get("queries")
        if not isinstance(probe_items, list) or len(probe_items) != len(combined_queries):
            raise RuntimeError("baseline #108 probe query count mismatch")
        manifest["baseline_108_probe"] = {
            "command": probe_cmd,
            "exit": 0,
            "wall_s": round(probe_wall, 4),
            "output_sha256": RECALL.file_sha256(probe_out_path),
            "tool": probe_data.get("tool") or {},
            "snapshot_id": probe_data["snapshot_id"],
            "limit": probe_data["limit"],
            "query_count": probe_data["query_count"],
        }

        # Read fixed snapshot symbols once for sidecar index build and offline
        # oracle validation. This full read is index build input, not query
        # execution; query_trigram_index never scans this list.
        snapshot_read_started = time.perf_counter()
        symbols = RECALL.read_symbols(identity["db_path"])
        snapshot_read_wall = time.perf_counter() - snapshot_read_started
        rss_after_symbols, hwm_after_symbols = proc_status_kb()

        build_started = time.perf_counter()
        prototype_index = build_trigram_index(symbols)
        index_build_wall = time.perf_counter() - build_started
        rss_after_build, hwm_after_build = proc_status_kb()

        sidecar_path = out / "trigram-index.bin"
        serialize_started = time.perf_counter()
        sidecar_info = serialize_trigram_sidecar(prototype_index, sidecar_path)
        serialize_wall = time.perf_counter() - serialize_started
        rss_after_serialize, hwm_after_serialize = proc_status_kb()

        prototype_raw = []
        prototype_queries_started = time.perf_counter()
        for item in combined_queries:
            query_started = time.perf_counter()
            actual = query_trigram_index(prototype_index, item["query"])
            query_elapsed_ms = round_ms(time.perf_counter() - query_started)
            prototype_raw.append((item, actual, query_elapsed_ms))
        prototype_queries_wall = time.perf_counter() - prototype_queries_started
        rss_after_queries, hwm_after_queries = proc_status_kb()

        # Independent full-scan oracle and validation (offline only).
        oracle_validation_started = time.perf_counter()
        per_query = []
        baseline_validation_failures = []
        prototype_validation_failures = []
        for position, (item, prototype_actual, prototype_elapsed_ms) in enumerate(prototype_raw):
            probe_item = probe_items[position]
            if probe_item.get("id") != item["id"] or probe_item.get("query") != item["query"]:
                raise RuntimeError("baseline probe query order/id/query mismatch at {}".format(item["id"]))
            if probe_item.get("snapshot_id") != identity["generation"]:
                raise RuntimeError("baseline probe snapshot mismatch at {}".format(item["id"]))
            oracle = RECALL.oracle_for_query(symbols, item["query"], FIXED_K)
            baseline_actual = {
                "outcome": probe_item.get("outcome"),
                "limit": probe_item.get("limit"),
                "entries": probe_item.get("entries"),
                "work": probe_item.get("work"),
                "substring": probe_item.get("substring"),
            }
            if baseline_actual["substring"] != item["query"]:
                raise RuntimeError("baseline probe echoed substring mismatch for {}".format(item["id"]))
            baseline_validation = RECALL.validate_query_result(baseline_actual, oracle, FIXED_K)
            if not baseline_validation["consistent"]:
                baseline_validation_failures.append(
                    {"id": item["id"], "issues": baseline_validation["issues"]}
                )
            prototype_validation = validate_prototype_result(
                prototype_actual, oracle, item["query"], FIXED_K
            )
            if not prototype_validation["consistent"]:
                prototype_validation_failures.append(
                    {"id": item["id"], "issues": prototype_validation["issues"]}
                )
            baseline_actual_with_validation = dict(baseline_actual)
            baseline_actual_with_validation["entries"] = baseline_actual["entries"]
            baseline_actual_with_validation["elapsed_ms"] = round(
                float(probe_item.get("elapsed_ns", 0)) / 1_000_000.0, 4
            )
            baseline_actual_with_validation["validation"] = baseline_validation
            prototype_with_validation = {
                "outcome": prototype_actual["outcome"],
                "partial_reason": prototype_actual["partial_reason"],
                "entries": prototype_actual["entries"],
                "work": prototype_actual["work"],
                "elapsed_ms": prototype_elapsed_ms,
                "validation": prototype_validation,
            }
            entry = {
                "id": item["id"],
                "query": item["query"],
                "tags": item["tags"],
                "source": item.get("source"),
                "subset": item["subset"],
            }
            entry.update(
                prototype_query_entry(
                    prototype_with_validation,
                    oracle,
                    baseline_actual_with_validation,
                    item["query"],
                )
            )
            per_query.append(entry)
        oracle_validation_wall = time.perf_counter() - oracle_validation_started
        rss_final, hwm_final = proc_status_kb()
        if hwm_final is None:
            hwm_final = peak_rss_kb_fallback()
        if hwm_final is None:
            hwm_final = hwm_after_queries or rss_final

        archived_comparison = None
        if args.recall_results is not None and args.recall_results.is_file():
            archived = json.loads(args.recall_results.read_text(encoding="utf-8"))
            archived_by_id = {item["id"]: item for item in archived.get("queries", [])}
            mismatches = []
            compared = 0
            for item in per_query:
                if item["subset"] != "baseline_111_36":
                    continue
                archived_item = archived_by_id.get(item["id"])
                if archived_item is None:
                    mismatches.append({"id": item["id"], "reason": "missing in archived #111"})
                    continue
                compared += 1
                archived_actual = archived_item.get("actual") or {}
                baseline = item["baseline_108"]
                if (
                    archived_actual.get("outcome") != baseline["outcome"]
                    or archived_actual.get("top_k") != baseline["entries"]
                    or archived_actual.get("work") != baseline["work"]
                ):
                    mismatches.append({"id": item["id"], "reason": "baseline #108 differs from archived #111"})
            archived_comparison = {
                "path": str(args.recall_results.resolve()),
                "sha256": RECALL.file_sha256(args.recall_results),
                "compared_baseline_queries": compared,
                "all_match": len(mismatches) == 0 and compared == EXPECTED_BASELINE_QUERY_COUNT,
                "mismatches": mismatches,
            }
            if not archived_comparison["all_match"]:
                raise RuntimeError(
                    "baseline #108 results do not match archived #111 results: {}".format(
                        mismatches[:5]
                    )
                )

        snapshot_after = snapshot_fingerprint(identity)
        snapshot_unchanged = snapshot_before == snapshot_after
        manifest["index"]["snapshot_read_only_verified"] = snapshot_unchanged
        result["identity"]["index"]["snapshot_read_only_verified"] = snapshot_unchanged
        if not snapshot_unchanged:
            raise RuntimeError("XNU index snapshot changed during read-only prototype run")

        baseline_items = [item for item in per_query if item["subset"] == "baseline_111_36"]
        holdout_items = [item for item in per_query if item["subset"] == "holdout_16"]
        summary = subset_summary(per_query)
        summary["by_subset"] = {
            "baseline_111_36": subset_summary(baseline_items),
            "holdout_16": subset_summary(holdout_items),
        }

        index_build_info = {
            "algorithm": "UTF-8 overlapping 3-byte grams; postings by sorted ordinal; repeated grams within one symbol deduped",
            "k": FIXED_K,
            "max_postings_entries_accessed": MAX_POSTINGS_ENTRIES_ACCESSED,
            "max_total_postings_reads": MAX_TOTAL_POSTINGS_READS,
            "max_candidate_rows_accessed": MAX_CANDIDATE_ROWS_ACCESSED,
            "query_order": "name UTF-8 bytes ascending, then symbol_id ascending",
            "exact_recheck": "original name UTF-8 bytes literal containment; case-sensitive; no trim/casefold/Unicode normalization; +%_* ordinary",
            "short_query_policy": "queries shorter than 3 UTF-8 bytes are explicitly unsupported, never no-match",
            "bounded_query": "query never materializes all postings or scans all names; driver postings streamed entry-by-entry, other grams checked by explicit binary-search membership; every postings element read (driver entry, binary probe and final equality confirmation) counts against the hard total_postings_reads budget; exact check only for intersection candidates; over-budget mid-candidate returns explicit partial retaining prior ordered entries, not complete/no-result",
            "implementation": TOOL,
            "stats": prototype_index["stats"],
            "timing": {
                "snapshot_read_wall_s": round(snapshot_read_wall, 4),
                "index_build_wall_s": round(index_build_wall, 4),
                "sidecar_serialize_wall_s": round(serialize_wall, 4),
                "prototype_queries_wall_s": round(prototype_queries_wall, 4),
                "probe_108_wall_s": round(probe_wall, 4),
                "oracle_validation_wall_s": round(oracle_validation_wall, 4),
                "total_wall_s": round(time.time() - started_at, 4),
            },
            "memory": {
                "measurement": "Linux /proc/self/status VmRSS/VmHWM in this Python prototype process; includes interpreter and loaded snapshot symbols; peak_final may include offline oracle validation",
                "rss_after_symbols_kb": rss_after_symbols,
                "rss_after_index_build_kb": rss_after_build,
                "rss_after_sidecar_serialize_kb": rss_after_serialize,
                "rss_after_prototype_queries_kb": rss_after_queries,
                "peak_rss_after_prototype_queries_kb": hwm_after_queries,
                "peak_rss_final_kb": hwm_final,
                "peak_rss_source": "VmHWM" if hwm_after_queries is not None else "resource.getrusage(RUSAGE_SELF)",
            },
            "sidecar": {
                "path": str(sidecar_path),
                "relative_path": "trigram-index.bin",
                "format": "prototype-only magic OXTRIG1 + sorted 3-byte grams + varint posting count + delta-varint ordinal postings",
                "bytes": sidecar_info["bytes"],
                "sha256": sidecar_info["sha256"],
                "bytes_per_symbol": round(
                    sidecar_info["bytes"] / float(identity["actual_symbols"]), 4
                ),
                "ratio_to_snapshot_sqlite_bytes": round(
                    sidecar_info["bytes"] / float(identity["sqlite_bytes"]), 6
                ),
            },
        }
        manifest["prototype"] = index_build_info
        result["prototype"] = {
            "name": "python_offline_utf8_trigram_probe",
            "trigram_bytes": TRIGRAM_BYTES,
            "budgets": {
                "k": FIXED_K,
                "max_postings_entries_accessed": MAX_POSTINGS_ENTRIES_ACCESSED,
                "max_total_postings_reads": MAX_TOTAL_POSTINGS_READS,
                "max_candidate_rows_accessed": MAX_CANDIDATE_ROWS_ACCESSED,
            },
            "index_stats": prototype_index["stats"],
            "timing": index_build_info["timing"],
            "memory": index_build_info["memory"],
            "sidecar": index_build_info["sidecar"],
        }
        if archived_comparison is not None:
            manifest["archived_111_cross_check"] = archived_comparison
        manifest["metric_definitions"] = {
            "unsupported": "Query UTF-8 byte length <3; no postings/candidates accessed; not a no-match result.",
            "partial": "Prototype total postings-read, driver postings-entry or candidate budget reached before K+1 match or driver exhaustion; entries are exact-match prefix from sorted order; never complete/no-match.",
            "postings_entries_accessed": "Driver postings entries sequentially read from the candidate index (separate from total reads and exact matches).",
            "total_postings_reads": "Every postings element read: driver sequential reads + binary-search membership probes + final equality confirmation reads; hard-capped by max_total_postings_reads.",
            "postings_membership_probes": "Postings elements read as binary-search midpoint probes when checking other query grams.",
            "postings_membership_equality_reads": "Postings elements read for final equality confirmation after binary search.",
            "gram_membership_checks": "Binary-search membership checks of other distinct query grams in driver candidates.",
            "candidate_rows_accessed": "Candidate rows surviving all-gram membership whose original name bytes were exact-rechecked (separate from postings and matches).",
            "exact_matches_seen": "Exact literal original-name matches observed (includes K+1 lookahead for truncated).",
            "recovered_top_k": "Number of oracle Top-K identities present in returned entries; baseline_108_recovered_top_k_total vs prototype_recovered_top_k_total; recovered_from_baseline_miss_total counts #111 baseline-missed Top-K identities now returned by prototype.",
            "prototype_partial_empty": "Prototype outcome partial with zero entries; still explicit partial, never no-match.",
            "latency": "Per-query Python prototype call elapsed_ms and #108 probe library elapsed_ms; observations only, no SLO threshold.",
        }
        result["summary"] = summary
        result["queries"] = per_query
        result["baseline_108_probe"] = manifest["baseline_108_probe"]
        result["archived_111_cross_check"] = archived_comparison
        result["status"] = "success"
        result["elapsed_total_s"] = round(time.time() - started_at, 4)
        manifest["status"] = "success"
        manifest["created_unix"] = int(started_at)
        manifest["elapsed_wall_s"] = result["elapsed_total_s"]
        if baseline_validation_failures or prototype_validation_failures:
            result["status"] = "failed"
            result["failed_reasons"].append(
                "validation failures: baseline={} prototype={}".format(
                    [item["id"] for item in baseline_validation_failures],
                    [item["id"] for item in prototype_validation_failures],
                )
            )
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
        raise SystemExit("trigram prototype failed: {}".format(error))


if __name__ == "__main__":
    main()
