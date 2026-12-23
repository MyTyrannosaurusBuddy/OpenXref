#!/usr/bin/env python3
"""Offline recall baseline for the accepted #108 symbol-name substring query (#111).

This harness answers one bounded measurement question on a pinned real public
corpus: with the production K=20 and 4096-row single-cursor scan budget
unchanged, which fixed literal queries miss oracle Top-K candidates?

It builds (or reads) an immutable index snapshot, calls the actual #108 library
entry through the offline `symbol_substring_probe` example (never the product
HTTP server), independently scans all `symbols` rows read-only in Python using
UTF-8 byte ordering + literal byte substring matching, validates identity/order/
three-state semantics, and writes structured manifest.json / results.json.

This is an offline baseline only: it does not modify index format, runtime,
API, Web, product defaults, or budget, and it is not an AOSP extrapolation or
SLO gate.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import shutil
import sqlite3
import subprocess
import sys
import time
from pathlib import Path

TOOL = "tools/bench-symbol-substring-recall.py"
PROBE_EXAMPLE = "crates/xref-index/examples/symbol_substring_probe.rs"
SCHEMA_VERSION = 1
FIXED_K = 20
SCAN_BUDGET = 4096
XNU_REPOSITORY = "apple-oss-distributions/xnu"
XNU_CLONE_URL = "https://github.com/apple-oss-distributions/xnu.git"
XNU_COMMIT = "f6217f891ac0bb64f3d375211650a4c1ff8ca1ea"
XNU_REVISION_SUBJECT = "xnu-12377.1.9"
XNU_TRACKED_FILE_COUNT = 5698
XNU_TOTAL_BYTES = 81118870
XNU_CORPUS_DIGEST = "2cff3857b1315618e4b3860e0875e4fba8901a452a943ecd55182c30189b472a"
XNU_DIGEST_ALGORITHM = (
    "sha256 over sorted git-ls-files paths: path_utf8 + NUL + "
    "sha256(file_bytes)_hex + LF"
)
MIN_SYMBOLS = 100000
VALID_OUTCOMES = ("complete", "truncated", "budget_exhausted")
WORK_ALGORITHM = "sqlite_symbols_name_index_substring_cursor"
BOUNDARY = (
    "Fixed public XNU corpus at commit f6217f891ac0bb64f3d375211650a4c1ff8ca1ea "
    "(L1 tree-sitter heuristic index, no SCIP/semantic origin). Results are an "
    "offline single-process recall observation over one fixed 36-query sample at "
    "fixed K=20 and the unchanged #108 4096-row scan budget; they are not an "
    "AOSP/OpenGrok extrapolation, not an accuracy/SLO claim, and not evidence "
    "that large-index substring queries are exhaustive."
)
LIMITATIONS = [
    "One fixed public corpus (XNU at the pinned commit); no AOSP, private corpus or other-repository extrapolation.",
    "One fixed, pre-declared 36-query sample (not a random sample or query population estimate).",
    "L1 heuristic index only; symbol rows include parser-derived identities, not semantic truth.",
    "K=20 and the production 4096-row scan budget were not modified; no full oracle was wired into any service.",
    "Index was built fresh from the clean pinned checkout for measurement; no production index or service was touched.",
    "Per-query timing is a single-process observation (probe library call and index build wall clock); no cache drop and no latency SLO/pass threshold.",
    "Metrics describe oracle Top-K misses and partial-empty outcomes for this sample only; they do not prescribe a candidate-acceleration design.",
]


class HarnessError(Exception):
    pass


def run_checked(cmd, cwd=None, env=None, timeout=120):
    result = subprocess.run(
        [str(part) for part in cmd],
        cwd=cwd,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
        check=False,
    )
    if result.returncode != 0:
        raise HarnessError(
            "command failed ({}): {}\nstdout:\n{}\nstderr:\n{}".format(
                result.returncode,
                " ".join(str(part) for part in cmd),
                result.stdout[-2000:],
                result.stderr[-2000:],
            )
        )
    return result


def file_sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def dir_bytes(path):
    total = 0
    for entry in Path(path).rglob("*"):
        if entry.is_file():
            total += entry.stat().st_size
    return total


def build_info(binary):
    result = run_checked([binary, "build-info"], timeout=30)
    info = {}
    for line in result.stdout.splitlines():
        if ": " in line:
            key, value = line.split(": ", 1)
            info[key] = value
    for key in ("version", "commit", "dirty", "index_format"):
        if key not in info:
            raise HarnessError("build-info missing {!r}: {}".format(key, result.stdout))
    info["binary_sha256"] = file_sha256(binary)
    return info


def read_cpu_model():
    try:
        for line in Path("/proc/cpuinfo").read_text(
            encoding="utf-8", errors="replace"
        ).splitlines():
            if line.lower().startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        return None
    return None


def environ(out, threads):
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
    return {
        "platform": platform.platform(),
        "system": platform.system(),
        "machine": platform.machine(),
        "kernel": platform.release(),
        "cpu_model": read_cpu_model(),
        "cpu_count": os.cpu_count(),
        "ram_total_kb": ram_kb,
        "load_average_start": load,
        "disk_path": str(out),
        "disk_free_bytes": disk.free,
        "disk_total_bytes": disk.total,
        "python": sys.version.split()[0],
        "threads_requested_rayon": threads,
        "os_page_cache_dropped": False,
        "timing_note": "single-process wall/library-call observations; no cache drop, no SLO/pass threshold",
    }


def git_output(corpus, args):
    result = run_checked(["git", "-C", corpus, *args], timeout=120)
    return result.stdout


def validate_corpus(corpus):
    corpus = Path(corpus).resolve()
    if not corpus.is_dir():
        raise HarnessError("corpus directory not found: {}".format(corpus))
    commit = git_output(corpus, ["rev-parse", "HEAD"]).strip()
    if commit != XNU_COMMIT:
        raise HarnessError(
            "corpus commit {} does not match pinned XNU commit {}".format(commit, XNU_COMMIT)
        )
    status = git_output(corpus, ["status", "--porcelain", "--untracked-files=all"])
    if status.strip():
        raise HarnessError(
            "corpus checkout is not clean (dirty/untracked files); refusing to measure:\n{}".format(
                status[:1000]
            )
        )
    listed = git_output(corpus, ["ls-files"]).splitlines()
    paths = sorted(part for part in listed if part)
    if len(paths) != XNU_TRACKED_FILE_COUNT:
        raise HarnessError(
            "corpus tracked file count {} != expected {}".format(
                len(paths), XNU_TRACKED_FILE_COUNT
            )
        )
    digest = hashlib.sha256()
    total_bytes = 0
    for rel in paths:
        data = (corpus / rel).read_bytes()
        total_bytes += len(data)
        digest.update(rel.encode("utf-8"))
        digest.update(b"\0")
        digest.update(hashlib.sha256(data).hexdigest().encode("ascii"))
        digest.update(b"\n")
    if total_bytes != XNU_TOTAL_BYTES:
        raise HarnessError(
            "corpus total bytes {} != expected {}".format(total_bytes, XNU_TOTAL_BYTES)
        )
    if digest.hexdigest() != XNU_CORPUS_DIGEST:
        raise HarnessError(
            "corpus digest {} != expected {} (pinned XNU tree mismatch)".format(
                digest.hexdigest(), XNU_CORPUS_DIGEST
            )
        )
    return {
        "repository": XNU_REPOSITORY,
        "clone_url": XNU_CLONE_URL,
        "commit": commit,
        "revision_subject": XNU_REVISION_SUBJECT,
        "clean": True,
        "tracked_files": len(paths),
        "total_bytes": total_bytes,
        "digest_algorithm": XNU_DIGEST_ALGORITHM,
        "digest_sha256": digest.hexdigest(),
    }


def load_query_file(path):
    path = Path(path)
    raw = path.read_text(encoding="utf-8")
    value = json.loads(raw)
    if value.get("schema_version") != 1:
        raise HarnessError("query file schema_version must be 1")
    if value.get("kind") != "openxref-symbol-substring-recall-queries":
        raise HarnessError("query file kind mismatch")
    corpus = value.get("corpus") or {}
    if corpus.get("commit") != XNU_COMMIT:
        raise HarnessError("query file corpus commit does not match pinned XNU commit")
    if value.get("k") != FIXED_K:
        raise HarnessError("query file k must be {}".format(FIXED_K))
    rule = value.get("selection_rule") or {}
    if not rule.get("frozen_before_108_results"):
        raise HarnessError("query file selection_rule must declare frozen_before_108_results=true")
    queries = value.get("queries")
    if not isinstance(queries, list) or len(queries) < 24:
        raise HarnessError("query file must contain at least 24 fixed queries")
    seen = set()
    parsed = []
    tag_counts = {}
    for index, item in enumerate(queries):
        if not isinstance(item, dict):
            raise HarnessError("queries[{}] must be an object".format(index))
        qid = item.get("id")
        query = item.get("query")
        tags = item.get("tags")
        if not isinstance(qid, str) or not qid or qid in seen:
            raise HarnessError("query id {!r} is missing or duplicated".format(qid))
        seen.add(qid)
        if not isinstance(query, str) or not query:
            raise HarnessError("query {!r} must be non-empty".format(qid))
        if not isinstance(tags, list) or not tags or not all(isinstance(tag, str) for tag in tags):
            raise HarnessError("query {!r} tags must be a non-empty string list".format(qid))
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
        raise HarnessError("query file required_coverage_tags missing")
    missing_tags = [tag for tag in required if tag_counts.get(tag, 0) == 0]
    if missing_tags:
        raise HarnessError("query file lacks required coverage tags: {}".format(missing_tags))
    return {
        "path": str(path.resolve()),
        "sha256": hashlib.sha256(raw.encode("utf-8")).hexdigest(),
        "k": FIXED_K,
        "selection_rule": rule,
        "required_coverage_tags": required,
        "tag_counts": tag_counts,
        "queries": parsed,
    }


def open_readonly(db_path):
    uri = Path(db_path).resolve().as_uri() + "?mode=ro"
    conn = sqlite3.connect(uri, uri=True)
    conn.execute("PRAGMA query_only = ON")
    return conn


def read_symbols(db_path):
    conn = open_readonly(db_path)
    try:
        rows = conn.execute(
            "SELECT id, name, scheme, kind, lang, container FROM symbols"
        ).fetchall()
    finally:
        conn.close()
    symbols = []
    for symbol_id, name, scheme, kind, lang, container in rows:
        symbols.append(
            {
                "symbol_id": int(symbol_id),
                "name": name,
                "scheme": scheme,
                "kind": kind,
                "lang": lang,
                "container": container,
            }
        )
    # Independent oracle ordering: UTF-8 binary name bytes then symbol id.
    symbols.sort(key=lambda entry: (entry["name"].encode("utf-8"), entry["symbol_id"]))
    return symbols


def public_identity(entry):
    return {
        "symbol_id": int(entry["symbol_id"]),
        "name": entry["name"],
        "scheme": entry["scheme"],
        "kind": entry["kind"],
        "lang": entry["lang"],
        "container": entry["container"],
    }


def oracle_for_query(symbols, query, k=FIXED_K):
    query_bytes = query.encode("utf-8")
    total_matches = 0
    matches_within_budget = 0
    k_plus_1_match_ordinal = None
    first_match_ordinal = None
    top_k = []
    position_classes = {"whole": 0, "prefix": 0, "suffix": 0, "middle": 0}
    for ordinal, entry in enumerate(symbols, start=1):
        name_bytes = entry["name"].encode("utf-8")
        start = name_bytes.find(query_bytes)
        if start < 0:
            continue
        total_matches += 1
        if total_matches == k + 1:
            k_plus_1_match_ordinal = ordinal
        if ordinal <= SCAN_BUDGET:
            matches_within_budget += 1
        if first_match_ordinal is None:
            first_match_ordinal = ordinal
        end = start + len(query_bytes)
        is_start = start == 0
        is_end = end == len(name_bytes)
        if is_start and is_end:
            position_classes["whole"] += 1
        elif is_start:
            position_classes["prefix"] += 1
        elif is_end:
            position_classes["suffix"] += 1
        else:
            position_classes["middle"] += 1
        if len(top_k) < k:
            top_k.append(public_identity(entry))
    return {
        "total_symbols": len(symbols),
        "total_matches": total_matches,
        "matches_within_scan_budget": matches_within_budget,
        "k_plus_1_match_ordinal": k_plus_1_match_ordinal,
        "first_match_ordinal": first_match_ordinal,
        "top_k": top_k,
        "position_classes": position_classes,
    }


def validate_declared_tags(query_item, oracle, symbol_count, k=FIXED_K):
    """Verify every claimed coverage tag matches the independent oracle facts."""
    issues = []
    first = oracle["first_match_ordinal"]
    early_bound = symbol_count // 3
    late_bound = (2 * symbol_count) // 3
    total = oracle["total_matches"]
    classes = oracle["position_classes"]
    checks = {
        "no_hit": total == 0,
        "high_frequency": total >= 1000,
        "medium_frequency": 21 <= total <= 999,
        "sparse": 1 <= total <= 20,
        "middle_match": classes["middle"] > 0,
        "end_match": classes["suffix"] > 0,
        "whole_name": True,
        "lex_early": first is not None and first <= early_bound,
        "lex_mid": first is not None and early_bound < first <= late_bound,
        "lex_late": first is not None and first > late_bound,
        "within_budget": first is not None and first <= SCAN_BUDGET,
        "outside_budget": first is not None and first > SCAN_BUDGET,
        "budget_boundary": first in (SCAN_BUDGET, SCAN_BUDGET + 1),
        "k_saturated_within_budget": oracle["matches_within_scan_budget"] >= k + 1,
        "budget_partial_full_k": oracle["matches_within_scan_budget"] == k,
    }
    for tag in query_item.get("tags", []):
        if tag not in checks:
            issues.append("unknown declared tag: {}".format(tag))
        elif not checks[tag]:
            issues.append("declared tag {!r} is not supported by oracle facts".format(tag))
    return issues


def identity_key(entry):
    return (
        int(entry["symbol_id"]),
        entry["name"],
        entry["scheme"],
        entry["kind"],
        entry["lang"],
        entry["container"],
    )


def expected_query_result(oracle, k=FIXED_K):
    """Derive the exact expected #108 answer independently from oracle facts.

    Inputs are the full sorted symbol row count (`total_symbols`), total
    matches, matches inside the first 4096 rows (`matches_within_scan_budget`),
    the ordinal of the (K+1)-th match (`k_plus_1_match_ordinal`) and the first K
    matches (`top_k`). No actual result is consulted.
    """
    total_symbols = oracle.get("total_symbols")
    if not isinstance(total_symbols, int) or total_symbols < 0:
        raise ValueError("oracle.total_symbols is missing or invalid")
    total_matches = oracle["total_matches"]
    top_k = oracle["top_k"]
    k_plus_1 = oracle.get("k_plus_1_match_ordinal")
    matches_within_budget = oracle["matches_within_scan_budget"]
    if k_plus_1 is not None and k_plus_1 <= SCAN_BUDGET and k_plus_1 <= total_symbols:
        return {
            "outcome": "truncated",
            "entries": [public_identity(entry) for entry in top_k[:k]],
            "scanned_rows": k_plus_1,
            "matches_seen": k + 1,
            "reason": "K+1-th oracle match at ordinal {} <= {} triggers immediate truncated stop".format(
                k_plus_1, SCAN_BUDGET
            ),
        }
    if total_symbols < SCAN_BUDGET:
        return {
            "outcome": "complete",
            "entries": [public_identity(entry) for entry in top_k[:total_matches]],
            "scanned_rows": total_symbols,
            "matches_seen": total_matches,
            "reason": "cursor exhausted after {} rows (< {}) without a K+1 match".format(
                total_symbols, SCAN_BUDGET
            ),
        }
    expected_count = min(k, matches_within_budget)
    return {
        "outcome": "budget_exhausted",
        "entries": [public_identity(entry) for entry in top_k[:expected_count]],
        "scanned_rows": SCAN_BUDGET,
        "matches_seen": expected_count,
        "reason": "budget {} reached before a K+1 match; expected min(K={}, matches_within_budget={}) = {} entries".format(
            SCAN_BUDGET, k, matches_within_budget, expected_count
        ),
    }


def validate_query_result(actual, oracle, k=FIXED_K):
    issues = []
    outcome = actual.get("outcome")
    entries = actual.get("entries")
    work = actual.get("work") or {}
    if actual.get("limit") != k:
        issues.append("actual limit {!r} != fixed K {}".format(actual.get("limit"), k))
    if outcome not in VALID_OUTCOMES:
        issues.append("unsupported outcome {!r}".format(outcome))
    if not isinstance(entries, list):
        issues.append("actual entries is not a list")
        entries = []
    clean_entries = []
    for index, entry in enumerate(entries):
        if not isinstance(entry, dict):
            issues.append("actual entries[{}] is not an object".format(index))
            continue
        try:
            clean_entries.append(public_identity(entry))
        except (KeyError, TypeError, ValueError):
            issues.append("actual entries[{}] is missing identity fields".format(index))
    if len(clean_entries) > k:
        issues.append("actual returned {} entries > K {}".format(len(clean_entries), k))

    expected = expected_query_result(oracle, k)
    expected_entries = expected["entries"]
    expected_ids = [entry["symbol_id"] for entry in expected_entries]
    actual_ids = [entry["symbol_id"] for entry in clean_entries]
    top_k = oracle["top_k"]
    expected_identity_keys = [identity_key(entry) for entry in expected_entries]
    actual_identity_keys = [identity_key(entry) for entry in clean_entries]
    actual_identity_set = set(actual_identity_keys)
    in_scope_missed_entries = [
        entry
        for entry in expected_entries
        if identity_key(entry) not in actual_identity_set
    ]

    if outcome != expected["outcome"]:
        issues.append(
            "outcome {!r} != independently expected {!r} ({})".format(
                outcome, expected["outcome"], expected["reason"]
            )
        )
    if clean_entries != expected_entries:
        if (
            len(clean_entries) < len(expected_entries)
            and clean_entries == expected_entries[: len(clean_entries)]
        ):
            issues.append(
                "in-budget recall miss: expected {} entries from the first {} rows but actual returned {} (expected_ids={!r}, actual_ids={!r})".format(
                    len(expected_entries),
                    SCAN_BUDGET,
                    len(clean_entries),
                    expected_ids,
                    actual_ids,
                )
            )
        else:
            issues.append(
                "entries/order mismatch: expected_ids={!r} expected_entries={!r}, actual_ids={!r} actual_entries={!r}".format(
                    expected_ids,
                    expected_entries,
                    actual_ids,
                    clean_entries,
                )
            )
    if len(clean_entries) > len(top_k):
        issues.append("actual returned more entries than oracle Top-K count")
    if oracle["total_matches"] < len(clean_entries):
        issues.append("oracle total matches smaller than actual entries")

    scanned_rows = work.get("scanned_rows")
    matches_seen = work.get("matches_seen")
    entries_returned = work.get("entries_returned")
    cursor_probes = work.get("cursor_probes")
    scan_budget = work.get("scan_budget")
    if work.get("algorithm") != WORK_ALGORITHM:
        issues.append("work.algorithm {!r} != {!r}".format(work.get("algorithm"), WORK_ALGORITHM))
    if scan_budget != SCAN_BUDGET:
        issues.append("work.scan_budget {!r} != {}".format(scan_budget, SCAN_BUDGET))
    if cursor_probes != 1:
        issues.append("work.cursor_probes {!r} != 1".format(cursor_probes))
    if entries_returned != len(clean_entries):
        issues.append(
            "work.entries_returned {!r} != len(entries) {}".format(
                entries_returned, len(clean_entries)
            )
        )
    if not isinstance(scanned_rows, int) or scanned_rows < 0 or scanned_rows > SCAN_BUDGET:
        issues.append("work.scanned_rows {!r} outside 0..{}".format(scanned_rows, SCAN_BUDGET))
    if not isinstance(work.get("sqlite_vm_steps"), int) or work.get("sqlite_vm_steps") < 0:
        issues.append("work.sqlite_vm_steps missing or negative")
    if scanned_rows != expected["scanned_rows"]:
        issues.append(
            "work.scanned_rows {!r} != expected {} ({})".format(
                scanned_rows, expected["scanned_rows"], expected["reason"]
            )
        )
    if matches_seen != expected["matches_seen"]:
        issues.append(
            "work.matches_seen {!r} != expected {} ({})".format(
                matches_seen, expected["matches_seen"], expected["reason"]
            )
        )

    missed_symbol_ids = [
        entry["symbol_id"]
        for entry in top_k
        if identity_key(entry) not in actual_identity_set
    ]
    missed_count = len(
        [
            entry
            for entry in top_k
            if identity_key(entry) in actual_identity_set
        ]
    )
    missed_count = len(top_k) - missed_count
    partial_empty = outcome == "budget_exhausted" and len(clean_entries) == 0
    return {
        "consistent": len(issues) == 0,
        "issues": issues,
        "expected_outcome": expected["outcome"],
        "expected_entries_count": len(expected_entries),
        "expected_scanned_rows": expected["scanned_rows"],
        "expected_matches_seen": expected["matches_seen"],
        "expected_reason": expected["reason"],
        "entries_match_expected": clean_entries == expected_entries,
        "entries_match_oracle_prefix": clean_entries == top_k[: len(clean_entries)],
        "budget_in_scope_missed_count": len(in_scope_missed_entries),
        "budget_in_scope_missed_symbol_ids": [
            entry["symbol_id"] for entry in in_scope_missed_entries
        ],
        "missed_oracle_top_k_count": missed_count,
        "missed_oracle_top_k_symbol_ids": missed_symbol_ids,
        "oracle_matches_beyond_k_page": max(0, oracle["total_matches"] - len(clean_entries)),
        "oracle_matches_beyond_top_k": max(0, oracle["total_matches"] - len(top_k)),
        "partial_empty": partial_empty,
        "partial_empty_with_oracle_matches": partial_empty
        and oracle["total_matches"] > 0,
    }


def stats(values):
    if not values:
        return {"min": None, "max": None, "mean": None, "sum": 0}
    return {
        "min": min(values),
        "max": max(values),
        "mean": round(sum(values) / float(len(values)), 4),
        "sum": sum(values),
    }


def summarize_results(per_query):
    outcomes = {}
    for item in per_query:
        outcome = item["actual"]["outcome"]
        outcomes[outcome] = outcomes.get(outcome, 0) + 1
    partial_empty = [
        item
        for item in per_query
        if item["comparison"]["partial_empty"]
    ]
    partial_empty_with_matches = [
        item
        for item in partial_empty
        if item["comparison"]["partial_empty_with_oracle_matches"]
    ]
    complete_empty = [
        item
        for item in per_query
        if item["actual"]["outcome"] == "complete" and not item["actual"]["top_k"]
    ]
    budget_exhausted = [
        item for item in per_query if item["actual"]["outcome"] == "budget_exhausted"
    ]
    by_tag = {}
    for item in per_query:
        for tag in item["tags"]:
            bucket = by_tag.setdefault(
                tag,
                {
                    "query_count": 0,
                    "outcome_counts": {},
                    "queries_with_missed_oracle_top_k": [],
                    "queries_with_budget_in_scope_misses": [],
                    "partial_empty_queries": [],
                },
            )
            bucket["query_count"] += 1
            outcome = item["actual"]["outcome"]
            bucket["outcome_counts"][outcome] = bucket["outcome_counts"].get(outcome, 0) + 1
            if item["comparison"]["missed_oracle_top_k_count"] > 0:
                bucket["queries_with_missed_oracle_top_k"].append(item["id"])
            if item["comparison"]["budget_in_scope_missed_count"] > 0:
                bucket["queries_with_budget_in_scope_misses"].append(item["id"])
            if item["comparison"]["partial_empty"]:
                bucket["partial_empty_queries"].append(item["id"])
    fraction = None
    if partial_empty:
        fraction = len(partial_empty_with_matches) / float(len(partial_empty))
    return {
        "query_count": len(per_query),
        "k": FIXED_K,
        "outcome_counts": outcomes,
        "complete_empty_results": len(complete_empty),
        "complete_empty_no_match": sum(
            1
            for item in complete_empty
            if item["oracle"]["total_matches"] == 0
        ),
        "complete_empty_with_oracle_matches": sum(
            1
            for item in complete_empty
            if item["oracle"]["total_matches"] > 0
        ),
        "truncated_count": outcomes.get("truncated", 0),
        "budget_exhausted_count": len(budget_exhausted),
        "budget_exhausted_with_entries": sum(
            1 for item in budget_exhausted if item["actual"]["top_k"]
        ),
        "budget_exhausted_empty": sum(
            1 for item in budget_exhausted if not item["actual"]["top_k"]
        ),
        "partial_empty_results": len(partial_empty),
        "partial_empty_with_oracle_matches": len(partial_empty_with_matches),
        "partial_empty_real_match_fraction": fraction,
        "partial_empty_real_match_query_ids": [
            item["id"] for item in partial_empty_with_matches
        ],
        "queries_with_missed_oracle_top_k": sum(
            1
            for item in per_query
            if item["comparison"]["missed_oracle_top_k_count"] > 0
        ),
        "missed_oracle_top_k_total": sum(
            item["comparison"]["missed_oracle_top_k_count"] for item in per_query
        ),
        "queries_with_budget_in_scope_misses": [
            item["id"]
            for item in per_query
            if item["comparison"]["budget_in_scope_missed_count"] > 0
        ],
        "budget_in_scope_missed_total": sum(
            item["comparison"]["budget_in_scope_missed_count"] for item in per_query
        ),
        "oracle_matches_beyond_k_page_total": sum(
            item["comparison"]["oracle_matches_beyond_k_page"] for item in per_query
        ),
        "oracle_matches_beyond_top_k_total": sum(
            item["comparison"]["oracle_matches_beyond_top_k"] for item in per_query
        ),
        "oracle_total_matches_sum": sum(
            item["oracle"]["total_matches"] for item in per_query
        ),
        "actual_top_k_entries_total": sum(
            len(item["actual"]["top_k"]) for item in per_query
        ),
        "scanned_rows": stats(
            [item["actual"]["work"]["scanned_rows"] for item in per_query]
        ),
        "sqlite_vm_steps": stats(
            [item["actual"]["work"]["sqlite_vm_steps"] for item in per_query]
        ),
        "probe_elapsed_ms": stats(
            [item["actual"]["elapsed_ms"] for item in per_query]
        ),
        "all_validation_consistent": all(
            item["comparison"]["consistent"] for item in per_query
        ),
        "by_tag": by_tag,
    }


def read_index_identity(index_dir, binary_info, require_symbols=True):
    index_dir = Path(index_dir).resolve()
    current_path = index_dir / "CURRENT"
    if not current_path.is_file():
        raise HarnessError("index CURRENT missing: {}".format(current_path))
    generation = current_path.read_text(encoding="utf-8").strip()
    if not generation:
        raise HarnessError("index CURRENT is empty")
    generation_dir = index_dir / "generations" / generation
    manifest_path = generation_dir / "manifest.json"
    db_path = generation_dir / "index.sqlite"
    if not manifest_path.is_file() or not db_path.is_file():
        raise HarnessError("index generation artifacts missing for {}".format(generation))
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    builder = manifest.get("builder") or {}
    for key in ("commit", "dirty", "index_format"):
        if str(builder.get(key)) != str(binary_info.get(key)):
            raise HarnessError(
                "index builder {}={!r} does not match binary build-info {!r}".format(
                    key, builder.get(key), binary_info.get(key)
                )
            )
    conn = open_readonly(db_path)
    try:
        actual_symbols = conn.execute("SELECT COUNT(*) FROM symbols").fetchone()[0]
        actual_files = conn.execute("SELECT COUNT(*) FROM files").fetchone()[0]
        try:
            actual_refs = conn.execute("SELECT COUNT(*) FROM refs").fetchone()[0]
        except sqlite3.Error:
            actual_refs = None
    finally:
        conn.close()
    if require_symbols and actual_symbols < MIN_SYMBOLS:
        raise HarnessError(
            "actual symbols {} < required {}".format(actual_symbols, MIN_SYMBOLS)
        )
    if manifest.get("symbols") is not None and manifest.get("symbols") != actual_symbols:
        raise HarnessError(
            "manifest symbols {} != actual SQLite symbols {}".format(
                manifest.get("symbols"), actual_symbols
            )
        )
    return {
        "index_dir": str(index_dir),
        "generation": generation,
        "format": manifest.get("format"),
        "extractor_version": manifest.get("extractor_version"),
        "builder": builder,
        "manifest_sha256": file_sha256(manifest_path),
        "manifest_counts": {
            "files": manifest.get("files"),
            "symbols": manifest.get("symbols"),
            "refs": manifest.get("refs"),
        },
        "sqlite_sha256": file_sha256(db_path),
        "sqlite_bytes": db_path.stat().st_size,
        "sqlite_counts": {
            "files": actual_files,
            "symbols": actual_symbols,
            "refs": actual_refs,
        },
        "actual_symbols": actual_symbols,
        "symbols_ge_100k": actual_symbols >= MIN_SYMBOLS,
        "index_dir_bytes": dir_bytes(index_dir),
        "current": generation,
        "db_path": str(db_path),
        "manifest_path": str(manifest_path),
    }


def write_json(path, value):
    path.write_text(
        json.dumps(value, ensure_ascii=False, indent=2, sort_keys=False) + "\n",
        encoding="utf-8",
    )


def main():
    parser = argparse.ArgumentParser(
        description="Offline fixed-snapshot symbol-name substring recall baseline (#111)"
    )
    parser.add_argument("--corpus", type=Path, required=True, help="clean pinned XNU checkout")
    parser.add_argument("--binary", default="target/release/xref", help="current xref CLI binary")
    parser.add_argument(
        "--probe",
        default="target/release/examples/symbol_substring_probe",
        help="offline symbol_substring_probe example binary",
    )
    parser.add_argument(
        "--queries",
        type=Path,
        default=Path(__file__).with_name("symbol-substring-recall-queries.json"),
        help="fixed query set JSON committed with the baseline",
    )
    parser.add_argument("--out", type=Path, required=True, help="fresh output directory")
    parser.add_argument("--threads", type=int, default=4, help="RAYON_NUM_THREADS for fresh index build")
    parser.add_argument(
        "--index",
        type=Path,
        default=None,
        help="optional existing immutable index directory to read instead of building fresh",
    )
    args = parser.parse_args()

    out = args.out.resolve()
    if out.exists() and any(out.iterdir()):
        raise SystemExit(
            "output directory exists and is not empty: {}; choose a fresh --out".format(out)
        )
    out.mkdir(parents=True, exist_ok=True)
    binary = Path(args.binary).resolve()
    probe = Path(args.probe).resolve()
    if not binary.is_file():
        raise SystemExit("binary not found: {}".format(binary))
    if not probe.is_file():
        raise SystemExit("probe binary not found: {}".format(probe))

    started_at = time.time()
    result = {
        "schema_version": SCHEMA_VERSION,
        "kind": "openxref-symbol-substring-recall-baseline",
        "status": "running",
        "failed_reasons": [],
        "boundary": BOUNDARY,
    }
    manifest = {
        "schema_version": SCHEMA_VERSION,
        "kind": "openxref-symbol-substring-recall-manifest",
        "tool": TOOL,
        "probe_example": PROBE_EXAMPLE,
        "boundary": BOUNDARY,
        "limitations": LIMITATIONS,
    }
    try:
        binary_info = build_info(binary)
        query_info = load_query_file(args.queries)
        corpus_info = validate_corpus(args.corpus)
        env = environ(out, args.threads)
        manifest["tool_identity"] = binary_info
        manifest["probe_binary_sha256"] = file_sha256(probe)
        manifest["environment"] = env
        manifest["corpus"] = corpus_info
        manifest["query_set"] = {
            "path": query_info["path"],
            "sha256": query_info["sha256"],
            "k": query_info["k"],
            "query_count": len(query_info["queries"]),
            "required_coverage_tags": query_info["required_coverage_tags"],
            "tag_counts": query_info["tag_counts"],
            "selection_rule": query_info["selection_rule"],
        }

        if args.index is not None:
            index_dir = args.index.resolve()
            index_build = {
                "reused": True,
                "command": None,
                "exit": 0,
                "wall_s": None,
                "note": "existing immutable index supplied via --index; snapshot read read-only",
            }
        else:
            index_dir = out / "index"
            build_cmd = [
                str(binary),
                "index",
                str(args.corpus.resolve()),
                "-o",
                str(index_dir),
                "--json",
            ]
            build_env = dict(os.environ)
            build_env["RAYON_NUM_THREADS"] = str(args.threads)
            build_started = time.perf_counter()
            build_proc = subprocess.run(
                build_cmd,
                env=build_env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=1800,
                check=False,
            )
            build_wall = time.perf_counter() - build_started
            index_build = {
                "reused": False,
                "command": build_cmd,
                "env_RAYON_NUM_THREADS": args.threads,
                "exit": build_proc.returncode,
                "wall_s": round(build_wall, 4),
                "stderr_tail": build_proc.stderr[-1000:],
            }
            if build_proc.returncode != 0:
                raise HarnessError(
                    "fresh index build failed ({}): {}\n{}".format(
                        build_proc.returncode,
                        " ".join(build_cmd),
                        build_proc.stderr[-2000:],
                    )
                )
            try:
                report = json.loads(build_proc.stdout)
            except ValueError as error:
                raise HarnessError("index --json output is not JSON: {}".format(error))
            index_build["report"] = {
                key: report.get(key)
                for key in ("elapsed_ms", "files", "symbols", "refs", "generation", "noop")
            }

        identity = read_index_identity(index_dir, binary_info)
        db_path = Path(identity.pop("db_path"))
        manifest_path = Path(identity.pop("manifest_path"))
        snapshot_before = {
            "current": (Path(index_dir) / "CURRENT").read_bytes(),
            "sqlite_sha256": identity["sqlite_sha256"],
            "manifest_sha256": identity["manifest_sha256"],
        }
        manifest["index"] = {
            "build": index_build,
            "artifact": identity,
            "snapshot_read_only_mode": "immutable read-only SQLite (mode=ro&immutable=1) via the offline #108 reader running the exact accepted query implementation; no WAL/SHM creation, never CURRENT",
        }
        result["identity"] = {
            "tool": binary_info,
            "corpus": corpus_info,
            "query_set_sha256": query_info["sha256"],
            "index": {
                "generation": identity["generation"],
                "format": identity["format"],
                "extractor_version": identity["extractor_version"],
                "manifest_sha256": identity["manifest_sha256"],
                "sqlite_sha256": identity["sqlite_sha256"],
                "sqlite_bytes": identity["sqlite_bytes"],
                "actual_symbols": identity["actual_symbols"],
                "symbols_ge_100k": identity["symbols_ge_100k"],
                "builder": identity["builder"],
            },
        }

        probe_out = out / "probe.json"
        probe_cmd = [
            str(probe),
            "--index",
            str(index_dir),
            "--snapshot",
            identity["generation"],
            "--queries",
            query_info["path"],
            "--limit",
            str(FIXED_K),
            "--out",
            str(probe_out),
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
        if probe_proc.returncode != 0 or not probe_out.is_file():
            raise HarnessError(
                "probe failed ({}): {}\nstdout:\n{}\nstderr:\n{}".format(
                    probe_proc.returncode,
                    " ".join(probe_cmd),
                    probe_proc.stdout[-1000:],
                    probe_proc.stderr[-2000:],
                )
            )
        probe_data = json.loads(probe_out.read_text(encoding="utf-8"))
        if probe_data.get("snapshot_id") != identity["generation"]:
            raise HarnessError("probe snapshot_id mismatch")
        if probe_data.get("limit") != FIXED_K:
            raise HarnessError("probe limit mismatch")
        probe_queries = probe_data.get("queries")
        if not isinstance(probe_queries, list) or len(probe_queries) != len(query_info["queries"]):
            raise HarnessError("probe query count mismatch")
        probe_tool = probe_data.get("tool") or {}
        for key in ("version", "commit", "dirty", "index_format"):
            if str(probe_tool.get(key)) != str(binary_info.get(key)):
                raise HarnessError(
                    "probe tool {}={!r} does not match CLI binary build-info {!r}".format(
                        key, probe_tool.get(key), binary_info.get(key)
                    )
                )
        manifest["probe"] = {
            "command": probe_cmd,
            "exit": probe_proc.returncode,
            "wall_s": round(probe_wall, 4),
            "output_sha256": file_sha256(probe_out),
            "tool": probe_tool,
            "snapshot_id": probe_data["snapshot_id"],
            "limit": probe_data["limit"],
            "query_count": probe_data["query_count"],
        }
        result["probe"] = {
            "command": probe_cmd,
            "wall_s": round(probe_wall, 4),
            "output_sha256": manifest["probe"]["output_sha256"],
            "tool": probe_tool,
        }

        symbols = read_symbols(db_path)
        manifest["oracle"] = {
            "source": "independent offline read-only SELECT id,name,scheme,kind,lang,container FROM symbols",
            "ordering": "UTF-8 name bytes ascending, then symbol_id ascending (Python bytes sort)",
            "matching": "literal UTF-8 byte substring (Python bytes find) on the original name; no normalization/folding",
            "symbols_rows": len(symbols),
            "k": FIXED_K,
            "scan_budget_under_test": SCAN_BUDGET,
            "tag_audit": "every declared query tag is checked against independent oracle facts; unknown or unsupported tags fail the run",
            "not_wired_to_service": True,
        }
        result["oracle"] = manifest["oracle"]

        metric_definitions = {
            "first_match_ordinal": "1-based ordinal of the first oracle match in the full UTF-8 name bytes + symbol_id sorted symbol list; null when total_matches is 0.",
            "matches_within_scan_budget": "Number of oracle matches whose ordinal is <= 4096 (the fixed #108 scan budget); used to distinguish K+1 saturation inside the budget from matches outside it.",
            "k_plus_1_match_ordinal": "1-based ordinal of the (K+1)-th oracle match if it exists; independently determines whether #108 must stop as truncated inside the 4096-row budget.",
            "oracle_top_k": "First K=20 oracle matches in exact UTF-8 bytes name + symbol_id order.",
            "actual_top_k": "Exact #108 entries (identity fields and order) returned by Searcher::symbol_name_substring_top_k(..., Some(20)).",
            "expected_outcome_and_entries": "Independently derived from oracle total_symbols, matches_within_scan_budget, k_plus_1_match_ordinal and top_k: truncated when K+1 match ordinal <= 4096 (entries=Top-K, scanned_rows=that ordinal, matches_seen=K+1); complete when total_symbols < 4096 and no K+1 match before exhaustion (entries=all matches, scanned_rows=total_symbols); otherwise budget_exhausted (entries=Top-K[:min(K, matches_within_scan_budget)], scanned_rows=4096, matches_seen=that count).",
            "budget_in_scope_missed_count": "Number of independently expected entries from the first 4096 rows that are absent from actual_top_k. For a consistent #108 result this MUST be 0; >0 means an in-budget recall bug, not a budget limitation. Empty entries are valid only when matches_within_scan_budget == 0.",
            "missed_oracle_top_k_count": "Number of oracle Top-K identities absent from actual_top_k. On this large-index baseline these are mostly budget-cutoff misses outside the 4096 rows (Top-K identities that the bounded scan could not reach); it is distinct from budget_in_scope_missed_count and never treats budget_exhausted as no-match.",
            "oracle_matches_beyond_k_page": "max(0, oracle_total_matches - len(actual_top_k)): all matches not present in the K-limited page; includes matches outside Top-K that were never eligible for the page.",
            "oracle_matches_beyond_top_k": "max(0, oracle_total_matches - len(oracle_top_k)): matches beyond the first K oracle matches by definition; these are Top-K-outside matches, not budget recall misses.",
            "partial_empty_results": "Queries whose actual outcome is budget_exhausted and actual_top_k is empty.",
            "partial_empty_real_match_fraction": "partial_empty_with_oracle_matches / partial_empty_results; for consistent results these are empty pages with zero matches in the first 4096 rows but real matches beyond the budget; null when partial_empty_results is 0.",
            "scanned_rows": "#108 work.scanned_rows actually read from the single bounded ordered cursor (max 4096); must equal the independently expected scanned count (K+1 ordinal for truncated, total_symbols for complete, 4096 for budget_exhausted).",
            "sqlite_vm_steps": "#108 work.sqlite_vm_steps measured SQLite VmStep count for the one cursor statement.",
            "timing": "elapsed_ms from the probe's library call and wall times are observations only; no SLO or pass/fail threshold uses timing.",
        }
        manifest["metric_definitions"] = metric_definitions
        result["metric_definitions"] = metric_definitions

        per_query = []
        validation_failures = []
        for query_item, probe_item in zip(query_info["queries"], probe_queries):
            qid = query_item["id"]
            query = query_item["query"]
            if probe_item.get("id") != qid or probe_item.get("query") != query:
                raise HarnessError(
                    "probe query order/id/query mismatch for {} (got id={!r}, query={!r})".format(
                        qid, probe_item.get("id"), probe_item.get("query")
                    )
                )
            if probe_item.get("snapshot_id") != identity["generation"]:
                raise HarnessError("probe query {} snapshot mismatch".format(qid))
            oracle = oracle_for_query(symbols, query, FIXED_K)
            actual = {
                "outcome": probe_item.get("outcome"),
                "limit": probe_item.get("limit"),
                "entries": probe_item.get("entries"),
                "work": probe_item.get("work"),
                "snapshot_id": probe_item.get("snapshot_id"),
                "substring": probe_item.get("substring"),
            }
            if actual.get("substring") != query:
                raise HarnessError("probe query {} echoed substring mismatch".format(qid))
            comparison = validate_query_result(actual, oracle, FIXED_K)
            tag_issues = validate_declared_tags(
                query_item, oracle, len(symbols), FIXED_K
            )
            comparison["tag_issues"] = tag_issues
            if not comparison["consistent"] or tag_issues:
                validation_failures.append(
                    {
                        "id": qid,
                        "issues": comparison["issues"] + tag_issues,
                    }
                )
            elapsed_ms = round(float(probe_item.get("elapsed_ns", 0)) / 1_000_000.0, 4)
            per_query.append(
                {
                    "id": qid,
                    "query": query,
                    "tags": query_item["tags"],
                    "source": query_item.get("source"),
                    "oracle": oracle,
                    "actual": {
                        "outcome": actual["outcome"],
                        "limit": actual["limit"],
                        "top_k": actual["entries"],
                        "work": actual["work"],
                        "elapsed_ms": elapsed_ms,
                    },
                    "comparison": comparison,
                }
            )

        snapshot_after = {
            "current": (Path(index_dir) / "CURRENT").read_bytes(),
            "sqlite_sha256": file_sha256(db_path),
            "manifest_sha256": file_sha256(manifest_path),
        }
        snapshot_unchanged = snapshot_before == snapshot_after
        manifest["index"]["snapshot_read_only_verified"] = snapshot_unchanged
        result["identity"]["index"]["snapshot_read_only_verified"] = snapshot_unchanged
        if not snapshot_unchanged:
            raise HarnessError("index snapshot bytes changed during read-only measurement")

        summary = summarize_results(per_query)
        result["summary"] = summary
        result["queries"] = per_query
        if validation_failures:
            result["status"] = "failed"
            result["failed_reasons"] = [
                "oracle/#108 validation failed for {} queries: {}".format(
                    len(validation_failures),
                    [item["id"] for item in validation_failures],
                )
            ]
        else:
            result["status"] = "success"
        result["elapsed_total_s"] = round(time.time() - started_at, 4)
        manifest["status"] = result["status"]
        manifest["created_unix"] = int(started_at)
        manifest["elapsed_wall_s"] = round(time.time() - started_at, 4)

        manifest_path_out = out / "manifest.json"
        results_path_out = out / "results.json"
        write_json(manifest_path_out, manifest)
        write_json(results_path_out, result)
        print("manifest: {}".format(manifest_path_out))
        print("results: {}".format(results_path_out))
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
        raise SystemExit("benchmark failed: {}".format(error))


if __name__ == "__main__":
    main()
