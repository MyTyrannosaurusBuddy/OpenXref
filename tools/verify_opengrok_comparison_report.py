#!/usr/bin/env python3
"""Fail-closed verifier for #162 same-corpus OpenGrok basic search comparison.

Validates the report against the frozen query/truth manifest, pinned public
corpus manifest and pinned toolchain manifest: exact query set, raw git-blob
oracles, per-product normalization/raw-response consistency, request targets
and explicit pins, return-limit/error distinctions, toolchain versions/hashes,
index/timing/aggregate/count/summary consistency and non-equivalence handling.
Mutated reports with missing/extra evidence, wrong corpus/version/pin, forged
counts or inconsistent classifications are rejected with typed JSON errors and
non-zero exit status.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import math
import re
import subprocess
import sys
import urllib.parse
from pathlib import Path
from typing import Any

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
DEFAULT_TASKS = TOOLS / "real-project-opengrok-comparison.tasks.json"
DEFAULT_TOOLCHAIN = TOOLS / "opengrok-basic.toolchain.json"
DEFAULT_CORPUS_MANIFEST = ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"
VERIFY_SCHEMA = "openxref-opengrok-basic-report-verification-v1"
REPORT_SCHEMA = "openxref-opengrok-basic-comparison-benchmark-v1"
TASK_SCHEMA = "openxref-opengrok-basic-comparison-tasks-v1"
TOOLCHAIN_SCHEMA = "openxref-opengrok-basic-toolchain-v1"
EXPECTED_CAPTURE_COMMIT = "773392c76a50a523b939b51487c31bc5a40a4534"
EXPECTED_BASELINE_COMMIT = "8dfdec541ea0c9253ab2827664d664786cb89afd"
EXPECTED_BASELINE_VERSION = "0.1.0"
EXPECTED_INDEX_FORMAT = 22
EXPECTED_REFERENCE_BINARY = {
    "platform": "Windows 11 AMD64",
    "size": 21292544,
    "sha256": "09e920f14b5c82f1e88e3916f7719de6affdc6965220bace27532b0040d5f171",
}
NATIVE_CTAGS_SOURCE = {
    "url": "https://github.com/universal-ctags/ctags/releases/download/v6.2.1/universal-ctags-6.2.1.tar.gz",
    "bytes": 3122094,
    "sha256": "2c63efe9e0e083dc50e6fdd8c5414781cc8873d8c8940cf553c01870ed962f8c",
}
EXPECTED_PRODUCTION_TREE_SHA256 = "78fd97135dbffb2bccd6b3216afa98178b359d4bd3766f9c464244592f843848"
PRODUCTION_TREE_SCOPE = ["crates/", "Cargo.toml", "Cargo.lock"]
EXPECTED_QUERY_IDS = [
    "literal_detach_tasks",
    "literal_sugov_update_single_freq",
    "literal_config_smp_upper",
    "case_variant_config_smp_lower",
    "literal_no_hit",
    "token_boundary_pick_next_task_fair",
    "substring_vs_token_update_load_avg",
    "space_multiterm_static_void_sugov",
    "punctuation_include_return_cap",
    "query_syntax_error_include_linux_sched",
    "exact_filename_fair_c",
    "candidate_filename_pelt",
]


def load_common():
    path = TOOLS / "opengrok_compare_common.py"
    spec = importlib.util.spec_from_file_location("opengrok_compare_common", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


COMMON = load_common()
sha256_text = COMMON.sha256_text
sha256_json = COMMON.sha256_json
sha256_bytes = COMMON.sha256_bytes


class VerifyError(Exception):
    def __init__(self, code: str, message: str, details: Any = None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.details = details


def require(cond: bool, code: str, message: str, details: Any = None) -> None:
    if not cond:
        raise VerifyError(code, message, details)


def require_dict(value: Any, code: str, label: str) -> dict[str, Any]:
    require(isinstance(value, dict), code, f"{label} must be an object", value)
    return value


def require_list(value: Any, code: str, label: str) -> list[Any]:
    require(isinstance(value, list), code, f"{label} must be an array", value)
    return value


def require_int(value: Any, code: str, label: str, minimum: int | None = None) -> int:
    require(isinstance(value, int) and not isinstance(value, bool), code, f"{label} must be an integer", value)
    if minimum is not None:
        require(value >= minimum, code, f"{label} must be >= {minimum}", value)
    return value


def require_number(value: Any, code: str, label: str, minimum: float | None = None) -> float:
    require(isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(float(value)), code, f"{label} must be finite number", value)
    if minimum is not None:
        require(float(value) >= minimum, code, f"{label} must be >= {minimum}", value)
    return float(value)


def require_hex(value: Any, length: int, code: str, label: str) -> str:
    require(isinstance(value, str) and len(value) == length and all(c in "0123456789abcdef" for c in value), code, f"{label} must be {length} lowercase hex", value)
    return value


def require_nonzero_hex(value: Any, length: int, code: str, label: str) -> str:
    value = require_hex(value, length, code, label)
    require(any(c != "0" for c in value), code, f"{label} must not be all zeros", value)
    return value


def approx(a: Any, b: Any, tol: float = 0.01) -> bool:
    return isinstance(a, (int, float)) and not isinstance(a, bool) and isinstance(b, (int, float)) and not isinstance(b, bool) and math.isfinite(float(a)) and math.isfinite(float(b)) and abs(float(a) - float(b)) <= tol


def url_encode_pairs(pairs: list[tuple[str, Any]]) -> str:
    return urllib.parse.urlencode([(k, str(v)) for k, v in pairs], quote_via=urllib.parse.quote)


def validate_line_oracle(oracle: dict[str, Any], label: str) -> None:
    kind = oracle.get("kind")
    require(kind in {"line_occurrences", "line_set"}, "truth_mismatch", f"{label}: invalid line oracle kind", kind)
    require(isinstance(oracle.get("mode"), str) and oracle["mode"], "truth_mismatch", f"{label}: missing oracle mode")
    require(isinstance(oracle.get("semantics"), str) and oracle["semantics"], "truth_mismatch", f"{label}: missing oracle semantics")
    lines = require_list(oracle.get("lines"), "truth_mismatch", f"{label}.lines")
    require(oracle.get("line_count") == len(lines), "truth_mismatch", f"{label}: line_count mismatch")
    require(oracle.get("lines_sha256") == sha256_json(lines), "truth_mismatch", f"{label}: lines_sha256 mismatch")
    expected_keys = sorted((line.get("path"), line.get("line1")) if isinstance(line, dict) else (None, None) for line in lines)
    require(expected_keys == sorted(expected_keys), "truth_mismatch", f"{label}: lines not sorted")
    require(len({(line.get("path"), line.get("line1")) for line in lines if isinstance(line, dict)}) == len(lines), "truth_mismatch", f"{label}: duplicate path/line in lines")
    prev = None
    occurrence_total = 0
    for index, line in enumerate(lines):
        line = require_dict(line, "truth_mismatch", f"{label}.lines[{index}]")
        path = line.get("path")
        line1 = require_int(line.get("line1"), "truth_mismatch", f"{label}.lines[{index}].line1", minimum=1)
        require(isinstance(path, str) and path and not path.startswith("/"), "truth_mismatch", f"{label}.lines[{index}].path invalid")
        require_hex(line.get("line_sha256"), 64, "truth_mismatch", f"{label}.lines[{index}].line_sha256")
        key = (path, line1)
        require(prev is None or prev < key, "truth_mismatch", f"{label}.lines not strictly sorted", {"previous": prev, "current": key})
        prev = key
        if kind == "line_occurrences":
            occs = require_list(line.get("occurrences"), "truth_mismatch", f"{label}.lines[{index}].occurrences")
            require(len(occs) > 0, "truth_mismatch", f"{label}.lines[{index}] has no occurrences")
            prev_occ = None
            for occ_index, occ in enumerate(occs):
                occ = require_dict(occ, "truth_mismatch", f"{label}.lines[{index}].occurrences[{occ_index}]")
                for field in ("start_character", "end_character", "start_byte", "end_byte"):
                    require_int(occ.get(field), "truth_mismatch", f"{label}.lines[{index}].occurrences[{occ_index}].{field}", minimum=0)
                require(occ["start_character"] <= occ["end_character"] and occ["start_byte"] <= occ["end_byte"], "truth_mismatch", f"{label}.lines[{index}] invalid occurrence range")
                occ_key = (occ["start_byte"], occ["start_character"])
                require(prev_occ is None or prev_occ <= occ_key, "truth_mismatch", f"{label}.lines[{index}] occurrences not sorted")
                prev_occ = occ_key
            occurrence_total += len(occs)
        else:
            require("occurrences" not in line, "truth_mismatch", f"{label}.lines[{index}] line_set must not carry occurrences")
    if kind == "line_occurrences":
        require(oracle.get("occurrence_count") == occurrence_total, "truth_mismatch", f"{label}: occurrence_count mismatch")
    else:
        require("occurrence_count" not in oracle, "truth_mismatch", f"{label}: line_set must not carry occurrence_count")


def validate_file_oracle(oracle: dict[str, Any], label: str) -> None:
    require(oracle.get("kind") == "file_paths" and oracle.get("mode") == "file_set", "truth_mismatch", f"{label}: invalid file oracle kind/mode")
    require(isinstance(oracle.get("semantics"), str) and oracle["semantics"], "truth_mismatch", f"{label}: missing semantics")
    entries = require_list(oracle.get("entries"), "truth_mismatch", f"{label}.entries")
    paths = [e["path"] for e in entries]
    require(oracle.get("paths") == paths and paths == sorted(paths), "truth_mismatch", f"{label}: paths mismatch/unsorted")
    require(len(set(paths)) == len(paths), "truth_mismatch", f"{label}: duplicate paths")
    require(oracle.get("entry_count") == len(entries), "truth_mismatch", f"{label}: entry_count mismatch")
    require(oracle.get("entries_sha256") == sha256_json(entries), "truth_mismatch", f"{label}: entries_sha256 mismatch")
    for index, entry in enumerate(entries):
        entry = require_dict(entry, "truth_mismatch", f"{label}.entries[{index}]")
        require(isinstance(entry.get("path"), str) and entry["path"].startswith("kernel/sched/"), "truth_mismatch", f"{label}.entries[{index}].path invalid")
        require(entry.get("basename") == entry["path"].split("/")[-1], "truth_mismatch", f"{label}.entries[{index}].basename mismatch")
        require_int(entry.get("bytes"), "truth_mismatch", f"{label}.entries[{index}].bytes", minimum=1)


def validate_manifest(tasks_doc: dict[str, Any], corpus_manifest: dict[str, Any], toolchain_doc: dict[str, Any]) -> None:
    require(tasks_doc.get("schema") == TASK_SCHEMA, "schema_error", "unexpected queries manifest schema")
    require(toolchain_doc.get("schema") == TOOLCHAIN_SCHEMA, "schema_error", "unexpected toolchain manifest schema")
    profiles = require_dict(toolchain_doc.get("ctags", {}).get("profiles"), "schema_error", "toolchain manifest ctags.profiles")
    require("windows_msys2_reference" in profiles and "posix_native_source" in profiles, "schema_error", "toolchain manifest must define windows_msys2_reference and posix_native_source ctags profiles")
    require(profiles["posix_native_source"].get("source_archive") == NATIVE_CTAGS_SOURCE, "schema_error", "toolchain native ctags source archive pin mismatch")
    require(profiles["posix_native_source"].get("source_attribution") == "observed_native_binary_reference_source_unverified" and profiles["posix_native_source"].get("verified_source_attribution") == "local_source_build_evidence_matched", "schema_error", "toolchain native ctags attribution contract mismatch")
    require(profiles["windows_msys2_reference"].get("executable", {}).get("sha256") == "499bf496bbdb71aed4c37033d57d1c07c388c7e5aa3f5da5b16d0652db9210cd", "schema_error", "toolchain Windows ctags executable pin mismatch")
    xo = require_dict(toolchain_doc.get("openxref"), "schema_error", "toolchain manifest openxref")
    require(xo.get("baseline_commit") == EXPECTED_BASELINE_COMMIT and xo.get("version") == EXPECTED_BASELINE_VERSION and xo.get("index_format") == EXPECTED_INDEX_FORMAT, "schema_error", "toolchain manifest OpenXref baseline pin mismatch")
    require(xo.get("baseline_production_tree_sha256") == EXPECTED_PRODUCTION_TREE_SHA256, "schema_error", "toolchain manifest production tree identity pin mismatch")
    require(xo.get("reference_baseline_binary") == EXPECTED_REFERENCE_BINARY, "schema_error", "toolchain manifest reference baseline binary pin mismatch")
    require(xo.get("fresh_clean_build", {}).get("allowed") is True and xo["fresh_clean_build"].get("production_tree_scope") == PRODUCTION_TREE_SCOPE, "schema_error", "toolchain manifest fresh build binding scope mismatch")
    corpus = require_dict(tasks_doc.get("corpus"), "schema_error", "manifest.corpus")
    require(corpus.get("capture_commit_expected") == EXPECTED_CAPTURE_COMMIT, "corpus_mismatch", "manifest corpus capture_commit_expected mismatch")
    expected_corpus = corpus_manifest["corpus"]
    require(corpus.get("repository") == expected_corpus["repository"] and corpus.get("upstream_url") == "https://github.com/torvalds/linux", "corpus_mismatch", "manifest corpus repository/url mismatch")
    require(corpus.get("commit") == expected_corpus["commit"] and corpus.get("tag") == expected_corpus["tag"], "corpus_mismatch", "manifest corpus commit/tag mismatch")
    require(corpus.get("slice_paths") == [e["path"] for e in expected_corpus["files"]], "corpus_mismatch", "manifest slice paths mismatch")
    require(corpus.get("file_count") == len(expected_corpus["files"]) and corpus.get("total_bytes") == sum(e["bytes"] for e in expected_corpus["files"]), "corpus_mismatch", "manifest file count/bytes mismatch")
    require(corpus.get("digest_sha256") == expected_corpus["digest_sha256"], "corpus_mismatch", "manifest digest mismatch")
    require(corpus.get("source_manifest") == "docs/data/linux-v6.12-sched.manifest.json", "corpus_mismatch", "manifest source_manifest mismatch")
    require(isinstance(corpus.get("truth_method"), str) and "git" in corpus["truth_method"].lower(), "corpus_mismatch", "manifest truth_method must mention git")
    queries = require_list(tasks_doc.get("queries"), "schema_error", "manifest.queries")
    require(len(queries) == 12 and [q.get("id") for q in queries] == EXPECTED_QUERY_IDS, "task_set_mismatch", "query manifest ids/order mismatch")
    require(sum(1 for q in queries if q.get("comparable") is True) == 7, "truth_mismatch", "expected 7 comparable queries")
    for query in queries:
        qid = query["id"]
        require(isinstance(query.get("title"), str) and query["title"], "schema_error", f"{qid}: missing title")
        require(isinstance(query.get("category"), str) and query["category"], "schema_error", f"{qid}: missing category")
        require(query.get("comparison_kind") in {"line_set", "file_set", "none"}, "schema_error", f"{qid}: invalid comparison_kind")
        require(isinstance(query.get("semantic_relation"), str) and query["semantic_relation"], "schema_error", f"{qid}: missing semantic_relation")
        require(isinstance(query.get("comparable"), bool), "schema_error", f"{qid}: comparable must be bool")
        ox = require_dict(query.get("openxref"), "schema_error", f"{qid}.openxref")
        og = require_dict(query.get("opengrok"), "schema_error", f"{qid}.opengrok")
        for label, req in (("openxref", ox), ("opengrok", og)):
            require(isinstance(req.get("endpoint"), str) and req["endpoint"].startswith("/api/v1/"), "schema_error", f"{qid}.{label}: invalid endpoint")
            require(isinstance(req.get("params"), dict) and req["params"], "schema_error", f"{qid}.{label}: missing params")
            require(isinstance(req.get("semantics"), str) and req["semantics"], "schema_error", f"{qid}.{label}: missing semantics")
            require(isinstance(req.get("expected"), dict), "schema_error", f"{qid}.{label}: missing expected")
        truth = require_dict(query.get("truth"), "schema_error", f"{qid}.truth")
        oracles = require_dict(truth.get("oracles"), "schema_error", f"{qid}.truth.oracles")
        require(isinstance(oracles, dict) and len(oracles) > 0, "truth_mismatch", f"{qid}: truth oracles missing")
        for oracle_name, oracle in oracles.items():
            require_dict(oracle, "truth_mismatch", f"{qid}.oracles.{oracle_name}")
            if oracle.get("kind") == "file_paths":
                validate_file_oracle(oracle, f"{qid}.oracles.{oracle_name}")
            else:
                validate_line_oracle(oracle, f"{qid}.oracles.{oracle_name}")
        expected_ox = ox["expected"]
        expected_og = og["expected"]
        require(expected_ox.get("status") == 200, "truth_mismatch", f"{qid}: OpenXref expected status must be 200")
        require(expected_ox.get("oracle") in oracles, "truth_mismatch", f"{qid}: OpenXref expected oracle missing")
        ox_oracle = oracles[expected_ox["oracle"]]
        if query["comparison_kind"] == "file_set":
            require(ox_oracle["kind"] == "file_paths" and expected_ox.get("file_count") == ox_oracle["entry_count"], "truth_mismatch", f"{qid}: OpenXref file expected mismatch")
            require(expected_og.get("oracle") in oracles and oracles[expected_og["oracle"]]["kind"] == "file_paths", "truth_mismatch", f"{qid}: OpenGrok file oracle missing")
            require(expected_og.get("file_count") == expected_og.get("documents_returned") == expected_og.get("result_count") == oracles[expected_og["oracle"]]["entry_count"], "truth_mismatch", f"{qid}: OpenGrok file expected counts mismatch")
        else:
            require(ox_oracle["kind"] == "line_occurrences", "truth_mismatch", f"{qid}: OpenXref expected line occurrence oracle required")
            prefix = expected_ox.get("oracle_prefix_limit")
            expected_hits = ox_oracle["occurrence_count"] if prefix is None else min(prefix, ox_oracle["occurrence_count"])
            require(expected_ox.get("hits_returned") == expected_hits, "truth_mismatch", f"{qid}: OpenXref hits_returned expected mismatch")
            require(expected_ox.get("truncated") is (prefix is not None), "truth_mismatch", f"{qid}: OpenXref truncated expected mismatch")
            require(expected_ox.get("complete") is (prefix is None), "truth_mismatch", f"{qid}: OpenXref complete expected mismatch")
            require(expected_ox.get("next_offset") == (prefix if prefix is not None else None), "truth_mismatch", f"{qid}: OpenXref next_offset expected mismatch")
        if expected_og.get("http_error"):
            require(expected_og.get("status") == 400 and isinstance(expected_og.get("error_kind"), str), "truth_mismatch", f"{qid}: OpenGrok expected error shape mismatch")
            require("oracle" not in expected_og, "truth_mismatch", f"{qid}: error query must not claim result oracle")
        else:
            require(expected_og.get("status") == 200, "truth_mismatch", f"{qid}: OpenGrok expected status mismatch")
            require(expected_og.get("oracle") in oracles, "truth_mismatch", f"{qid}: OpenGrok expected oracle missing")
            og_oracle = oracles[expected_og["oracle"]]
            if query["comparison_kind"] == "line_set":
                require(og_oracle["kind"] in {"line_occurrences", "line_set"}, "truth_mismatch", f"{qid}: OpenGrok line oracle required")
                docs = len({line["path"] for line in og_oracle["lines"]})
                require(expected_og.get("line_hits_returned") == og_oracle["line_count"] and expected_og.get("documents_returned") == docs and expected_og.get("result_count") == docs, "truth_mismatch", f"{qid}: OpenGrok line/doc expected counts mismatch")
                if og_oracle["mode"] == "opengrok_token_multiterm_capped_per_file":
                    require(expected_og.get("oracle_capped_per_file") == 20, "truth_mismatch", f"{qid}: capped oracle marker mismatch")
                else:
                    require("oracle_capped_per_file" not in expected_og, "truth_mismatch", f"{qid}: unexpected cap marker")
        if query["comparable"]:
            require(query["comparison_kind"] in {"line_set", "file_set"}, "truth_mismatch", f"{qid}: comparable query needs line/file kind")
            require(query["semantic_relation"] in {"equivalent_line_set", "equivalent_file_set_on_fixed_corpus"}, "truth_mismatch", f"{qid}: comparable relation mismatch")
        else:
            require(query["comparison_kind"] == "none", "truth_mismatch", f"{qid}: non-comparable query must use comparison_kind none")
            require(query["semantic_relation"].startswith("non_equivalent_"), "truth_mismatch", f"{qid}: non-comparable semantic_relation mismatch")


def expected_target(product: str, query: dict[str, Any], pin: str) -> tuple[str, dict[str, Any]]:
    if product == "openxref":
        params = [("snapshot_id", pin)] + list(query["openxref"]["params"].items())
        return query["openxref"]["endpoint"] + "?" + url_encode_pairs(params), {k: v for k, v in params}
    params = list(query["opengrok"]["params"].items())
    return "/source/api/v1/search?" + url_encode_pairs(params), {k: v for k, v in params}


def validate_raw_and_normalized(product: str, query: dict[str, Any], product_entry: dict[str, Any], pin: str, repeats: int, label: str) -> dict[str, Any]:
    request = require_dict(product_entry.get("request"), "schema_error", f"{label}.request")
    exp_target, exp_params = expected_target(product, query, pin)
    require(request.get("endpoint") == query[product]["endpoint"], "request_mismatch", f"{label}: endpoint mismatch")
    require(request.get("method") == "GET" and request.get("target") == exp_target, "request_mismatch", f"{label}: request target mismatch", {"expected": exp_target, "actual": request.get("target")})
    require(request.get("params") == exp_params, "request_mismatch", f"{label}: request params/pin mismatch", {"expected": exp_params, "actual": request.get("params")})
    raw = require_dict(product_entry.get("raw_response"), "raw_response_invalid", f"{label}.raw_response")
    require(raw.get("repeat") == 0, "raw_response_invalid", f"{label}: raw_response must be from repeat 0")
    body_text = raw.get("body_text")
    require(isinstance(body_text, str), "raw_response_invalid", f"{label}: raw body_text missing")
    body_bytes = body_text.encode("utf-8")
    require(raw.get("body_bytes") == len(body_bytes), "raw_response_invalid", f"{label}: raw body_bytes mismatch")
    require(raw.get("body_sha256") == sha256_bytes(body_bytes), "raw_response_invalid", f"{label}: raw body_sha256 mismatch")
    normalized = require_dict(product_entry.get("normalized"), "schema_error", f"{label}.normalized")
    # Parse the raw response independently and require exact normalized equality.
    if product == "openxref":
        try:
            raw_obj = json.loads(body_text)
        except Exception as exc:
            raise VerifyError("raw_response_invalid", f"{label}: OpenXref raw response not JSON: {exc}")
        reparsed = COMMON.normalize_openxref_files(raw_obj) if query["comparison_kind"] == "file_set" else COMMON.normalize_openxref_search(raw_obj)
    else:
        expected_og = query["opengrok"]["expected"]
        if expected_og.get("http_error"):
            content_type = None
            # content_type is recorded in repeat 0 below; raw parse uses status 400.
            reparsed = COMMON.normalize_opengrok_error(400, body_bytes, None)
            # normalized stored includes content_type from actual repeat; compare after replacing.
            stored_cmp = dict(normalized)
            stored_cmp["content_type"] = None
            require(stored_cmp == reparsed, "evidence_mismatch", f"{label}: OpenGrok normalized error does not match raw response", {"stored": stored_cmp, "reparsed": reparsed})
        else:
            try:
                raw_obj = json.loads(body_text)
            except Exception as exc:
                raise VerifyError("raw_response_invalid", f"{label}: OpenGrok raw response not JSON: {exc}")
            reparsed = COMMON.normalize_opengrok_search(raw_obj, "files" if query["comparison_kind"] == "file_set" else "lines")
            require(normalized == reparsed, "evidence_mismatch", f"{label}: normalized result does not match raw response parsed independently", {"stored_kind": normalized.get("kind"), "reparsed_kind": reparsed.get("kind")})
    if normalized.get("kind") != "http_error":
        require(normalized == reparsed, "evidence_mismatch", f"{label}: normalized result does not match raw response parsed independently", {"stored_kind": normalized.get("kind"), "reparsed_kind": reparsed.get("kind")})
    # Repeats.
    reps = require_list(product_entry.get("repeats"), "task_set_mismatch", f"{label}.repeats")
    require(len(reps) == repeats, "task_set_mismatch", f"{label}: repeats count mismatch", {"expected": repeats, "actual": len(reps)})
    norm_hash = normalized.get("hits_sha256") or normalized.get("lines_sha256") or normalized.get("paths_sha256") or normalized.get("body_sha256")
    latency_samples: list[float] = []
    response_bytes_samples: list[int] = []
    normalized_hashes: list[str] = []
    for index, raw_rep in enumerate(reps):
        rep = require_dict(raw_rep, "schema_error", f"{label}.repeats[{index}]")
        require(rep.get("repeat") == index, "schema_error", f"{label}: repeat index mismatch")
        require(rep.get("request_method") == "GET" and rep.get("request_target") == exp_target, "request_mismatch", f"{label}: repeat target mismatch")
        require(rep.get("request_params") == exp_params, "request_mismatch", f"{label}: repeat params/pin mismatch")
        require(rep.get("request_url_bytes") == len(exp_target.encode("utf-8")) and rep.get("request_body_bytes") == 0, "request_mismatch", f"{label}: repeat request byte count mismatch")
        status = require_int(rep.get("status"), "task_status_mismatch", f"{label}.status", minimum=100)
        expected_status = query[product]["expected"]["status"]
        require(status == expected_status, "task_status_mismatch", f"{label}: repeat HTTP status mismatch", {"expected": expected_status, "actual": status})
        latency = require_number(rep.get("latency_ms"), "timing_mismatch", f"{label}.latency_ms", minimum=0)
        require(latency > 0, "timing_mismatch", f"{label}: latency_ms must be positive")
        rbytes = require_int(rep.get("response_body_bytes"), "bytes_mismatch", f"{label}.response_body_bytes", minimum=1)
        rhash = require_nonzero_hex(rep.get("response_body_sha256"), 64, "bytes_mismatch", f"{label}.response_body_sha256")
        if index == 0:
            require(rbytes == len(body_bytes) and rhash == sha256_bytes(body_bytes), "bytes_mismatch", f"{label}: repeat0 body bytes/hash do not match stored raw response")
            repeat_body_text = body_text
        else:
            repeat_body_text = rep.get("raw_body_text")
            require(isinstance(repeat_body_text, str), "raw_response_invalid", f"{label}: repeat[{index}] missing raw_body_text for verification")
            repeat_bytes = repeat_body_text.encode("utf-8")
            require(len(repeat_bytes) == rbytes and sha256_bytes(repeat_bytes) == rhash, "bytes_mismatch", f"{label}: repeat[{index}] raw_body_text does not match declared bytes/hash")
        if product == "openxref":
            try:
                raw_obj_r = json.loads(repeat_body_text)
            except Exception as exc:
                raise VerifyError("raw_response_invalid", f"{label}: repeat[{index}] OpenXref raw body not JSON: {exc}")
            reparsed_r = COMMON.normalize_openxref_files(raw_obj_r) if query["comparison_kind"] == "file_set" else COMMON.normalize_openxref_search(raw_obj_r)
            require(reparsed_r == normalized, "evidence_mismatch", f"{label}: repeat[{index}] normalized result differs from raw response")
        else:
            err_r = rep.get("error")
            if query["opengrok"]["expected"].get("http_error"):
                err_r = require_dict(err_r, "task_status_mismatch", f"{label}.repeat[{index}].error")
                reparsed_r = COMMON.normalize_opengrok_error(400, repeat_body_text.encode("utf-8"), err_r.get("content_type"))
                stored_cmp = dict(normalized)
                stored_cmp["content_type"] = err_r.get("content_type")
                require(stored_cmp == reparsed_r, "evidence_mismatch", f"{label}: repeat[{index}] error normalized result differs from raw response")
            else:
                require(err_r is None, "task_status_mismatch", f"{label}: repeat[{index}] unexpected error")
                try:
                    raw_obj_r = json.loads(repeat_body_text)
                except Exception as exc:
                    raise VerifyError("raw_response_invalid", f"{label}: repeat[{index}] OpenGrok raw body not JSON: {exc}")
                reparsed_r = COMMON.normalize_opengrok_search(raw_obj_r, "files" if query["comparison_kind"] == "file_set" else "lines")
                require(reparsed_r == normalized, "evidence_mismatch", f"{label}: repeat[{index}] normalized result differs from raw response")
        require(rep.get("normalized_sha256") == norm_hash, "evidence_mismatch", f"{label}: repeat normalized hash mismatch")
        rl = require_dict(rep.get("return_limits"), "http_count_mismatch", f"{label}.return_limits")
        require(rl == normalized["return_limits"], "http_count_mismatch", f"{label}: repeat return_limits differ from normalized")
        counts = require_dict(rep.get("normalized_counts"), "count_mismatch", f"{label}.normalized_counts")
        require(counts.get("hit_count") == normalized.get("hit_count") and counts.get("line_count") == normalized.get("line_count") and counts.get("file_count") == normalized.get("file_count") and counts.get("document_count") == normalized.get("document_count"), "count_mismatch", f"{label}: repeat normalized counts mismatch")
        err = rep.get("error")
        if product == "openxref":
            require(err is None, "task_status_mismatch", f"{label}: OpenXref repeat must not carry error")
        else:
            expected_og = query["opengrok"]["expected"]
            if expected_og.get("http_error"):
                err = require_dict(err, "task_status_mismatch", f"{label}.error")
                require(err.get("http_status") == 400 and err.get("body_bytes") == rbytes and err.get("body_sha256") == rhash and err.get("kind") == expected_og["error_kind"] and isinstance(err.get("content_type"), str) and "text/html" in err["content_type"], "task_status_mismatch", f"{label}: OpenGrok error metadata mismatch", err)
                require(rl.get("http_error_status") == 400 and rl.get("body_bytes") == rbytes and rl.get("body_sha256") == rhash and rl.get("resultCount") is None, "http_count_mismatch", f"{label}: OpenGrok error return_limits mismatch", rl)
            else:
                require(err is None, "task_status_mismatch", f"{label}: OpenGrok repeat unexpectedly has error")
        latency_samples.append(latency)
        response_bytes_samples.append(rbytes)
        normalized_hashes.append(rep.get("normalized_sha256"))
    # Content type check for normalized error object.
    if normalized.get("kind") == "http_error":
        type0 = reps[0].get("error", {}).get("content_type")
        require(normalized.get("content_type") == type0, "evidence_mismatch", f"{label}: normalized error content_type mismatch")
    aggregate = require_dict(product_entry.get("aggregate"), "aggregate_mismatch", f"{label}.aggregate")
    lat_agg = require_dict(aggregate.get("latency_ms"), "aggregate_mismatch", f"{label}.aggregate.latency_ms")
    require(lat_agg.get("samples") == [round(x, 3) for x in latency_samples], "aggregate_mismatch", f"{label}: latency samples mismatch", {"expected": latency_samples, "actual": lat_agg.get("samples")})
    require(approx(lat_agg.get("min_ms"), min(latency_samples)) and approx(lat_agg.get("median_ms"), COMMON.median_value(latency_samples)) and approx(lat_agg.get("max_ms"), max(latency_samples)), "aggregate_mismatch", f"{label}: latency min/median/max mismatch")
    require(aggregate.get("response_body_bytes_samples") == response_bytes_samples, "aggregate_mismatch", f"{label}: response_body_bytes_samples mismatch")
    require(aggregate.get("normalized_sha256_samples") == normalized_hashes, "aggregate_mismatch", f"{label}: normalized_sha256_samples mismatch")
    return {"normalized": normalized, "normalized_sha256": norm_hash, "latency_samples": latency_samples}


def validate_openxref_result(query: dict[str, Any], normalized: dict[str, Any], label: str) -> None:
    expected = query["openxref"]["expected"]
    truth = query["truth"]["oracles"]
    oracle = truth[expected["oracle"]]
    if query["comparison_kind"] == "file_set":
        require(normalized.get("kind") == "openxref_files", "evidence_mismatch", f"{label}: OpenXref kind mismatch")
        require(normalized.get("paths") == oracle["paths"], "evidence_mismatch", f"{label}: OpenXref file paths mismatch", {"expected": oracle["paths"], "actual": normalized.get("paths")})
        require(normalized.get("paths_sha256") == sha256_json(normalized["paths"]) and normalized.get("files_sha256") == sha256_json(normalized["files"]), "evidence_mismatch", f"{label}: OpenXref file hashes mismatch")
        require(normalized.get("file_count") == expected["file_count"] == len(oracle["paths"]), "count_mismatch", f"{label}: OpenXref file count mismatch")
        sizes = {e["path"]: e["bytes"] for e in oracle["entries"]}
        require([f["path"] for f in normalized["files"]] == oracle["paths"], "evidence_mismatch", f"{label}: OpenXref files list paths mismatch")
        for f in normalized["files"]:
            require(f.get("size") == sizes[f["path"]] and f.get("lang") == "c", "evidence_mismatch", f"{label}: OpenXref file entry mismatch", f)
        rl = normalized["return_limits"]
        require(rl.get("limit") == 100 and rl.get("truncated") is False and rl.get("file_count") == len(oracle["paths"]), "http_count_mismatch", f"{label}: OpenXref file return_limits mismatch", rl)
        return
    require(oracle["kind"] == "line_occurrences", "truth_mismatch", f"{label}: OpenXref oracle must be line_occurrences")
    require(normalized.get("kind") == "openxref_hits", "evidence_mismatch", f"{label}: OpenXref normalized kind mismatch")
    expected_hits = COMMON.oracle_occurrence_hits(oracle, expected.get("oracle_prefix_limit"))
    require(normalized.get("hits") == expected_hits, "evidence_mismatch", f"{label}: OpenXref hits do not match frozen raw-blob oracle", {"expected_count": len(expected_hits), "actual_count": len(normalized.get("hits", []))})
    require(normalized.get("hit_count") == expected["hits_returned"] == len(expected_hits), "count_mismatch", f"{label}: OpenXref hit count mismatch")
    require(normalized.get("hits_sha256") == sha256_json(expected_hits), "evidence_mismatch", f"{label}: OpenXref hits_sha256 mismatch")
    require(normalized.get("line_count") == len({(h["path"], h["line1"]) for h in expected_hits}), "count_mismatch", f"{label}: OpenXref line_count mismatch")
    rl = normalized["return_limits"]
    for key in ("complete", "truncated", "next_offset", "hits_returned"):
        require(rl.get(key) == expected[key], "http_count_mismatch", f"{label}: OpenXref return limit {key} mismatch", {"expected": expected[key], "actual": rl.get(key)})
    require(rl.get("hits_returned") == len(expected_hits), "count_mismatch", f"{label}: OpenXref return_limits hits_returned mismatch")
    require(isinstance(rl.get("candidate_files"), int) and isinstance(rl.get("scanned_files"), int) and isinstance(rl.get("full_scan"), bool), "schema_error", f"{label}: OpenXref work fields missing")


def validate_opengrok_result(query: dict[str, Any], normalized: dict[str, Any], label: str) -> None:
    expected = query["opengrok"]["expected"]
    truth = query["truth"]["oracles"]
    if expected.get("http_error"):
        require(normalized.get("kind") == "http_error" and normalized.get("status") == 400, "task_status_mismatch", f"{label}: expected OpenGrok HTTP 400 error")
        require(normalized.get("body_bytes", 0) > 0 and normalized.get("body_is_json") is False, "evidence_mismatch", f"{label}: OpenGrok error raw body invalid")
        require(sha256_bytes((normalized.get("body_text") or "").encode("utf-8")) == normalized.get("body_sha256") if not normalized.get("body_truncated_for_report") else True, "evidence_mismatch", f"{label}: OpenGrok error body hash mismatch")
        rl = normalized["return_limits"]
        require(rl.get("http_error_status") == 400 and rl.get("body_bytes") == normalized["body_bytes"] and rl.get("body_sha256") == normalized["body_sha256"] and rl.get("resultCount") is None, "http_count_mismatch", f"{label}: OpenGrok error return_limits mismatch", rl)
        return
    oracle = truth[expected["oracle"]]
    if query["comparison_kind"] == "file_set":
        require(oracle["kind"] == "file_paths" and normalized.get("kind") == "opengrok_files", "evidence_mismatch", f"{label}: OpenGrok file kind mismatch")
        require(normalized.get("paths") == oracle["paths"], "evidence_mismatch", f"{label}: OpenGrok file paths mismatch", {"expected": oracle["paths"], "actual": normalized.get("paths")})
        require(normalized.get("paths_sha256") == sha256_json(oracle["paths"]), "evidence_mismatch", f"{label}: OpenGrok paths_sha256 mismatch")
        require(normalized.get("file_count") == expected["file_count"] == len(oracle["paths"]), "count_mismatch", f"{label}: OpenGrok file count mismatch")
        rl = normalized["return_limits"]
        require(rl.get("resultCount") == expected["result_count"] and rl.get("documents_returned") == expected["documents_returned"] and rl.get("file_count") == expected["file_count"], "http_count_mismatch", f"{label}: OpenGrok return limits mismatch", rl)
        require(rl.get("raw_placeholder_line_entries") == len(oracle["paths"]), "http_count_mismatch", f"{label}: OpenGrok placeholder line count mismatch")
        require(rl.get("startDocument") == 0 and rl.get("endDocument") == len(oracle["paths"]) - 1, "http_count_mismatch", f"{label}: OpenGrok file start/end document mismatch")
        return
    require(oracle["kind"] in {"line_occurrences", "line_set"} and normalized.get("kind") == "opengrok_lines", "evidence_mismatch", f"{label}: OpenGrok line kind mismatch")
    expected_pairs = [(line["path"], line["line1"]) for line in oracle["lines"]]
    actual_pairs = [(line["path"], line["line1"]) for line in normalized.get("lines", [])]
    require(actual_pairs == expected_pairs, "evidence_mismatch", f"{label}: OpenGrok lines do not match frozen raw-blob oracle", {"expected_count": len(expected_pairs), "actual_count": len(actual_pairs)})
    require(normalized.get("line_count") == expected["line_hits_returned"] == oracle["line_count"], "count_mismatch", f"{label}: OpenGrok line count mismatch")
    require(normalized.get("document_count") == expected["documents_returned"] == len({p for p, _ in expected_pairs}), "count_mismatch", f"{label}: OpenGrok document count mismatch")
    require(normalized.get("lines_sha256") == sha256_json(normalized["lines"]), "evidence_mismatch", f"{label}: OpenGrok normalized lines hash mismatch")
    for line in normalized["lines"]:
        require(isinstance(line.get("line_text"), str) and len(line["line_text"]) > 0, "evidence_mismatch", f"{label}: OpenGrok normalized line_text missing", line)
    rl = normalized["return_limits"]
    require(rl.get("resultCount") == expected["result_count"] and rl.get("documents_returned") == expected["documents_returned"] and rl.get("line_hits_returned") == expected["line_hits_returned"], "http_count_mismatch", f"{label}: OpenGrok return limits mismatch", rl)
    if expected["documents_returned"] == 0:
        require(rl.get("startDocument") == 0 and rl.get("endDocument") in (0, -1, None), "http_count_mismatch", f"{label}: OpenGrok empty start/end document mismatch", rl)
    else:
        require(rl.get("startDocument") == 0 and rl.get("endDocument") == expected["documents_returned"] - 1, "http_count_mismatch", f"{label}: OpenGrok start/end document mismatch", rl)


def line_difference_summary(ox_lines: list[tuple[str, int]], og_lines: list[tuple[str, int]]) -> dict[str, Any]:
    ox_set = set(ox_lines)
    og_set = set(og_lines)
    only_ox = sorted(ox_set - og_set)
    only_og = sorted(og_set - ox_set)
    return {
        "only_openxref_count": len(only_ox),
        "only_opengrok_count": len(only_og),
        "only_openxref_sample": [{"path": p, "line1": l} for p, l in only_ox[:20]],
        "only_opengrok_sample": [{"path": p, "line1": l} for p, l in only_og[:20]],
        "only_openxref_sha256": sha256_json([[p, l] for p, l in only_ox]),
        "only_opengrok_sha256": sha256_json([[p, l] for p, l in only_og]),
    }


def validate_comparison(query: dict[str, Any], ox_norm: dict[str, Any], og_norm: dict[str, Any], comparison: Any, label: str) -> None:
    cmp = require_dict(comparison, "evidence_mismatch", f"{label}.comparison")
    truth = query["truth"]["oracles"]
    expected_ox = query["openxref"]["expected"]
    expected_og = query["opengrok"]["expected"]
    if query["comparable"]:
        require(cmp.get("openxref_matches_expected") is True and cmp.get("opengrok_matches_expected") is True and cmp.get("equivalent") is True and cmp.get("missing") == [] and cmp.get("extra") == [], "evidence_mismatch", f"{label}: comparable query flags/missing/extra mismatch", cmp)
        if query["comparison_kind"] == "line_set":
            oracle = truth[expected_ox["oracle"]]
            truth_lines = [(line["path"], line["line1"]) for line in oracle["lines"]]
            ox_lines = COMMON.line_set_from_openxref_hits(ox_norm)
            og_lines = COMMON.line_set_from_opengrok(og_norm)
            require(ox_lines == og_lines == truth_lines, "evidence_mismatch", f"{label}: comparable product line sets mismatch")
            require(cmp.get("kind") == "line_set" and cmp.get("truth_oracle") == expected_ox["oracle"] and cmp.get("truth_line_count") == len(truth_lines) and cmp.get("openxref_line_count") == len(ox_lines) and cmp.get("opengrok_line_count") == len(og_lines) and cmp.get("classification") == "equivalent_correct", "evidence_mismatch", f"{label}: comparable line comparison metadata mismatch", cmp)
        else:
            oracle = truth[expected_ox["oracle"]]
            truth_paths = COMMON.oracle_file_paths(oracle)
            require(ox_norm["paths"] == og_norm["paths"] == truth_paths, "evidence_mismatch", f"{label}: comparable file paths mismatch")
            require(cmp.get("kind") == "file_set" and cmp.get("truth_oracle") == expected_ox["oracle"] and cmp.get("truth_paths") == truth_paths and cmp.get("openxref_paths") == truth_paths and cmp.get("opengrok_paths") == truth_paths and cmp.get("classification") == "equivalent_file_set_on_fixed_corpus", "evidence_mismatch", f"{label}: comparable file comparison metadata mismatch", cmp)
        return
    require(cmp.get("equivalent") is False and cmp.get("unsupported") is True and cmp.get("openxref_matches_expected") is True, "evidence_mismatch", f"{label}: non-equivalent comparison flags mismatch", cmp)
    require(cmp.get("classification") == query["semantic_relation"], "evidence_mismatch", f"{label}: non-equivalent classification mismatch", {"expected": query["semantic_relation"], "actual": cmp.get("classification")})
    require(cmp.get("kind") == "none" and cmp.get("openxref_expected_oracle") == expected_ox.get("oracle") and cmp.get("opengrok_expected_oracle") == expected_og.get("oracle"), "evidence_mismatch", f"{label}: non-equivalent oracle metadata mismatch", cmp)
    require(cmp.get("expected_http_error") is bool(expected_og.get("http_error")), "evidence_mismatch", f"{label}: expected_http_error flag mismatch")
    require(cmp.get("openxref_expected_oracle") == expected_ox.get("oracle"), "evidence_mismatch", f"{label}: openxref expected oracle mismatch")
    if expected_og.get("http_error"):
        require(cmp.get("opengrok_matches_expected") is False and cmp.get("differences") is None, "evidence_mismatch", f"{label}: error query comparison mismatch")
    else:
        require(cmp.get("opengrok_matches_expected") is True, "evidence_mismatch", f"{label}: non-error non-equivalent opengrok_matches_expected mismatch")
        oracle_ox = truth[expected_ox["oracle"]]
        expected_ox_hits = COMMON.oracle_occurrence_hits(oracle_ox, expected_ox.get("oracle_prefix_limit"))
        ox_lines = sorted({(h["path"], h["line1"]) for h in expected_ox_hits})
        oracle_og = truth[expected_og["oracle"]]
        og_lines = sorted({(line["path"], line["line1"]) for line in oracle_og["lines"]})
        expected_diff = line_difference_summary(ox_lines, og_lines)
        require(cmp.get("differences") == expected_diff, "evidence_mismatch", f"{label}: non-equivalent line differences mismatch", {"expected": expected_diff, "actual": cmp.get("differences")})
    expected_partial = bool(expected_ox.get("truncated") is True or expected_og.get("oracle_capped_per_file") is not None)
    require(cmp.get("partial") is expected_partial, "evidence_mismatch", f"{label}: partial flag mismatch")
    literal = truth.get("literal_ci")
    require(cmp.get("literal_truth_lines") == (literal.get("line_count") if literal else None), "evidence_mismatch", f"{label}: literal truth line count mismatch")


def verify_report(report: Any, tasks_doc: dict[str, Any], corpus_manifest: dict[str, Any], toolchain_doc: dict[str, Any], toolchain_sha256: str) -> dict[str, Any]:
    validate_manifest(tasks_doc, corpus_manifest, toolchain_doc)
    report = require_dict(report, "schema_error", "report")
    require(report.get("schema") == REPORT_SCHEMA, "schema_error", "unexpected report schema", report.get("schema"))
    require(report.get("ok") is True and report.get("status") == "success", "report_not_success", "report is not a successful comparison run", {"ok": report.get("ok"), "status": report.get("status"), "error": report.get("error"), "blocker": report.get("blocker")})
    bench = require_dict(report.get("benchmark"), "schema_error", "benchmark")
    require(bench.get("script") == "tools/bench-opengrok-basic.py", "schema_error", "unexpected benchmark script")
    require(bench.get("queries_manifest") == "tools/real-project-opengrok-comparison.tasks.json", "schema_error", "unexpected queries_manifest")
    repeats = require_int(bench.get("repeats"), "aggregate_mismatch", "benchmark.repeats", minimum=3)
    warmup = require_int(bench.get("warmup"), "aggregate_mismatch", "benchmark.warmup", minimum=1)
    require(isinstance(bench.get("python"), str) and isinstance(bench.get("platform"), str), "schema_error", "benchmark python/platform missing")
    latency_def = bench.get("latency_definition")
    require(isinstance(latency_def, str) and "Diagnostic" in latency_def and "not production SLO" in latency_def and "excludes index build" in latency_def and "warmup" in latency_def, "schema_error", "latency definition/disclaimer mismatch")
    require(isinstance(bench.get("index_time_definition"), str) and "index_ms" in bench["index_time_definition"] and "separate" in bench["index_time_definition"].lower(), "schema_error", "index time definition missing")
    http_defs = require_dict(bench.get("http_byte_definitions"), "schema_error", "benchmark.http_byte_definitions")
    for key in ("request_url_bytes", "request_body_bytes", "response_body_bytes", "response_body_sha256", "raw_response"):
        require(isinstance(http_defs.get(key), str) and http_defs[key], "schema_error", f"http byte definition missing: {key}")
    limit_defs = require_dict(bench.get("return_limit_definitions"), "schema_error", "benchmark.return_limit_definitions")
    for key in ("openxref", "opengrok", "note"):
        require(isinstance(limit_defs.get(key), str) and limit_defs[key], "schema_error", f"return limit definition missing: {key}")
    require(isinstance(bench.get("warm_conditions"), str) and "warmup" in bench["warm_conditions"].lower() and "warm" in bench["warm_conditions"].lower(), "schema_error", "warm conditions missing")
    sb = bench.get("semantic_boundary")
    require(isinstance(sb, str) and "L0" in sb and "semantic symbol references" in sb.lower() and "non-equivalent" in sb.lower() and "case-insensitive" in sb.lower(), "schema_error", "semantic boundary definition missing")

    corpus = require_dict(report.get("corpus"), "corpus_mismatch", "report.corpus")
    for key in ("repository", "upstream_url", "tag", "commit", "slice_paths", "file_count", "total_bytes", "digest_sha256"):
        require(corpus.get(key) == tasks_doc["corpus"].get(key), "corpus_mismatch", f"report corpus.{key} mismatch")
    expected_files = [{"path": e["path"], "bytes": e["bytes"], "sha256": e["sha256"], "git_blob_sha1": e["git_blob_sha1"]} for e in corpus_manifest["corpus"]["files"]]
    require(corpus.get("files") == expected_files, "corpus_mismatch", "report corpus files/hashes mismatch")
    require(corpus.get("truth_method") == tasks_doc["corpus"]["truth_method"] and corpus.get("boundary") == tasks_doc["corpus"]["boundary"] and corpus.get("language_coverage") == tasks_doc["corpus"]["language_coverage"] and corpus.get("source_manifest") == tasks_doc["corpus"]["source_manifest"], "corpus_mismatch", "report corpus metadata mismatch")
    capture = require_dict(corpus.get("capture"), "corpus_mismatch", "corpus.capture")
    require(capture.get("capture_commit") == EXPECTED_CAPTURE_COMMIT, "corpus_mismatch", "capture_commit must equal frozen deterministic slice capture commit", {"expected": EXPECTED_CAPTURE_COMMIT, "actual": capture.get("capture_commit")})
    require(capture.get("upstream_blobs_unchanged") is True, "corpus_mismatch", "capture upstream_blobs_unchanged must be true")
    require("git show" in str(capture.get("truth_read_via", "")), "corpus_mismatch", "capture truth_read_via missing git show")
    require("without .git" in str(capture.get("opengrok_source_root", "")), "corpus_mismatch", "opengrok source root capture note missing")

    binary = require_dict(report.get("binary"), "binary_invalid", "binary")
    require(isinstance(binary.get("path"), str) and binary["path"], "binary_invalid", "binary path missing")
    bin_sha = require_nonzero_hex(binary.get("sha256"), 64, "binary_invalid", "binary sha256")
    bin_size = require_int(binary.get("size"), "binary_invalid", "binary size", minimum=1)
    build = require_dict(binary.get("build_info"), "binary_invalid", "binary.build_info")
    require(build.get("dirty") is False and build.get("dirty_label") == "false", "binary_invalid", "binary build-info must be clean dirty=false")
    require(build.get("version") == EXPECTED_BASELINE_VERSION, "binary_invalid", "binary version must match pinned baseline 0.1.0")
    build_commit = require_nonzero_hex(build.get("commit"), 40, "binary_invalid", "binary commit")
    require(build.get("index_format") == EXPECTED_INDEX_FORMAT, "binary_invalid", "binary build-info index_format must be 22")
    if bin_sha == EXPECTED_REFERENCE_BINARY["sha256"]:
        require(bin_size == EXPECTED_REFERENCE_BINARY["size"], "binary_invalid", "binary matches pinned reference sha256 but size differs")
        require(build_commit == EXPECTED_BASELINE_COMMIT, "binary_invalid", "binary matches pinned reference sha256 but build commit is not the pinned baseline commit", {"expected": EXPECTED_BASELINE_COMMIT, "actual": build_commit})
    binding = require_dict(binary.get("build_binding"), "binary_invalid", "binary.build_binding")
    expected_kind = "baseline_commit_build" if build_commit == EXPECTED_BASELINE_COMMIT else "fresh_clean_build_same_production_tree"
    require(binding.get("kind") == expected_kind, "binary_invalid", "binary build_binding.kind does not match build commit/baseline", {"expected": expected_kind, "actual": binding.get("kind"), "build_commit": build_commit})
    require(binding.get("baseline_commit") == EXPECTED_BASELINE_COMMIT and binding.get("binary_build_commit") == build_commit and binding.get("version") == EXPECTED_BASELINE_VERSION and binding.get("index_format") == EXPECTED_INDEX_FORMAT and binding.get("expected_index_format") == EXPECTED_INDEX_FORMAT, "binary_invalid", "binary build_binding identity fields mismatch", binding)
    require(binding.get("baseline_reference_binary") == EXPECTED_REFERENCE_BINARY and binding.get("binary_sha256") == bin_sha and binding.get("binary_size") == bin_size, "binary_invalid", "binary build_binding binary identity mismatch", binding)
    require(binding.get("production_tree_matches_baseline") is True and binding.get("production_tree_sha256") == EXPECTED_PRODUCTION_TREE_SHA256 and binding.get("production_tree_scope") == PRODUCTION_TREE_SCOPE and binding.get("clean_build") is True, "binary_invalid", "binary build_binding production tree identity/clean flags mismatch")
    compare = require_dict(binding.get("production_tree_compare"), "binary_invalid", "binary.build_binding.production_tree_compare")
    require(compare.get("baseline_commit") == EXPECTED_BASELINE_COMMIT and compare.get("binary_build_commit") == build_commit and compare.get("git_diff_exit_code") == 0 and compare.get("baseline_tree_sha256") == EXPECTED_PRODUCTION_TREE_SHA256 and compare.get("build_tree_sha256") == EXPECTED_PRODUCTION_TREE_SHA256 and isinstance(compare.get("identity_method"), str) and "ls-tree" in compare["identity_method"], "binary_invalid", "binary production tree comparison evidence mismatch", compare)
    # Fresh builds must be independently bound to the fixed baseline production
    # tree identity from the actual Git object named by build-info.commit; a
    # self-reported tree hash or bool is not sufficient. The pinned baseline
    # commit itself is fixed by this verifier and needs no local Git object.
    if build_commit != EXPECTED_BASELINE_COMMIT:
        try:
            tree_proc = subprocess.run(
                ["git", "-C", str(ROOT), "ls-tree", "-r", "--full-tree", build_commit, "--", *PRODUCTION_TREE_SCOPE],
                capture_output=True,
                timeout=30,
            )
        except (OSError, subprocess.SubprocessError) as exc:
            raise VerifyError("binary_invalid", f"could not independently verify fresh build commit production tree: {exc}")
        if tree_proc.returncode != 0:
            raise VerifyError("binary_invalid", "fresh build commit object is missing or unreadable for independent production tree verification", {"build_commit": build_commit, "git_returncode": tree_proc.returncode, "stderr": tree_proc.stderr.decode("utf-8", "replace")[-500:]})
        actual_tree_sha = hashlib.sha256(tree_proc.stdout).hexdigest()
        require(actual_tree_sha == EXPECTED_PRODUCTION_TREE_SHA256, "binary_invalid", "fresh build commit production tree does not match pinned baseline tree", {"build_commit": build_commit, "expected_tree_sha256": EXPECTED_PRODUCTION_TREE_SHA256, "actual_tree_sha256": actual_tree_sha})
    require_hex(binary.get("repo_head"), 40, "binary_invalid", "repo_head")

    tc = require_dict(report.get("toolchain"), "toolchain_mismatch", "toolchain")
    manifest = require_dict(tc.get("manifest"), "toolchain_mismatch", "toolchain.manifest")
    require(manifest.get("path") == "tools/opengrok-basic.toolchain.json" and manifest.get("schema") == TOOLCHAIN_SCHEMA and manifest.get("sha256") == toolchain_sha256, "toolchain_mismatch", "toolchain manifest path/schema/sha256 mismatch")
    og = require_dict(tc.get("opengrok"), "toolchain_mismatch", "toolchain.opengrok")
    spec_og = toolchain_doc["opengrok"]
    require(og.get("version") == spec_og["version"] == "1.15.1" and og.get("revision") == spec_og["revision"] and f"OpenGrok v{spec_og['version']} rev {spec_og['revision']}" in str(og.get("version_line", "")), "toolchain_mismatch", "OpenGrok version/revision mismatch")
    require(og.get("jar_sha256") == spec_og["jar"]["sha256"] and og.get("jar_bytes") == spec_og["jar"]["bytes"], "toolchain_mismatch", "OpenGrok jar hash/bytes mismatch")
    require(og.get("source_war_sha256") == spec_og["source_war"]["sha256"] and og.get("source_war_bytes") == spec_og["source_war"]["bytes"], "toolchain_mismatch", "OpenGrok source.war hash/bytes mismatch")
    require(og.get("source_archive") == spec_og["source_archive"], "toolchain_mismatch", "OpenGrok source archive provenance mismatch")
    tom = require_dict(tc.get("tomcat"), "toolchain_mismatch", "toolchain.tomcat")
    spec_tom = toolchain_doc["tomcat"]
    require(tom.get("version") == spec_tom["version"] == "10.1.62" and f"Apache Tomcat/{spec_tom['version']}" in str(tom.get("version_output", "")), "toolchain_mismatch", "Tomcat version mismatch")
    require(tom.get("catalina_jar_sha256") == spec_tom["catalina_jar"]["sha256"] and tom.get("catalina_jar_bytes") == spec_tom["catalina_jar"]["bytes"] and tom.get("source_archive") == spec_tom["source_archive"], "toolchain_mismatch", "Tomcat artifact provenance mismatch")
    ct = require_dict(tc.get("ctags"), "toolchain_mismatch", "toolchain.ctags")
    spec_ct = toolchain_doc["ctags"]
    profiles = spec_ct["profiles"]
    profile = tc.get("profile")
    require(profile in {"windows_msys2_reference", "posix_native_source"}, "toolchain_mismatch", "unknown or missing toolchain profile", profile)
    require(ct.get("profile") == profile, "toolchain_mismatch", "ctags profile does not match toolchain profile", {"toolchain": profile, "ctags": ct.get("profile")})
    require(ct.get("version") == spec_ct["version"] == "6.2.1" and str(ct.get("version_line", "")).startswith("Universal Ctags 6.2.1") and "Universal Ctags 6.2.1" in str(ct.get("version_output", "")), "toolchain_mismatch", "Universal Ctags version mismatch")
    if profile == "windows_msys2_reference":
        spec_profile = profiles["windows_msys2_reference"]
        require(ct.get("source_attribution") == "msys2_packages" and ct.get("packages") == spec_profile["packages"], "toolchain_mismatch", "Windows ctags profile must record exact pinned MSYS2 package provenance", ct.get("source_attribution"))
        require(ct.get("executable_sha256") == spec_profile["executable"]["sha256"] and ct.get("executable_bytes") == spec_profile["executable"]["bytes"], "toolchain_mismatch", "Windows ctags executable hash/bytes mismatch pinned MSYS2 reference")
        require(ct.get("extract_note") == spec_profile["extract_note"] and "source_archive" not in ct, "toolchain_mismatch", "Windows ctags profile must not claim native source archive")
    else:
        spec_profile = profiles["posix_native_source"]
        attribution = ct.get("source_attribution")
        require(attribution in {"observed_native_binary_reference_source_unverified", "local_source_build_evidence_matched"}, "toolchain_mismatch", "native ctags profile must record observed unverified attribution or matched local source-build evidence attribution", attribution)
        require(ct.get("source_archive") == spec_profile["source_archive"] == NATIVE_CTAGS_SOURCE, "toolchain_mismatch", "native ctags reference source archive mismatch", ct.get("source_archive"))
        require(ct.get("packages") == [], "toolchain_mismatch", "native ctags profile must not claim MSYS2 packages", ct.get("packages"))
        require(ct.get("required_version_fields") == spec_profile["required_version_fields"], "toolchain_mismatch", "native ctags validation fields mismatch")
        for field in spec_profile["required_version_fields"]:
            require(field in str(ct.get("version_output", "")), "toolchain_mismatch", f"native ctags version output missing build/feature field: {field}")
        ct_sha = require_nonzero_hex(ct.get("executable_sha256"), 64, "toolchain_mismatch", "native ctags executable sha256")
        ct_bytes = require_int(ct.get("executable_bytes"), "toolchain_mismatch", "native ctags executable bytes", minimum=1)
        launcher = require_dict(ct.get("observed_launcher"), "toolchain_mismatch", "toolchain.ctags.observed_launcher")
        require(launcher.get("sha256") == ct_sha and launcher.get("bytes") == ct_bytes and isinstance(launcher.get("is_script_wrapper"), bool) and launcher.get("hash_is_of_path_passed_as_ctags") is True, "toolchain_mismatch", "native observed launcher hash/bytes metadata mismatch", launcher)
        verification = require_dict(ct.get("source_archive_verification"), "toolchain_mismatch", "toolchain.ctags.source_archive_verification")
        if attribution == "observed_native_binary_reference_source_unverified":
            require(verification.get("status") == "reference_only_not_independently_verified" and isinstance(verification.get("note"), str) and "not" in verification["note"].lower(), "toolchain_mismatch", "native default profile must mark source archive reference provenance as not independently verified", verification)
            require("source_build_evidence" not in ct, "toolchain_mismatch", "unverified native profile must not carry source_build_evidence", ct.get("source_build_evidence"))
        else:
            require(launcher.get("is_script_wrapper") is False, "toolchain_mismatch", "script wrapper/forwarder cannot claim matched local source-build evidence for the observed launcher")
            require(verification.get("status") == "matched_local_source_build_evidence" and isinstance(verification.get("note"), str) and "local" in verification["note"].lower(), "toolchain_mismatch", "verified native profile missing matched local evidence marker", verification)
            evidence = require_dict(ct.get("source_build_evidence"), "toolchain_mismatch", "toolchain.ctags.source_build_evidence")
            require(evidence.get("schema") == "openxref-opengrok-ctags-source-evidence-v1" and evidence.get("source_archive") == NATIVE_CTAGS_SOURCE and evidence.get("executable_sha256") == ct_sha and evidence.get("executable_bytes") == ct_bytes and isinstance(evidence.get("build_method"), str) and evidence["build_method"].strip(), "toolchain_mismatch", "local source-build evidence does not match observed executable or pinned source archive", evidence)
            require(isinstance(evidence.get("source_archive_file"), str) and bool(evidence["source_archive_file"]) and evidence.get("source_archive_file_sha256") == NATIVE_CTAGS_SOURCE["sha256"] and evidence.get("source_archive_file_bytes") == NATIVE_CTAGS_SOURCE["bytes"], "toolchain_mismatch", "local source-build evidence does not bind the actually verified local source archive file", evidence)
            require_nonzero_hex(evidence.get("evidence_sha256"), 64, "toolchain_mismatch", "ctags source evidence sha256")
            require_int(evidence.get("evidence_bytes"), "toolchain_mismatch", "ctags source evidence bytes", minimum=1)
    jv = require_dict(tc.get("java"), "toolchain_mismatch", "toolchain.java")
    spec_java = toolchain_doc["java"]
    require(jv.get("major") == spec_java["required_major"] == 21 and jv.get("version") == spec_java["reference_version"] and jv.get("vendor") == spec_java["reference_vendor"], "toolchain_mismatch", "Java version/vendor mismatch")
    require(str(jv.get("version_output", "")).replace("\r\n", "\n") == spec_java["reference_version_output"], "toolchain_mismatch", "Java version output does not match pinned reference")
    require(require_nonzero_hex(jv.get("executable_sha256"), 64, "toolchain_mismatch", "java sha256") and require_int(jv.get("executable_bytes"), "toolchain_mismatch", "java bytes", minimum=1) > 0, "toolchain_mismatch", "java executable metadata invalid")
    expected_sources = {
        "ctags_profile": profile,
        "opengrok_source_archive": spec_og["source_archive"],
        "tomcat_source_archive": spec_tom["source_archive"],
        "ctags_packages": profiles["windows_msys2_reference"]["packages"] if profile == "windows_msys2_reference" else [],
        "ctags_source_archive": profiles["posix_native_source"]["source_archive"] if profile == "posix_native_source" else None,
        "ctags_source_attribution": ct.get("source_attribution"),
        "java_reference": {k: spec_java[k] for k in ("required_major", "reference_version", "reference_vendor", "reference_version_output")},
        "run_method": toolchain_doc["run_method"],
    }
    require(tc.get("sources") == expected_sources and tc.get("run_method") == toolchain_doc["run_method"], "toolchain_mismatch", "toolchain source/run_method provenance mismatch")
    require("opengrok_indexer" in toolchain_doc["run_method"] and "opengrok_webapp" in toolchain_doc["run_method"], "toolchain_mismatch", "toolchain manifest run_method incomplete")
    idx_ms = require_dict(tc.get("index_ms"), "timing_mismatch", "toolchain.index_ms")
    require(require_number(idx_ms.get("openxref"), "timing_mismatch", "index_ms.openxref", minimum=0) > 0 and require_number(idx_ms.get("opengrok"), "timing_mismatch", "index_ms.opengrok", minimum=0) > 0, "timing_mismatch", "index_ms must be positive")
    srv_ms = require_dict(tc.get("server_start_ms"), "timing_mismatch", "toolchain.server_start_ms")
    require(require_number(srv_ms.get("openxref"), "timing_mismatch", "server_start_ms.openxref", minimum=0) > 0 and require_number(srv_ms.get("opengrok"), "timing_mismatch", "server_start_ms.opengrok", minimum=0) > 0, "timing_mismatch", "server_start_ms must be positive")
    oi = require_dict(tc.get("opengrok_indexer"), "toolchain_mismatch", "toolchain.opengrok_indexer")
    require(require_number(oi.get("index_ms"), "timing_mismatch", "opengrok_indexer.index_ms", minimum=0) > 0 and oi.get("index_ms") == idx_ms["opengrok"] and oi.get("exit_code") == 0, "timing_mismatch", "OpenGrok indexer timing/exit mismatch")
    require("Indexer version 1.15.1" in str(oi.get("indexer_version_line", "")) and spec_og["revision"] in str(oi.get("indexer_version_line", "")), "toolchain_mismatch", "OpenGrok indexer version line mismatch")
    require("Universal Ctags 6.2.1" in str(oi.get("ctags_detected_line", "")), "toolchain_mismatch", "OpenGrok ctags detected line mismatch")
    require_nonzero_hex(oi.get("log_sha256"), 64, "toolchain_mismatch", "indexer log sha256")
    require_int(oi.get("log_bytes"), "toolchain_mismatch", "indexer log bytes", minimum=1)
    require_nonzero_hex(oi.get("configuration_xml_sha256"), 64, "toolchain_mismatch", "configuration xml sha256")
    require_int(oi.get("configuration_xml_bytes"), "toolchain_mismatch", "configuration xml bytes", minimum=1)
    require(oi.get("data_index_present") is True and oi.get("history_enabled") is False and oi.get("projects_mode") is False and oi.get("source_file_count") == 7 and oi.get("source_control_indexed") is False, "toolchain_mismatch", "OpenGrok index configuration evidence mismatch")
    require(oi.get("command_template") == ["<java>", "-jar", "<opengrok.jar>", "-c", "<ctags>", "-s", "<sourceRoot>", "-d", "<dataRoot>", "-v", "-W", "<configuration.xml>"], "toolchain_mismatch", "OpenGrok indexer command template mismatch")
    web = require_dict(tc.get("opengrok_webapp"), "toolchain_mismatch", "toolchain.opengrok_webapp")
    require(web.get("context_path") == "/source" and web.get("bind") == "127.0.0.1" and web.get("production_modified") is False and web.get("temp_workdir_cleaned") is True and "temp" in str(web.get("deployment", "")).lower(), "toolchain_mismatch", "OpenGrok webapp deployment metadata mismatch")

    index = require_dict(report.get("index"), "schema_error", "index")
    pin = index.get("pin")
    require(isinstance(pin, str) and len(pin) >= 4 and not any(c.isspace() for c in pin), "pin_mismatch", "invalid index pin", pin)
    require(index.get("index_format") == build["index_format"] and index.get("queries_manifest_schema") == TASK_SCHEMA and index.get("query_count") == 12 and index.get("openxref_files") == 7 and index.get("opengrok_source_files") == 7, "schema_error", "index metadata mismatch")

    queries = require_list(report.get("queries"), "schema_error", "report.queries")
    ids = [q.get("id") if isinstance(q, dict) else None for q in queries]
    if len(ids) != len(set(ids)):
        raise VerifyError("task_set_mismatch", "duplicate query ids", ids)
    missing = [qid for qid in EXPECTED_QUERY_IDS if qid not in ids]
    extra = [qid for qid in ids if qid not in EXPECTED_QUERY_IDS]
    if missing or extra or len(ids) != 12 or ids != EXPECTED_QUERY_IDS:
        raise VerifyError("task_set_mismatch", "query set/order mismatch", {"expected": EXPECTED_QUERY_IDS, "missing": missing, "extra": extra, "actual": ids})
    manifest_by_id = {q["id"]: q for q in tasks_doc["queries"]}
    total_ox_latencies = {"per_repeat": [0.0 for _ in range(repeats)]}
    total_og_latencies = {"per_repeat": [0.0 for _ in range(repeats)]}
    checked_query_repeats = 0
    checked_product_repeats = 0
    for query in queries:
        query = require_dict(query, "schema_error", "query entry")
        qid = query["id"]
        exp = manifest_by_id[qid]
        for key in ("title", "category", "description", "semantic_relation", "comparable", "comparison_kind", "truth"):
            require(query.get(key) == exp.get(key), "task_truth_mismatch", f"{qid}: {key} differs from frozen query manifest", {"key": key})
        require(query.get("openxref_request") == exp.get("openxref"), "task_truth_mismatch", f"{qid}: openxref_request differs from frozen query manifest")
        require(query.get("opengrok_request") == exp.get("opengrok"), "task_truth_mismatch", f"{qid}: opengrok_request differs from frozen query manifest")
        ox_res = validate_raw_and_normalized("openxref", exp, require_dict(query.get("openxref"), "schema_error", f"{qid}.openxref"), pin, repeats, f"{qid}.openxref")
        og_res = validate_raw_and_normalized("opengrok", exp, require_dict(query.get("opengrok"), "schema_error", f"{qid}.opengrok"), pin, repeats, f"{qid}.opengrok")
        validate_openxref_result(exp, ox_res["normalized"], f"{qid}.openxref")
        validate_opengrok_result(exp, og_res["normalized"], f"{qid}.opengrok")
        validate_comparison(exp, ox_res["normalized"], og_res["normalized"], query.get("comparison"), qid)
        for rep_index in range(repeats):
            total_ox_latencies["per_repeat"][rep_index] += ox_res["latency_samples"][rep_index]
            total_og_latencies["per_repeat"][rep_index] += og_res["latency_samples"][rep_index]
        checked_query_repeats += repeats
        checked_product_repeats += repeats * 2

    warm = require_dict(report.get("warm_repeats"), "aggregate_mismatch", "report.warm_repeats")
    require(warm.get("repeats") == repeats and warm.get("warmup_passes") == warmup, "aggregate_mismatch", "warm_repeats repeats/warmup mismatch")
    require(warm.get("warm_conditions") == bench.get("warm_conditions") and warm.get("timing_definition") == bench.get("latency_definition"), "aggregate_mismatch", "warm conditions/timing definition mismatch")
    total_agg = require_dict(warm.get("per_repeat_query_total_ms"), "aggregate_mismatch", "warm_repeats.per_repeat_query_total_ms")
    for product, totals in (("openxref", total_ox_latencies), ("opengrok", total_og_latencies)):
        agg = require_dict(total_agg.get(product), "aggregate_mismatch", f"per_repeat_query_total_ms.{product}")
        expected_samples = [round(x, 3) for x in totals["per_repeat"]]
        require(agg.get("samples") == expected_samples, "aggregate_mismatch", f"{product}: repeat total latency samples mismatch", {"expected": expected_samples, "actual": agg.get("samples")})
        require(approx(agg.get("min_ms"), min(expected_samples), tol=0.02) and approx(agg.get("median_ms"), COMMON.median_value(expected_samples), tol=0.02) and approx(agg.get("max_ms"), max(expected_samples), tol=0.02), "aggregate_mismatch", f"{product}: repeat total latency min/median/max mismatch")
    per_query = require_dict(warm.get("per_query_latency_ms"), "aggregate_mismatch", "warm_repeats.per_query_latency_ms")
    require(list(per_query.keys()) == EXPECTED_QUERY_IDS, "task_set_mismatch", "per_query_latency_ms keys mismatch")
    by_id = {q["id"]: q for q in queries}
    for qid in EXPECTED_QUERY_IDS:
        require(per_query[qid]["openxref"] == by_id[qid]["openxref"]["aggregate"]["latency_ms"] and per_query[qid]["opengrok"] == by_id[qid]["opengrok"]["aggregate"]["latency_ms"], "aggregate_mismatch", f"{qid}: warm per_query_latency_ms mismatch")

    summary = require_dict(report.get("summary"), "aggregate_mismatch", "report.summary")
    expected_summary = {
        "query_count": 12,
        "comparable_queries": sum(1 for q in tasks_doc["queries"] if q["comparable"] is True),
        "comparable_matched": sum(1 for q in tasks_doc["queries"] if q["comparable"] is True),
        "non_equivalent_queries": sum(1 for q in tasks_doc["queries"] if q["comparable"] is False),
        "expected_http_error_queries": sum(1 for q in tasks_doc["queries"] if q["opengrok"]["expected"].get("http_error") is True),
        "truncated_queries": sum(1 for q in tasks_doc["queries"] if q["openxref"]["expected"].get("truncated") is True),
        "capped_queries": sum(1 for q in tasks_doc["queries"] if q["opengrok"]["expected"].get("oracle_capped_per_file") is not None),
        "no_hit_queries": sum(1 for q in tasks_doc["queries"] if q["category"] == "no_hit"),
        "line_set_queries": sum(1 for q in tasks_doc["queries"] if q["comparison_kind"] == "line_set"),
        "file_set_queries": sum(1 for q in tasks_doc["queries"] if q["comparison_kind"] == "file_set"),
    }
    require(summary == expected_summary, "aggregate_mismatch", "summary counts mismatch", {"expected": expected_summary, "actual": summary})
    limitations = require_list(report.get("limitations"), "schema_error", "limitations")
    joined = " ".join(str(x) for x in limitations).lower()
    require(len(limitations) >= 5 and "not a full kernel tree" in joined and "semantic symbol/reference resolution" in joined and "non-equivalent" in joined and "not production slo" in joined and "no online performance numbers" in joined and "temporary" in joined, "schema_error", "limitations missing required boundaries")
    return {
        "schema": VERIFY_SCHEMA,
        "ok": True,
        "status": "success",
        "query_count": 12,
        "comparable_queries": expected_summary["comparable_queries"],
        "comparable_matched": expected_summary["comparable_matched"],
        "non_equivalent_queries": expected_summary["non_equivalent_queries"],
        "expected_http_error_queries": expected_summary["expected_http_error_queries"],
        "truncated_queries": expected_summary["truncated_queries"],
        "checked_query_repeats": checked_query_repeats,
        "checked_product_repeats": checked_product_repeats,
        "pin": pin,
        "binary_commit": build["commit"],
        "binary_dirty": False,
        "corpus_commit": corpus["commit"],
        "opengrok_version": og["version"],
        "ctags_version": ct["version"],
        "java_version": jv["version"],
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", required=True)
    parser.add_argument("--tasks", default=str(DEFAULT_TASKS))
    parser.add_argument("--corpus-manifest", default=str(DEFAULT_CORPUS_MANIFEST))
    parser.add_argument("--toolchain-manifest", default=str(DEFAULT_TOOLCHAIN))
    args = parser.parse_args(argv)
    try:
        tasks_doc = json.loads(Path(args.tasks).read_text(encoding="utf-8"))
        corpus_manifest = json.loads(Path(args.corpus_manifest).read_text(encoding="utf-8"))
        toolchain_path = Path(args.toolchain_manifest)
        toolchain_doc = json.loads(toolchain_path.read_text(encoding="utf-8"))
        report = json.loads(Path(args.report).read_text(encoding="utf-8"))
        result = verify_report(report, tasks_doc, corpus_manifest, toolchain_doc, sha256_bytes(toolchain_path.read_bytes()))
    except (OSError, json.JSONDecodeError) as exc:
        print(json.dumps({"schema": VERIFY_SCHEMA, "ok": False, "status": "failed", "error": {"code": "input_error", "message": str(exc)}}, ensure_ascii=False, indent=2))
        return 1
    except VerifyError as exc:
        print(json.dumps({"schema": VERIFY_SCHEMA, "ok": False, "status": "failed", "error": {"code": exc.code, "message": exc.message, "details": exc.details}}, ensure_ascii=False, indent=2))
        return 1
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
