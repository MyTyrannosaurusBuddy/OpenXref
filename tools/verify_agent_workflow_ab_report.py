#!/usr/bin/env python3
"""Fail-closed verifier for the #276 adaptive agent workflow A/B report.

Validates the frozen task manifest against the pinned public Linux v6.12
manifest/golden coordinates and validates the new machine-readable report:
independent raw-Git oracle truth, equivalent/adaptive phase-1 selections,
same confirmed pin, exact per-request method/path/params/phase/depends/bytes/time,
parallel plain-HTTP baseline phases, both task-2 exact_path v2 cursor pages,
p50/p95 warm latency aggregation, separate setup/index/warmup/validation
accounting, and honest proxy-only byte/token boundaries.  Historical #160
reports remain verifiable through the existing #160 verifier.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import importlib.util
import json
import math
import random
import re
import sys
import urllib.parse
from pathlib import Path
from typing import Any

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
TASKS_PATH = TOOLS / "agent-workflow-ab.tasks.json"
CORPUS_MANIFEST_PATH = ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"
OLD_TASKS_PATH = TOOLS / "real-project-mcp-workflow.tasks.json"
OLD_VERIFIER_PATH = TOOLS / "verify_mcp_real_project_report.py"
REPORT_SCHEMA = "openxref-agent-workflow-ab-benchmark-v2"
LEGACY_276_SCHEMA = "openxref-agent-workflow-ab-benchmark-v1"
TASK_SCHEMA = "openxref-agent-workflow-ab-tasks-v1"
VERIFY_SCHEMA = "openxref-agent-workflow-ab-report-verification-v1"
OLD_REPORT_SCHEMA = "openxref-mcp-real-project-workflow-benchmark-v1"
TASK_IDS = ["search_select_file_xref", "prefix_location_file_refs_exact_pages"]
ARM_IDS = ["http", "context"]
EXPECTED_WORKFLOW_ARMS = {
    "search_select_file_xref": {
        "http": {
            "requests": 3,
            "dependent_phases": 2,
            "phases": [
                {"phase": 1, "parallel": False, "requests": [{"step": "search", "method": "GET", "route": "/api/v1/search", "depends_on": []}]},
                {"phase": 2, "parallel": True, "requests": [
                    {"step": "file", "method": "GET", "route": "/api/v1/file", "depends_on": ["search"]},
                    {"step": "xref", "method": "GET", "route": "/api/v1/xref", "depends_on": ["search"]},
                ]},
            ],
        },
        "context": {
            "requests": 2,
            "dependent_phases": 2,
            "phases": [
                {"phase": 1, "parallel": False, "requests": [{"step": "search", "method": "GET", "route": "/api/v1/search", "depends_on": []}]},
                {"phase": 2, "parallel": False, "requests": [
                    {"step": "context_file_xref", "method": "POST", "route": "/api/v1/context", "depends_on": ["search"], "items": ["file", "xref"]},
                ]},
            ],
        },
    },
    "prefix_location_file_refs_exact_pages": {
        "http": {
            "requests": 5,
            "dependent_phases": 4,
            "phases": [
                {"phase": 1, "parallel": False, "requests": [{"step": "prefix", "method": "GET", "route": "/api/v1/symbols/name-prefix", "depends_on": []}]},
                {"phase": 2, "parallel": False, "requests": [{"step": "location", "method": "GET", "route": "/api/v1/symbols/location", "depends_on": ["prefix"]}]},
                {"phase": 3, "parallel": True, "requests": [
                    {"step": "file", "method": "GET", "route": "/api/v1/file", "depends_on": ["location"]},
                    {"step": "refs_page1", "method": "GET", "route": "/api/v1/refs", "depends_on": ["location"]},
                ]},
                {"phase": 4, "parallel": False, "requests": [{"step": "refs_page2", "method": "GET", "route": "/api/v1/refs", "depends_on": ["refs_page1"]}]},
            ],
        },
        "context": {
            "requests": 4,
            "dependent_phases": 4,
            "phases": [
                {"phase": 1, "parallel": False, "requests": [{"step": "prefix", "method": "GET", "route": "/api/v1/symbols/name-prefix", "depends_on": []}]},
                {"phase": 2, "parallel": False, "requests": [
                    {"step": "context_symbol_location", "method": "POST", "route": "/api/v1/context", "depends_on": ["prefix"], "items": ["symbol_location"]},
                ]},
                {"phase": 3, "parallel": False, "requests": [
                    {"step": "context_file_refs_page1", "method": "POST", "route": "/api/v1/context", "depends_on": ["context_symbol_location"], "items": ["file", "refs"]},
                ]},
                {"phase": 4, "parallel": False, "requests": [
                    {"step": "context_refs_page2", "method": "POST", "route": "/api/v1/context", "depends_on": ["context_file_refs_page1"], "items": ["refs"]},
                ]},
            ],
        },
    },
}
EXPECTED_REQUESTS = {(tid, arm): EXPECTED_WORKFLOW_ARMS[tid][arm]["requests"] for tid in TASK_IDS for arm in ARM_IDS}
EXPECTED_PHASES = {(tid, arm): EXPECTED_WORKFLOW_ARMS[tid][arm]["dependent_phases"] for tid in TASK_IDS for arm in ARM_IDS}
EXPECTED_VALIDATION_STEPS = [
    ("search_select_file_xref", "search"),
    ("search_select_file_xref", "file"),
    ("search_select_file_xref", "xref"),
    ("prefix_location_file_refs_exact_pages", "prefix"),
    ("prefix_location_file_refs_exact_pages", "location"),
    ("prefix_location_file_refs_exact_pages", "file"),
    ("prefix_location_file_refs_exact_pages", "refs_page1"),
    ("prefix_location_file_refs_exact_pages", "refs_page2"),
]
TIMING_NOISE_THRESHOLD_MS = 10.0
TIMING_EXCLUSION_POLICY = "none; all measured samples are retained and included in task_ms/p50/p95; noisy_scheduling is a comparability flag only"
EXPECTED_TIMING_POLICY = {
    "threshold_ms": TIMING_NOISE_THRESHOLD_MS,
    "noise_metric": "sum(phase.completion_latency_ms) + workflow_overhead_ms (scheduling/thread-completion/post-response bookkeeping outside individual HTTP exchanges)",
    "classification": {
        "normal": "scheduling_noise_ms <= threshold_ms",
        "noisy_scheduling": "scheduling_noise_ms > threshold_ms",
    },
    "hard_rejection": False,
    "exclusion_policy": TIMING_EXCLUSION_POLICY,
    "task_ms_boundary": "workflow_started_ms (0) through workflow_ended_ms; equals last_phase_completed_ms + workflow_overhead_ms; phase.completed_ms records actual completion after the phase HTTP/thread executor returns",
    "no_time_disguised_as_request": "HTTP exchange times stay within their phase [started_ms, ended_ms]; phase.completion_latency_ms and workflow_overhead_ms separately account for scheduling/thread-completion/post-response time without hiding it inside a request",
}
# Patterns assembled from fragments so source files themselves do not embed
# private host/temp absolute paths.
HOST_PATH_PATTERNS = [
    re.compile(r"(?i)[a-z]:[\\/]+" + "Us" + "ers" + r"[\\/]"),
    re.compile("/ho" + "me/" + "run" + "ner(?:/|$)"),
    re.compile("/Us" + "ers/" + "run" + "ner(?:/|$)"),
    re.compile("/mnt/[a-z]/" + "Us" + "ers/", re.IGNORECASE),
    re.compile(r"(?i)" + "App" + "Data" + r"[\\/]+" + "Lo" + "cal" + r"[\\/]+" + "Te" + "mp"),
]


class VerifyError(Exception):
    def __init__(self, code: str, message: str, details: Any = None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.details = details


def require(cond: bool, code: str, message: str, details: Any = None) -> None:
    if not cond:
        raise VerifyError(code, message, details)


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def sha256_json(value: Any) -> str:
    return hashlib.sha256(
        json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
    ).hexdigest()


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def median_value(values: list[float]) -> float:
    ordered = sorted(values)
    mid = len(ordered) // 2
    return ordered[mid] if len(ordered) % 2 == 1 else (ordered[mid - 1] + ordered[mid]) / 2.0


def p50_value(values: list[float]) -> float:
    return round(median_value([round(float(v), 3) for v in values]), 3)


def p95_value(values: list[float]) -> float:
    ordered = sorted(round(float(v), 3) for v in values)
    if not ordered:
        return 0.0
    idx = max(0, min(len(ordered) - 1, math.ceil(0.95 * len(ordered)) - 1))
    return ordered[idx]


def approx(a: Any, b: Any, tol: float = 0.002) -> bool:
    return isinstance(a, (int, float)) and not isinstance(a, bool) and isinstance(b, (int, float)) and not isinstance(b, bool) and abs(float(a) - float(b)) <= tol


def require_dict(value: Any, code: str, label: str) -> dict[str, Any]:
    require(isinstance(value, dict), code, f"{label} must be an object", value)
    return value


def require_list(value: Any, code: str, label: str) -> list[Any]:
    require(isinstance(value, list), code, f"{label} must be a list", value)
    return value


def require_int(value: Any, code: str, label: str, minimum: int | None = None) -> int:
    require(isinstance(value, int) and not isinstance(value, bool), code, f"{label} must be an integer", value)
    if minimum is not None:
        require(value >= minimum, code, f"{label} must be >= {minimum}", value)
    return value


def require_number(value: Any, code: str, label: str, minimum: float | None = None) -> float:
    require(isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(float(value)), code, f"{label} must be a finite number", value)
    if minimum is not None:
        require(float(value) >= minimum, code, f"{label} must be >= {minimum}", value)
    return float(value)


def require_hex(value: Any, length: int, code: str, label: str) -> str:
    require(isinstance(value, str) and len(value) == length and all(c in "0123456789abcdef" for c in value),
            code, f"{label} must be {length} lowercase hex", value)
    return value


# ---------------------------------------------------------------------------
# Frozen manifest / oracle validation (cross-checked with pinned manifest golden).
# ---------------------------------------------------------------------------

def validate_manifest(tasks_doc: Any, corpus_manifest: Any) -> None:
    tasks_doc = require_dict(tasks_doc, "schema_error", "tasks manifest")
    corpus_manifest = require_dict(corpus_manifest, "corpus_mismatch", "corpus manifest")
    require(tasks_doc.get("schema") == TASK_SCHEMA, "schema_error", "unexpected task manifest schema")
    corpus = require_dict(tasks_doc.get("corpus"), "schema_error", "tasks.corpus")
    expected_corpus = require_dict(corpus_manifest.get("corpus"), "corpus_mismatch", "corpus_manifest.corpus")
    require(corpus.get("commit") == expected_corpus["commit"], "corpus_mismatch", "task manifest commit differs")
    require(corpus.get("repository") == expected_corpus["repository"], "corpus_mismatch", "task manifest repository differs")
    require(corpus.get("slice_paths") == [e["path"] for e in expected_corpus["files"]], "corpus_mismatch", "task manifest slice paths differ")
    require(corpus.get("file_count") == len(expected_corpus["files"]), "corpus_mismatch", "task manifest file count differs")
    require(corpus.get("total_bytes") == sum(e["bytes"] for e in expected_corpus["files"]), "corpus_mismatch", "task manifest total bytes differs")
    require(corpus.get("digest_sha256") == expected_corpus["digest_sha256"], "corpus_mismatch", "task manifest digest differs")
    extra = require_dict(corpus.get("generation_b_extra_file"), "corpus_mismatch", "generation_b_extra_file")
    require(extra.get("path") == "kernel/sched/rt.c" and extra.get("bytes") == 71618 and
            extra.get("sha256") == "7ce06c71ee32631462e305b2055db6add0d31bc278a50f0ab05fa77ed2d1fcb1" and
            extra.get("git_blob_sha1") == "172c588de54270be8a402908dc6343681a91ded7",
            "corpus_mismatch", "generation B rt.c pinned hash metadata invalid")
    require(isinstance(corpus.get("language_coverage"), str) and "C source" in corpus["language_coverage"] and "L1" in corpus["language_coverage"],
            "corpus_mismatch", "task manifest language coverage missing")
    tasks = require_list(tasks_doc.get("tasks"), "schema_error", "tasks")
    require([t.get("id") for t in tasks] == TASK_IDS, "task_set_mismatch", "task manifest ids differ from frozen set")
    golden = {g["id"]: g for g in corpus_manifest.get("golden", [])}
    by_id = {t["id"]: t for t in tasks}
    for task in tasks:
        require(task.get("expected_status") == "success", "schema_error", f"invalid expected_status for {task.get('id')}")
        require(isinstance(task.get("expected_classification"), str) and task["expected_classification"], "schema_error", f"missing classification for {task.get('id')}")
        require(isinstance(task.get("evidence_class"), str) and task["evidence_class"], "schema_error", f"missing evidence_class for {task.get('id')}")
        oracle = require_dict(task.get("oracle"), "schema_error", f"missing oracle for {task.get('id')}")
        workflow = require_dict(task.get("workflow"), "schema_error", f"missing workflow for {task.get('id')}")
        arm_defs = require_dict(workflow.get("arms"), "schema_error", f"missing workflow.arms for {task.get('id')}")
        require(set(arm_defs) == set(ARM_IDS), "schema_error", f"workflow arms mismatch for {task.get('id')}")
        for arm in ARM_IDS:
            require(arm_defs[arm] == EXPECTED_WORKFLOW_ARMS[task["id"]][arm], "truth_mismatch",
                    f"{task['id']}: workflow arms differ from frozen equivalence/count definition")

    # ---- Task 1: raw literal hits, selected candidate, golden, window, xref target ----
    t1_task = by_id["search_select_file_xref"]
    t1 = t1_task["oracle"]
    params1 = require_dict(t1_task["workflow"].get("params"), "schema_error", "task1 workflow.params")
    require(params1.get("query") == {"q": "detach_tasks", "limit": 100}, "truth_mismatch", "task1 frozen query/limit mismatch")
    require(params1.get("window_policy", {}).get("start_offset") == -4 and params1.get("window_policy", {}).get("end_offset") == 8,
            "truth_mismatch", "task1 window policy mismatch")
    rule1 = require_dict(params1.get("selection_rule"), "truth_mismatch", "task1 selection rule")
    require(rule1.get("rule_id") == "unique_static_int_detach_tasks_definition" and
            rule1.get("text_regex") == "^\\s*static\\s+int\\s+detach_tasks\\s*\\(" and
            rule1.get("symbol_slice") == "detach_tasks" and rule1.get("require_complete") is True and
            rule1.get("require_not_truncated") is True and rule1.get("require_next_offset_null") is True and
            "without selecting from oracle" in str(rule1.get("rule_text", "")).lower(),
            "truth_mismatch", "task1 adaptive selection rule mismatch")
    search = require_dict(t1.get("search"), "truth_mismatch", "task1 oracle.search")
    require(search.get("q") == "detach_tasks" and search.get("limit") == 100 and search.get("complete") is True and
            search.get("truncated") is False and search.get("next_offset") is None, "truth_mismatch", "task1 search oracle flags mismatch")
    hits = require_list(search.get("hits"), "truth_mismatch", "task1 oracle.search.hits")
    require(len(hits) == 7 and sha256_json(hits) == search.get("hits_sha256"), "truth_mismatch", "task1 search hits sha/count mismatch")
    for h in hits:
        require(h.get("kind") == "match" and isinstance(h.get("text"), str) and h.get("highlight_start") == h.get("start_character") and
                h.get("highlight_end") == h.get("end_character") and h.get("start_line") == h.get("end_line") and
                h["text"][h["start_character"]:h["end_character"]] == "detach_tasks",
                "truth_mismatch", "task1 search hit internal raw literal mismatch", h)
    sel_rule_result = _select_search_candidate({"complete": True, "truncated": False, "next_offset": None, "hits": hits}, rule1, "truth_mismatch")
    osel = require_dict(t1.get("selected_candidate"), "truth_mismatch", "task1 selected_candidate")
    for key in ("path", "line0", "line1", "character", "start_character", "end_character", "start_byte", "end_byte", "text"):
        require(sel_rule_result.get(key) == osel.get(key), "truth_mismatch", f"task1 selected_candidate.{key} mismatch")
    require(sha256_text(osel.get("line_text", "")) == osel.get("line_sha256") and
            osel["line_text"][osel["start_character"]:osel["end_character"]] == "detach_tasks", "truth_mismatch", "task1 selected raw line/slice mismatch")
    g_det = golden.get("migration.detach_tasks.def")
    require(isinstance(g_det, dict), "truth_mismatch", "manifest golden missing migration.detach_tasks.def")
    require((osel["path"], osel["line0"], osel["line1"], osel["start_character"], osel["end_character"], osel["start_byte"], osel["end_byte"]) ==
            (g_det["path"], g_det["line0"], g_det["line0"] + 1, g_det["start_character"], g_det["end_character"], g_det["start_byte"], g_det["end_byte"]),
            "truth_mismatch", "task1 selected candidate does not match pinned manifest golden")
    fw = require_dict(t1.get("file_window"), "truth_mismatch", "task1 file_window")
    require(fw.get("path") == osel["path"] and fw.get("requested_start_line") == osel["line0"] - 4 and
            fw.get("requested_end_line") == osel["line0"] + 8 and fw.get("returned_start_line") == fw.get("requested_start_line") and
            fw.get("returned_end_line") == fw.get("requested_end_line") and fw.get("total_lines") == 13684,
            "truth_mismatch", "task1 file window policy fields mismatch")
    lines1 = require_list(fw.get("lines"), "truth_mismatch", "task1 file_window.lines")
    require(len(lines1) == 12 and sha256_json(lines1) == fw.get("lines_sha256") and
            lines1[osel["line0"] - fw["requested_start_line"]] == osel["line_text"], "truth_mismatch", "task1 file window lines sha/alignment mismatch")
    xp = require_dict(t1.get("xref_point"), "truth_mismatch", "task1 xref_point")
    require((xp.get("path"), xp.get("line0"), xp.get("character")) == (osel["path"], osel["line0"], osel["start_character"]) and
            xp.get("expected_status") == "resolved" and xp.get("expected_via_reference") is False and
            xp.get("expected_candidates_truncated") is False and xp.get("expected_candidate_count") == 1,
            "truth_mismatch", "task1 xref point oracle mismatch")
    et = require_dict(xp.get("expected_target"), "truth_mismatch", "task1 expected_target")
    require((et.get("path"), et.get("line0"), et.get("line1"), et.get("start_character"), et.get("end_character"), et.get("start_byte"), et.get("end_byte")) ==
            (g_det["path"], g_det["line0"], g_det["line0"] + 1, g_det["start_character"], g_det["end_character"], g_det["start_byte"], g_det["end_byte"]),
            "truth_mismatch", "task1 xref expected target does not match pinned manifest golden")
    require(et.get("name") == "detach_tasks" and et.get("kind") == "function" and et.get("scheme") == "l1" and
            et.get("role") == g_det["expected_role"] and et.get("origins") == ["l1"] and
            et.get("confidence") == "heuristic" and et.get("confidence_scope") == "current",
            "truth_mismatch", "task1 xref target identity/L1 heuristic labels mismatch")
    require("l1" in str(xp.get("semantic_scope", "")).lower() and "not" in str(xp.get("semantic_scope", "")).lower(),
            "truth_mismatch", "task1 xref semantic scope must explicitly limit L1 heuristic evidence")

    # ---- Task 2: prefix identity, location/file window, exact_path v2 refs pages ----
    t2_task = by_id["prefix_location_file_refs_exact_pages"]
    t2 = t2_task["oracle"]
    params2 = require_dict(t2_task["workflow"].get("params"), "schema_error", "task2 workflow.params")
    require(params2.get("prefix") == {"prefix": "sugov_update_single_freq", "limit": 20}, "truth_mismatch", "task2 frozen prefix/limit mismatch")
    require(params2.get("window_policy", {}).get("start_offset") == -2 and params2.get("window_policy", {}).get("end_offset") == 6,
            "truth_mismatch", "task2 window policy mismatch")
    refs_spec = require_dict(params2.get("refs"), "truth_mismatch", "task2 refs policy")
    require(refs_spec.get("limit") == 1 and refs_spec.get("pages") == 2 and
            refs_spec.get("exact_path_from") == "location.path" and "exact_path" not in refs_spec and
            "cursor" in str(refs_spec.get("cursor_policy", "")).lower(), "truth_mismatch", "task2 refs exact_path v2 cursor policy mismatch")
    rule2 = require_dict(params2.get("selection_rule"), "truth_mismatch", "task2 selection rule")
    require(rule2.get("rule_id") == "unique_exact_l1_function_candidate" and rule2.get("require_not_truncated") is True and
            rule2.get("exact_fields") == {"name": "sugov_update_single_freq", "scheme": "l1", "kind": "function"} and
            rule2.get("auto_selected") is False, "truth_mismatch", "task2 selection rule mismatch")
    pref = require_dict(t2.get("prefix"), "truth_mismatch", "task2 oracle.prefix")
    require(pref.get("candidate_identity") == {"name": "sugov_update_single_freq", "scheme": "l1", "kind": "function", "lang": "c", "container": None} and
            pref.get("expected_candidate_count") == 1 and pref.get("auto_selected") is False and pref.get("limit") == 20,
            "truth_mismatch", "task2 prefix candidate identity oracle mismatch")
    loc = require_dict(t2.get("location"), "truth_mismatch", "task2 oracle.location")
    u = require_dict(loc.get("utf16"), "truth_mismatch", "task2 location utf16")
    require(sha256_text(u.get("line_text", "")) == u.get("line_sha256") and
            u["line_text"][u["start_character"]:u["end_character"]] == "sugov_update_single_freq", "truth_mismatch", "task2 location raw line/slice mismatch")
    g_loc = golden.get("schedutil.sugov_update_single_freq.def")
    require(isinstance(g_loc, dict), "truth_mismatch", "manifest golden missing schedutil.sugov_update_single_freq.def")
    require((loc.get("path"), u.get("line0"), u.get("line1"), u.get("start_character"), u.get("end_character"), loc.get("start_byte"), loc.get("end_byte"), loc.get("role"), loc.get("status")) ==
            (g_loc["path"], g_loc["line0"], g_loc["line0"] + 1, g_loc["start_character"], g_loc["end_character"], g_loc["start_byte"], g_loc["end_byte"], g_loc["expected_role"], "located"),
            "truth_mismatch", "task2 location does not match pinned manifest golden")
    require(loc.get("raw_line1") == u["line1"] and loc.get("raw_col1") == u["start_character"] + 1 and
            loc.get("raw_end_line1") == u["line1"] and loc.get("raw_end_col1") == u["end_character"] + 1,
            "truth_mismatch", "task2 location raw/UTF-16 coordinate mapping mismatch")
    fw2 = require_dict(t2.get("file_window"), "truth_mismatch", "task2 file_window")
    require(fw2.get("path") == loc["path"] and fw2.get("requested_start_line") == u["line0"] - 2 and fw2.get("requested_end_line") == u["line0"] + 6 and
            fw2.get("returned_start_line") == fw2.get("requested_start_line") and fw2.get("returned_end_line") == fw2.get("requested_end_line") and
            fw2.get("total_lines") == 914, "truth_mismatch", "task2 file window fields mismatch")
    lines2 = require_list(fw2.get("lines"), "truth_mismatch", "task2 file_window.lines")
    require(len(lines2) == 8 and sha256_json(lines2) == fw2.get("lines_sha256") and
            lines2[u["line0"] - fw2["requested_start_line"]] == u["line_text"], "truth_mismatch", "task2 file window lines sha/alignment mismatch")
    refs = require_dict(t2.get("refs"), "truth_mismatch", "task2 oracle.refs")
    require(refs.get("exact_path") == loc["path"] and refs.get("limit") == 1 and refs.get("pages") == 2 and
            refs.get("cursor_version") == 2 and refs.get("total") == 2, "truth_mismatch", "task2 refs oracle policy mismatch")
    ref_list = require_list(refs.get("references"), "truth_mismatch", "task2 refs.references")
    require(len(ref_list) == 2, "truth_mismatch", "task2 refs references count mismatch")
    for i, (ref, gid) in enumerate(zip(ref_list, ["schedutil.sugov_update_single_freq.direct_call", "schedutil.sugov_update_single_freq.function_pointer_assignment"])):
        gg = golden.get(gid)
        require(isinstance(gg, dict), "truth_mismatch", f"manifest golden missing {gid}")
        require(sha256_text(ref.get("line_text", "")) == ref.get("line_sha256") and
                ref["line_text"][ref["start_character"]:ref["end_character"]] == "sugov_update_single_freq",
                "truth_mismatch", f"task2 ref[{i}] raw line/slice mismatch")
        require((ref.get("path"), ref.get("line0"), ref.get("line1"), ref.get("start_character"), ref.get("end_character"), ref.get("start_byte"), ref.get("end_byte")) ==
                (gg["path"], gg["line0"], gg["line0"] + 1, gg["start_character"], gg["end_character"], gg["start_byte"], gg["end_byte"]),
                "truth_mismatch", f"task2 ref[{i}] does not match pinned manifest golden")
        require(ref.get("origins") == ["l1"] and ref.get("kind") in {"call", "reference"}, "truth_mismatch", f"task2 ref[{i}] L1 heuristic labels mismatch")
    p1 = require_dict(refs.get("page1"), "truth_mismatch", "task2 refs.page1")
    p2 = require_dict(refs.get("page2"), "truth_mismatch", "task2 refs.page2")
    require(p1.get("complete") is False and p1.get("terminal") is False and p1.get("evidence_complete") is True and
            p1.get("evidence_budget_reached") is False and p1.get("next_cursor_present") is True and p1.get("next_cursor_version") == 2 and
            p1.get("returned_references") == 1, "truth_mismatch", "task2 page1 oracle flags mismatch")
    require(p2.get("complete") is True and p2.get("terminal") is True and p2.get("evidence_complete") is True and
            p2.get("evidence_budget_reached") is False and p2.get("next_cursor") is None and p2.get("next_cursor_version") is None and
            p2.get("returned_references") == 1, "truth_mismatch", "task2 page2 oracle flags mismatch")


# ---------------------------------------------------------------------------
# Selection/window/cursor mirror independent of report claims (strict checks).
# ---------------------------------------------------------------------------

def _select_search_candidate(body: dict[str, Any], rule: dict[str, Any], code: str) -> dict[str, Any]:
    require(isinstance(body, dict) and isinstance(body.get("hits"), list), code, "search response missing hits")
    if rule.get("require_complete"):
        require(body.get("complete") is True, code, "search response not complete")
    if rule.get("require_not_truncated"):
        require(body.get("truncated") is False, code, "search response truncated")
    if rule.get("require_next_offset_null"):
        require(body.get("next_offset") is None, code, "search response has next_offset")
    pattern = re.compile(rule["text_regex"])
    matched = []
    for hit in body["hits"]:
        if not isinstance(hit, dict) or hit.get("kind") != rule.get("match_kind", "match"):
            continue
        text = hit.get("text")
        sc, ec = hit.get("start_character"), hit.get("end_character")
        if not isinstance(text, str) or not isinstance(sc, int) or not isinstance(ec, int) or sc < 0 or ec < sc or ec > len(text):
            continue
        if pattern.search(text) and text[sc:ec] == rule["symbol_slice"]:
            matched.append(hit)
    require(len(matched) == 1, code, "fixed search selection rule must match exactly one hit", len(matched))
    hit = matched[0]
    char_field = rule.get("point_character_field", "highlight_start")
    require(isinstance(hit.get(char_field), int) and isinstance(hit.get("start_line"), int) and isinstance(hit.get("path"), str),
            code, "selected hit missing required coordinate fields", hit)
    return {
        "rule_id": rule.get("rule_id"),
        "matched_hit_count": 1,
        "path": hit["path"],
        "line0": hit["start_line"],
        "line1": hit["start_line"] + 1,
        "character": hit[char_field],
        "start_character": hit["start_character"],
        "end_character": hit["end_character"],
        "start_byte": hit["start_byte"],
        "end_byte": hit["end_byte"],
        "text": hit["text"],
        "kind": hit["kind"],
    }


def _select_prefix_candidate(body: dict[str, Any], rule: dict[str, Any], code: str) -> dict[str, Any]:
    require(isinstance(body, dict) and isinstance(body.get("entries"), list), code, "prefix response missing entries")
    if rule.get("require_not_truncated"):
        require(body.get("truncated") is False, code, "prefix response truncated")
    exact = rule.get("exact_fields", {})
    matched = [e for e in body["entries"] if isinstance(e, dict) and all(e.get(k) == v for k, v in exact.items())]
    require(len(matched) == 1, code, "fixed prefix selection rule must match exactly one candidate", len(matched))
    entry = matched[0]
    sid = entry.get("symbol_id")
    require(isinstance(sid, int) and not isinstance(sid, bool) and sid > 0, code, "selected candidate missing positive symbol_id", entry)
    return {
        "rule_id": rule.get("rule_id"),
        "matched_entry_count": 1,
        "symbol_id": sid,
        "name": entry.get("name"),
        "scheme": entry.get("scheme"),
        "kind": entry.get("kind"),
        "lang": entry.get("lang"),
        "container": entry.get("container"),
        "auto_selected": False,
    }


def _derive_window(line0: int, policy: dict[str, Any], code: str) -> tuple[int, int]:
    require(isinstance(line0, int) and not isinstance(line0, bool) and line0 >= 0, code, "invalid selected line0")
    start = max(0, line0 + int(policy["start_offset"]))
    end = line0 + int(policy["end_offset"])
    require(end > start, code, "invalid derived file window")
    return start, end


def _decode_exact_cursor(cursor: Any, expected: dict[str, Any] | None, code: str) -> dict[str, Any]:
    require(isinstance(cursor, str) and cursor.startswith("refs1:"), code, "cursor is not a refs1: token")
    try:
        payload = json.loads(bytes.fromhex(cursor[len("refs1:"):]).decode("utf-8"))
    except Exception as exc:
        raise VerifyError(code, f"cursor is not valid hex/JSON: {exc}")
    require(isinstance(payload, dict), code, "cursor payload is not an object")
    require(payload.get("v") == 2, code, "cursor is not an exact_path v2 cursor", payload.get("v"))
    require(isinstance(payload.get("exact_path"), str) and payload["exact_path"], code, "cursor missing exact_path")
    if expected:
        for key in ("snapshot_id", "symbol_id", "exact_path"):
            if key in expected:
                require(payload.get(key) == expected[key], code, f"cursor {key} binding mismatch",
                        {"expected": expected[key], "actual": payload.get(key)})
    return payload


CONTEXT_TOP_FIELDS = {"schema_version", "snapshot_id", "items", "complete", "partial_reason", "limit_status", "response_bytes", "work"}
CONTEXT_WORK_FIELDS_LEGACY = {
    "items_requested", "items_processed", "successful_items", "failed_items", "skipped_items",
    "file_items_ok", "xref_items_ok", "refs_items_ok", "relationships_items_ok",
    "search_items_ok", "symbol_location_items_ok", "file_bytes_read", "budget",
}
CONTEXT_WORK_FIELDS_NEIGHBORHOOD = CONTEXT_WORK_FIELDS_LEGACY | {"relationship_neighborhood_items_ok"}
CONTEXT_WORK_FIELDS = CONTEXT_WORK_FIELDS_NEIGHBORHOOD | {"symbol_details_items_ok"}
CONTEXT_BUDGET = {"items": 16, "request_bytes": 262144, "response_bytes": 2097152, "work_file_bytes": 8388608, "deadline_ms": 5000}
CONTEXT_KINDS = ("file", "xref", "refs", "relationships", "search", "symbol_location", "relationship_neighborhood", "symbol_details")
CONTEXT_LIMIT_CONSTANTS = {"deadline": 5000, "request_work_bytes": 8388608, "response_bytes": 2097152}
CONTEXT_ITEM_ERROR_CODES = {
    "bad_request", "not_found", "internal", "busy", "snapshot_mismatch",
    "relationship_origin_index_missing", "refs_exact_path_unavailable",
    "symbol_location_limit_exceeded", "symbol_details_output_byte_budget_too_small",
    "response_too_large", "request_too_large",
    "batch_limit_exceeded", "batch_deadline_exceeded",
}
CONTEXT_NO_LIMIT_STATUS = {"hit": False, "kind": None, "limit": None, "used": None}
CONTEXT_EXPECTED_KINDS = {
    "context_file_xref": ["file", "xref"],
    "context_symbol_location": ["symbol_location"],
    "context_file_refs_page1": ["file", "refs"],
    "context_refs_page2": ["refs"],
}


def _ctx_int(value: Any, label: str, minimum: int = 0, maximum: int | None = None) -> int:
    require(isinstance(value, int) and not isinstance(value, bool), "context_batch_invalid",
            f"{label} must be an integer", value)
    require(value >= minimum and (maximum is None or value <= maximum), "context_batch_invalid",
            f"{label} out of range", {"value": value, "minimum": minimum, "maximum": maximum})
    return value


def _validate_context_item_error(error: Any, label: str) -> None:
    require(isinstance(error, dict), "context_batch_invalid", f"{label} error must be an object")
    extra = set(error) - {"error", "code", "retryable", "limit"}
    require(not extra and {"error", "code", "retryable"} <= set(error), "context_batch_invalid",
            f"{label} error has missing/extra fields", {"keys": sorted(error)})
    require(isinstance(error.get("error"), str), "context_batch_invalid", f"{label} error.error must be a string")
    code = error.get("code")
    require(code in CONTEXT_ITEM_ERROR_CODES, "context_batch_invalid", f"{label} error.code invalid", {"code": code})
    require(isinstance(error.get("retryable"), bool), "context_batch_invalid", f"{label} error.retryable must be bool")
    limit = error.get("limit")
    if "limit" in error:
        require(isinstance(limit, dict) and set(limit) == {"kind", "limit", "used"}, "context_batch_invalid",
                f"{label} error.limit must be closed kind,limit,used")
        require(limit.get("kind") in CONTEXT_LIMIT_CONSTANTS, "context_batch_invalid",
                f"{label} error.limit.kind invalid", {"kind": limit.get("kind")})
        _ctx_int(limit.get("limit"), f"{label}.limit.limit", 0)
        _ctx_int(limit.get("used"), f"{label}.limit.used", 0)
    if code == "batch_limit_exceeded":
        require(error.get("retryable") is False and isinstance(limit, dict), "context_batch_invalid",
                f"{label}: batch_limit_exceeded requires retryable=false and limit object")
        require(limit.get("kind") in {"request_work_bytes", "response_bytes"}, "context_batch_invalid",
                f"{label}: batch_limit_exceeded limit.kind invalid")
        expected_limit = CONTEXT_LIMIT_CONSTANTS[limit["kind"]]
        require(limit.get("limit") == expected_limit and limit.get("used", -1) <= expected_limit,
                "context_batch_invalid", f"{label}: batch_limit_exceeded limit/used inconsistent with fixed batch limit")
    elif code == "batch_deadline_exceeded":
        require(error.get("retryable") is True and isinstance(limit, dict), "context_batch_invalid",
                f"{label}: batch_deadline_exceeded requires retryable=true and limit object")
        require(limit.get("kind") == "deadline" and limit.get("limit") == CONTEXT_LIMIT_CONSTANTS["deadline"],
                "context_batch_invalid", f"{label}: batch_deadline_exceeded limit.kind/limit must be deadline/5000")


def _validate_context_batch_envelope(parsed: Any, expected_kinds: list[str], pin: str,
                                     raw_len: int) -> dict[str, Any]:
    require(isinstance(parsed, dict), "context_batch_invalid", "context response must be a JSON object")
    require(set(parsed) == CONTEXT_TOP_FIELDS, "context_batch_invalid",
            "context response top-level fields differ from closed contract",
            {"missing": sorted(CONTEXT_TOP_FIELDS - set(parsed)), "extra": sorted(set(parsed) - CONTEXT_TOP_FIELDS)})
    require(parsed.get("schema_version") == 1 and not isinstance(parsed.get("schema_version"), bool),
            "context_batch_invalid", "context schema_version must be 1", parsed.get("schema_version"))
    require(parsed.get("snapshot_id") == pin, "pin_mismatch",
            "context response snapshot_id does not match confirmed pin",
            {"expected": pin, "actual": parsed.get("snapshot_id")})
    complete = parsed.get("complete")
    require(isinstance(complete, bool), "context_batch_invalid", "context complete must be boolean")
    partial_reason = parsed.get("partial_reason")
    if complete:
        require(partial_reason is None, "context_batch_invalid", "complete=true context batch requires partial_reason=null")
    else:
        require(isinstance(partial_reason, str) and bool(partial_reason), "context_batch_invalid",
                "complete=false context batch requires non-empty partial_reason")
    limit_status = parsed.get("limit_status")
    require(isinstance(limit_status, dict) and set(limit_status) == {"hit", "kind", "limit", "used"},
            "context_batch_invalid", "context limit_status must be closed {hit,kind,limit,used}")
    hit = limit_status.get("hit")
    require(isinstance(hit, bool), "context_batch_invalid", "limit_status.hit must be boolean")
    if complete:
        require(limit_status == CONTEXT_NO_LIMIT_STATUS, "context_batch_invalid",
                "complete=true context batch requires limit_status hit=false with all null details")
    else:
        require(hit is True, "context_batch_invalid", "complete=false context batch requires limit_status.hit=true")
        kind = limit_status.get("kind")
        require(kind in CONTEXT_LIMIT_CONSTANTS, "context_batch_invalid", "limit_status.kind invalid", {"kind": kind})
        expected_limit = CONTEXT_LIMIT_CONSTANTS[kind]
        require(limit_status.get("limit") == expected_limit and not isinstance(limit_status.get("limit"), bool),
                "context_batch_invalid", "limit_status.limit does not match fixed batch constant",
                {"kind": kind, "expected": expected_limit, "actual": limit_status.get("limit")})
        _ctx_int(limit_status.get("used"), "limit_status.used", 0)
        if kind != "deadline":
            require(limit_status["used"] <= expected_limit, "context_batch_invalid",
                    "limit_status.used exceeds fixed batch limit", limit_status)
    response_bytes = _ctx_int(parsed.get("response_bytes"), "context response_bytes", 1, 2097152)
    require(response_bytes == raw_len, "context_batch_invalid",
            "context response_bytes does not equal raw response body length",
            {"response_bytes": response_bytes, "raw_len": raw_len})
    items = parsed.get("items")
    require(isinstance(items, list) and 1 <= len(items) <= 16, "context_batch_invalid", "context items must be 1..16 array")
    require(len(items) == len(expected_kinds), "context_batch_invalid",
            "context items count differs from expected request items",
            {"expected": len(expected_kinds), "actual": len(items)})
    kind_ok = {k: 0 for k in CONTEXT_KINDS}
    for index, (item, expected_kind) in enumerate(zip(items, expected_kinds)):
        require(isinstance(item, dict), "context_batch_invalid", f"context items[{index}] must be an object")
        require(item.get("index") == index and not isinstance(item.get("index"), bool), "context_batch_invalid",
                f"context items[{index}].index mismatch", {"index": item.get("index")})
        require(item.get("kind") == expected_kind, "context_batch_invalid", f"context items[{index}].kind mismatch",
                {"expected": expected_kind, "actual": item.get("kind")})
        ok = item.get("ok")
        require(isinstance(ok, bool), "context_batch_invalid", f"context items[{index}].ok must be boolean")
        if ok:
            require(set(item) == {"index", "kind", "ok", "data"} and isinstance(item.get("data"), dict),
                    "context_batch_invalid", f"context items[{index}] success wrapper invalid")
            kind_ok[expected_kind] += 1
        else:
            require(set(item) == {"index", "kind", "ok", "error"}, "context_batch_invalid",
                    f"context items[{index}] error wrapper invalid")
            _validate_context_item_error(item.get("error"), f"context items[{index}]")
    work = parsed.get("work")
    require(isinstance(work, dict) and set(work) in (CONTEXT_WORK_FIELDS_LEGACY, CONTEXT_WORK_FIELDS_NEIGHBORHOOD, CONTEXT_WORK_FIELDS),
            "context_batch_invalid", "context work object fields differ from closed contract")
    require(work.get("budget") == CONTEXT_BUDGET, "context_batch_invalid",
            "context work.budget differs from fixed contract constants", work.get("budget"))
    counts = {}
    for key in ("items_requested", "items_processed", "successful_items", "failed_items", "skipped_items",
                "file_items_ok", "xref_items_ok", "refs_items_ok", "relationships_items_ok",
                "search_items_ok", "symbol_location_items_ok"):
        counts[key] = _ctx_int(work.get(key), f"work.{key}", 0, 16)
    for additive in ("relationship_neighborhood_items_ok", "symbol_details_items_ok"):
        if additive in work:
            counts[additive] = _ctx_int(work.get(additive), f"work.{additive}", 0, 16)
        else:
            counts[additive] = 0
    _ctx_int(work.get("file_bytes_read"), "work.file_bytes_read", 0, 8388608)
    require(counts["items_requested"] == len(items), "context_batch_invalid", "work.items_requested must equal len(items)")
    require(counts["successful_items"] + counts["failed_items"] + counts["skipped_items"] == counts["items_requested"],
            "context_batch_invalid", "work partition successful+failed+skipped must equal items_requested")
    require(counts["items_processed"] == counts["successful_items"] + counts["failed_items"],
            "context_batch_invalid", "work.items_processed must equal successful+failed")
    for key, kind in (
        ("file_items_ok", "file"), ("xref_items_ok", "xref"), ("refs_items_ok", "refs"),
        ("relationships_items_ok", "relationships"), ("search_items_ok", "search"),
        ("symbol_location_items_ok", "symbol_location"),
        ("relationship_neighborhood_items_ok", "relationship_neighborhood"),
        ("symbol_details_items_ok", "symbol_details"),
    ):
        require(counts[key] == kind_ok[kind], "context_batch_invalid",
                f"work.{key} must equal successful items of kind {kind}",
                {"declared": counts[key], "actual": kind_ok[kind]})
    require(sum(kind_ok.values()) == counts["successful_items"], "context_batch_invalid",
            "per-kind ok counts must sum to successful_items")
    error_items = len(items) - sum(kind_ok.values())
    require(counts["failed_items"] + counts["skipped_items"] == error_items, "context_batch_invalid",
            "work failed+skipped must equal error item wrappers")
    if complete:
        require(counts["skipped_items"] == 0, "context_batch_invalid", "complete=true requires work.skipped_items=0")
    return {
        "complete": complete,
        "partial_reason": partial_reason,
        "limit_status": limit_status,
        "items": items,
        "work": work,
    }


# ---------------------------------------------------------------------------
# Report helpers.
# ---------------------------------------------------------------------------

def _norm_reference(r: dict[str, Any]) -> dict[str, Any]:
    line0 = r.get("line0")
    return {
        "path": r.get("path"), "line0": line0,
        "line1": (line0 + 1) if isinstance(line0, int) else None,
        "start_character": r.get("start_character"), "end_character": r.get("end_character"),
        "start_byte": r.get("start_byte"), "end_byte": r.get("end_byte"),
        "kind": r.get("kind"), "origins": r.get("origins"),
    }


def _ref_matches(obs: dict[str, Any], oracle: dict[str, Any]) -> bool:
    for key in ("path", "line0", "line1", "start_character", "end_character", "start_byte", "end_byte", "kind", "origins"):
        if obs.get(key) != oracle.get(key):
            return False
    return True


# ---------------------------------------------------------------------------
# Raw response body normalization / binding / path-leak guards.
# ---------------------------------------------------------------------------

def _norm_search(body: dict[str, Any]) -> dict[str, Any]:
    return {
        "snapshot_id": body.get("snapshot_id"),
        "complete": body.get("complete"),
        "truncated": body.get("truncated"),
        "next_offset": body.get("next_offset"),
        "hits": body.get("hits", []),
    }


def _norm_prefix(body: dict[str, Any]) -> dict[str, Any]:
    entries = []
    for e in body.get("entries", []) if isinstance(body.get("entries"), list) else []:
        if isinstance(e, dict):
            entries.append({k: e.get(k) for k in ("symbol_id", "name", "scheme", "kind", "lang", "container")})
    return {
        "snapshot_id": body.get("snapshot_id"),
        "prefix": body.get("prefix"),
        "limit": body.get("limit"),
        "truncated": body.get("truncated"),
        "entries": entries,
    }


def _norm_file(data: dict[str, Any]) -> dict[str, Any]:
    return {
        "snapshot_id": data.get("snapshot_id"),
        "path": data.get("path"),
        "start_line": data.get("start_line"),
        "end_line": data.get("end_line"),
        "total_lines": data.get("total_lines"),
        "lines": data.get("lines", []),
    }


def _norm_location(data: dict[str, Any]) -> dict[str, Any]:
    loc = data.get("location")
    nloc = None
    if isinstance(loc, dict):
        nloc = {k: loc.get(k) for k in ("path", "line", "col", "end_line", "end_col", "start_byte", "end_byte", "role")}
    return {
        "snapshot_id": data.get("snapshot_id"),
        "symbol_id": data.get("symbol_id"),
        "name": data.get("name"),
        "scheme": data.get("scheme"),
        "kind": data.get("kind"),
        "lang": data.get("lang"),
        "container": data.get("container"),
        "status": data.get("status"),
        "location": nloc,
    }


def _norm_loc_fields(x: Any) -> dict[str, Any] | None:
    if not isinstance(x, dict):
        return None
    return {k: x.get(k) for k in ("path", "start_line", "end_line", "start_character", "end_character",
                                   "start_byte", "end_byte", "role", "origins", "confidence", "confidence_scope")}


def _norm_xref(data: dict[str, Any]) -> dict[str, Any]:
    targets = []
    for t in data.get("targets", []) if isinstance(data.get("targets"), list) else []:
        if isinstance(t, dict):
            targets.append({
                "symbol_id": t.get("symbol_id"),
                "name": t.get("name"),
                "kind": t.get("kind"),
                "scheme": t.get("scheme"),
                "role": t.get("role"),
                "origins": t.get("origins"),
                "confidence": t.get("confidence"),
                "confidence_scope": t.get("confidence_scope"),
                "definition": _norm_loc_fields(t.get("definition")),
            })
    return {
        "snapshot_id": data.get("snapshot_id"),
        "status": data.get("status"),
        "via_reference": data.get("via_reference"),
        "candidates_truncated": data.get("candidates_truncated"),
        "candidate_count": data.get("candidate_count"),
        "primary_symbol_id": data.get("primary_symbol_id"),
        "targets": targets,
    }


def _norm_refs_page(data: dict[str, Any], cursor_binding: dict[str, Any]) -> dict[str, Any]:
    cursor = data.get("next_cursor")
    decoded = None
    version = None
    if cursor is not None:
        decoded = _decode_exact_cursor(cursor, cursor_binding, "evidence_mismatch")
        version = decoded.get("v")
    refs = []
    for r in data.get("references", []) if isinstance(data.get("references"), list) else []:
        if isinstance(r, dict):
            line0 = r.get("start_line")
            refs.append({
                "path": r.get("path"),
                "line0": line0,
                "line1": (line0 + 1) if isinstance(line0, int) else None,
                "start_character": r.get("start_character"),
                "end_character": r.get("end_character"),
                "start_byte": r.get("start_byte"),
                "end_byte": r.get("end_byte"),
                "kind": r.get("kind"),
                "origins": r.get("origins"),
            })
    return {
        "snapshot_id": data.get("snapshot_id"),
        "requested_symbol_id": data.get("requested_symbol_id"),
        "exact_path": data.get("exact_path"),
        "limit": data.get("limit"),
        "complete": data.get("complete"),
        "terminal": data.get("terminal"),
        "evidence_complete": data.get("evidence_complete"),
        "evidence_budget_reached": data.get("evidence_budget_reached"),
        "partial_reason": data.get("partial_reason"),
        "next_cursor": cursor,
        "next_cursor_version": version,
        "next_cursor_payload": decoded,
        "references": refs,
    }


def _scan_host_paths(obj: Any, path: str = "report") -> None:
    if isinstance(obj, dict):
        for k, v in obj.items():
            _scan_host_paths(v, f"{path}.{k}")
    elif isinstance(obj, list):
        for i, v in enumerate(obj):
            _scan_host_paths(v, f"{path}[{i}]")
    elif isinstance(obj, str):
        for pattern in HOST_PATH_PATTERNS:
            if pattern.search(obj):
                raise VerifyError("host_path_rejected", "report contains a private/host absolute path or temp artifact path",
                                  {"path": path, "pattern": pattern.pattern})


def _load_raw_response_bodies(report: dict[str, Any]) -> dict[str, dict[str, Any]]:
    raw_map = require_dict(report.get("raw_response_bodies"), "bytes_mismatch", "report.raw_response_bodies")
    out: dict[str, dict[str, Any]] = {}
    for sha, raw_entry in raw_map.items():
        require_hex(sha, 64, "bytes_mismatch", f"raw_response_bodies key {sha!r}")
        entry = require_dict(raw_entry, "bytes_mismatch", f"raw_response_bodies[{sha}]")
        declared_bytes = require_int(entry.get("bytes"), "bytes_mismatch", f"raw_response_bodies[{sha}].bytes", minimum=1)
        encoding = entry.get("encoding")
        require(encoding in {"utf-8", "base64"}, "bytes_mismatch", f"raw_response_bodies[{sha}].encoding invalid", encoding)
        body = entry.get("body")
        require(isinstance(body, str), "bytes_mismatch", f"raw_response_bodies[{sha}].body must be string")
        try:
            if encoding == "utf-8":
                raw = body.encode("utf-8")
            else:
                raw = base64.b64decode(body.encode("ascii"), validate=True)
        except Exception as exc:
            raise VerifyError("bytes_mismatch", f"raw_response_bodies[{sha}] could not decode: {exc}")
        require(len(raw) == declared_bytes, "bytes_mismatch", f"raw_response_bodies[{sha}] byte length mismatch",
                {"declared": declared_bytes, "actual": len(raw)})
        require(sha256_bytes(raw) == sha, "bytes_mismatch", f"raw_response_bodies[{sha}] SHA-256 does not match stored body")
        try:
            parsed = json.loads(raw.decode("utf-8"))
        except Exception as exc:
            raise VerifyError("bytes_mismatch", f"raw_response_bodies[{sha}] is not valid UTF-8 JSON: {exc}")
        require(isinstance(parsed, dict), "bytes_mismatch", f"raw_response_bodies[{sha}] JSON response must be an object")
        canonical = json.dumps(parsed, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        require(raw == canonical, "bytes_mismatch",
                f"raw_response_bodies[{sha}] is not canonical compact JSON wire representation")
        out[sha] = {"raw": raw, "bytes": len(raw), "parsed": parsed}
    return out


def _request_identity(method: str, path: str, params: dict[str, Any]) -> str:
    if method == "GET":
        route = urllib.parse.urlsplit(path).path
        canonical_params = json.dumps(_query_to_str(params), ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        return f"GET {route} {canonical_params}"
    return f"POST {path} " + json.dumps(params, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def _validate_raw_body_references(report: dict[str, Any], bodies: dict[str, dict[str, Any]]) -> None:
    used_hashes: set[str] = set()
    declared_lengths: dict[str, set[int]] = {}
    request_responses: dict[str, tuple[str, int]] = {}

    def check_ref(method: str, path: str, params: dict[str, Any], sha: Any, declared_bytes: Any,
                  label: str) -> None:
        require_hex(sha, 64, "bytes_mismatch", f"{label}.response_body_sha256")
        nbytes = require_int(declared_bytes, "bytes_mismatch", f"{label}.response_body_bytes", minimum=1)
        require(sha in bodies, "bytes_mismatch", f"{label}: raw response body missing for {sha}")
        actual = bodies[sha]["bytes"]
        require(nbytes == actual, "bytes_mismatch", f"{label}: declared response_body_bytes does not match stored raw body",
                {"declared": nbytes, "raw": actual, "sha256": sha})
        declared_lengths.setdefault(sha, set()).add(nbytes)
        used_hashes.add(sha)
        ident = _request_identity(method, path, params)
        existing = request_responses.get(ident)
        if existing is not None:
            require(existing == (sha, nbytes), "deterministic_response_mismatch",
                    "same deterministic same-pin request maps to contradictory response bodies",
                    {"request": ident, "first": existing, "second": [sha, nbytes]})
        else:
            request_responses[ident] = (sha, nbytes)

    tasks = report.get("tasks")
    if isinstance(tasks, list):
        for task in tasks:
            if not isinstance(task, dict):
                continue
            for rep in task.get("repeats", []) if isinstance(task.get("repeats"), list) else []:
                if not isinstance(rep, dict):
                    continue
                arms = rep.get("arms")
                if not isinstance(arms, dict):
                    continue
                for arm_id, arm in arms.items():
                    if not isinstance(arm, dict):
                        continue
                    exs = arm.get("exchanges")
                    if not isinstance(exs, list):
                        continue
                    for i, ex in enumerate(exs):
                        if not isinstance(ex, dict):
                            continue
                        method = ex.get("method")
                        path = ex.get("path")
                        params = ex.get("params")
                        if not isinstance(method, str) or not isinstance(path, str) or not isinstance(params, dict):
                            continue
                        check_ref(method, path, params, ex.get("response_body_sha256"), ex.get("response_body_bytes"),
                                  f"{task.get('id')}.{rep.get('repeat')}.{arm_id}.exchange[{i}]")
    validation = report.get("validation")
    if isinstance(validation, dict) and isinstance(validation.get("steps"), list):
        for i, step in enumerate(validation["steps"]):
            if not isinstance(step, dict):
                continue
            method = step.get("method")
            path = step.get("path")
            params = step.get("params")
            if isinstance(method, str) and isinstance(path, str) and isinstance(params, dict):
                check_ref(method, path, params, step.get("response_body_sha256"), step.get("response_body_bytes"),
                          f"validation.steps[{i}]")
    for sha, lengths in declared_lengths.items():
        require(len(lengths) == 1, "bytes_mismatch", "same SHA-256 declared with multiple response byte lengths",
                {"sha256": sha, "lengths": sorted(lengths)})
    missing = set(bodies) - used_hashes
    require(not missing, "bytes_mismatch", "raw_response_bodies contains unreferenced entries", sorted(missing)[:5])
    referenced_missing = used_hashes - set(bodies)
    require(not referenced_missing, "bytes_mismatch", "referenced raw response bodies missing", sorted(referenced_missing)[:5])


def _validate_arm_raw_bodies(task_id: str, arm_id: str, arm: dict[str, Any], pin: str,
                             bodies: dict[str, dict[str, Any]], label: str) -> dict[str, Any]:
    status = arm.get("status")
    require(status in {"ok", "partial", "failed"}, "schema_error", f"{label}: arm status invalid", status)
    observed = arm.get("observed") if isinstance(arm.get("observed"), dict) else None
    exchanges = require_list(arm.get("exchanges"), "http_count_mismatch", f"{label}.exchanges")
    partial_steps: list[str] = []
    cursor_binding = None
    refs_pages = None
    if status == "ok":
        require(observed is not None, "evidence_mismatch", f"{label}: successful arm missing observed evidence")
        if task_id == "prefix_location_file_refs_exact_pages":
            sel = require_dict(arm.get("selection"), "evidence_mismatch", f"{label}.selection")
            sid = sel.get("symbol_id")
            loc_obs = require_dict(observed.get("location"), "evidence_mismatch", f"{label}.observed.location")
            loc_obj = require_dict(loc_obs.get("location"), "evidence_mismatch", f"{label}.observed.location.location")
            path = loc_obj.get("path")
            require(isinstance(path, str) and isinstance(sid, int), "evidence_mismatch", f"{label}: missing selection/location binding")
            cursor_binding = {"snapshot_id": pin, "symbol_id": sid, "exact_path": path}
            refs_pages = require_list((observed.get("refs") or {}).get("pages"), "evidence_mismatch", f"{label}.observed.refs.pages")

    for ex in exchanges:
        entry = bodies.get(ex.get("response_body_sha256"))
        require(entry is not None, "bytes_mismatch", f"{label}: missing raw response body")
        parsed = entry["parsed"]
        step = ex.get("step")
        if step in CONTEXT_EXPECTED_KINDS:
            envelope = _validate_context_batch_envelope(parsed, CONTEXT_EXPECTED_KINDS[step], pin, entry["bytes"])
            if envelope["complete"] is not True:
                partial_steps.append(step)
                continue
            if status != "ok":
                continue
            require(observed is not None, "evidence_mismatch", f"{label}: missing observed evidence")
            items = envelope["items"]
            require(all(i.get("ok") is True for i in items), "evidence_mismatch",
                    f"{label}: complete context batch in a successful workflow must have all items ok=true")
            data0 = items[0].get("data") or {}
            if step == "context_file_xref":
                require(_norm_file(data0) == observed.get("file") and
                        _norm_xref(items[1].get("data") or {}) == observed.get("xref"),
                        "evidence_mismatch", f"{label}: raw context items do not bind to observed file/xref")
            elif step == "context_symbol_location":
                require(_norm_location(data0) == observed.get("location"), "evidence_mismatch",
                        f"{label}: raw context symbol_location does not bind to observed location")
            elif step == "context_file_refs_page1":
                require(_norm_file(data0) == observed.get("file") and
                        _norm_refs_page(items[1].get("data") or {}, cursor_binding) == refs_pages[0],
                        "evidence_mismatch", f"{label}: raw context file/refs page1 body does not bind to observed evidence")
            elif step == "context_refs_page2":
                require(_norm_refs_page(data0, cursor_binding) == refs_pages[1], "evidence_mismatch",
                        f"{label}: raw context refs page2 body does not bind to observed page2")
            continue
        if status != "ok":
            continue
        require(observed is not None, "evidence_mismatch", f"{label}: missing observed evidence")
        if task_id == "search_select_file_xref":
            if step == "search":
                require(_norm_search(parsed) == observed.get("phase1"), "evidence_mismatch",
                        f"{label}: raw search response does not bind to observed phase1")
            elif step == "file":
                require(parsed.get("snapshot_id") == pin and _norm_file(parsed) == observed.get("file"), "evidence_mismatch",
                        f"{label}: raw file response does not bind to observed file")
            elif step == "xref":
                require(parsed.get("snapshot_id") == pin and _norm_xref(parsed) == observed.get("xref"), "evidence_mismatch",
                        f"{label}: raw xref response does not bind to observed xref")
            else:
                raise VerifyError("http_count_mismatch", f"{label}: unexpected step {step}")
        else:
            if step == "prefix":
                require(_norm_prefix(parsed) == observed.get("phase1"), "evidence_mismatch",
                        f"{label}: raw prefix response does not bind to observed phase1")
            elif step == "location":
                require(parsed.get("snapshot_id") == pin and _norm_location(parsed) == observed.get("location"), "evidence_mismatch",
                        f"{label}: raw location response does not bind to observed location")
            elif step == "file":
                require(parsed.get("snapshot_id") == pin and _norm_file(parsed) == observed.get("file"), "evidence_mismatch",
                        f"{label}: raw file response does not bind to observed file")
            elif step == "refs_page1":
                require(parsed.get("snapshot_id") == pin, "pin_mismatch", f"{label}: raw refs page1 pin mismatch")
                require(_norm_refs_page(parsed, cursor_binding) == refs_pages[0], "evidence_mismatch",
                        f"{label}: raw refs page1 body does not bind to observed page1")
            elif step == "refs_page2":
                require(parsed.get("snapshot_id") == pin, "pin_mismatch", f"{label}: raw refs page2 pin mismatch")
                require(_norm_refs_page(parsed, cursor_binding) == refs_pages[1], "evidence_mismatch",
                        f"{label}: raw refs page2 body does not bind to observed page2")
            else:
                raise VerifyError("http_count_mismatch", f"{label}: unexpected step {step}")
    if status == "ok":
        require(not partial_steps, "evidence_mismatch",
                f"{label}: legal partial/abort context batch cannot be classified as a successful/correct workflow")
    return {"partial_steps": partial_steps}


def _evaluate_arm(task_id: str, arm: dict[str, Any], oracle: dict[str, Any], pin: str,
                  workflow_spec: dict[str, Any]) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    extra = False
    missing = False
    returned_refs = 0
    correct_refs = 0

    def add(cid: str, cond: bool) -> None:
        checks.append({"id": cid, "matched": bool(cond)})

    if arm.get("status") == "partial":
        return {"checks": [], "category": "partial", "returned": 0, "correct": 0}
    if arm.get("status") != "ok" or not isinstance(arm.get("observed"), dict):
        return {"checks": [], "category": "failed", "returned": 0, "correct": 0}
    obs = arm["observed"]
    sel = arm.get("selection")
    derived = arm.get("derived_requests")
    if task_id == "search_select_file_xref":
        p1 = obs.get("phase1") if isinstance(obs.get("phase1"), dict) else {}
        add("search.flags", p1.get("complete") == oracle["search"]["complete"] and p1.get("truncated") == oracle["search"]["truncated"] and p1.get("next_offset") == oracle["search"]["next_offset"])
        add("search.hits", p1.get("hits") == oracle["search"]["hits"])
        try:
            recomputed = _select_search_candidate(p1, workflow_spec["params"]["selection_rule"], "evidence_mismatch")
        except VerifyError:
            recomputed = None
        os_sel = oracle["selected_candidate"]
        sel_keys = ("path", "line0", "line1", "character", "start_character", "end_character", "start_byte", "end_byte", "text")
        add("selection.rule", isinstance(sel, dict) and recomputed is not None and all(sel.get(k) == os_sel[k] for k in sel_keys) and all(sel.get(k) == recomputed.get(k) for k in sel_keys))
        fw = obs.get("file") if isinstance(obs.get("file"), dict) else {}
        add("file.window", fw.get("path") == oracle["file_window"]["path"] and fw.get("start_line") == oracle["file_window"]["requested_start_line"] and fw.get("end_line") == oracle["file_window"]["requested_end_line"] and fw.get("total_lines") == oracle["file_window"]["total_lines"] and fw.get("lines") == oracle["file_window"]["lines"])
        xo = obs.get("xref") if isinstance(obs.get("xref"), dict) else {}
        et = oracle["xref_point"]["expected_target"]
        target_ok = False
        if xo.get("status") == "resolved" and xo.get("via_reference") is False and xo.get("candidates_truncated") is False and xo.get("candidate_count") == 1:
            targets = xo.get("targets")
            if isinstance(targets, list) and len(targets) == 1:
                t = targets[0]
                d = t.get("definition") if isinstance(t.get("definition"), dict) else {}
                d_expected = {"path": et["path"], "start_line": et["line0"], "end_line": et["line0"], "start_character": et["start_character"], "end_character": et["end_character"], "start_byte": et["start_byte"], "end_byte": et["end_byte"], "role": et["role"], "origins": et["origins"], "confidence": et["confidence"], "confidence_scope": et["confidence_scope"]}
                target_ok = (all(t.get(k) == et[k] for k in ("name", "kind", "scheme", "role", "origins", "confidence", "confidence_scope")) and
                             xo.get("primary_symbol_id") == t.get("symbol_id") and all(d.get(k) == v for k, v in d_expected.items()))
        add("xref.target", target_ok)
        wp = workflow_spec["params"]["window_policy"]
        exp_derived = {
            "file": {"path": os_sel["path"], "start_line": max(0, os_sel["line0"] + int(wp["start_offset"])), "end_line": os_sel["line0"] + int(wp["end_offset"])},
            "xref": {"path": os_sel["path"], "line": os_sel["line0"], "character": os_sel["character"]},
        }
        add("derived.requests", isinstance(derived, dict) and derived.get("file") == exp_derived["file"] and derived.get("xref") == exp_derived["xref"])
        extra = (isinstance(p1.get("hits"), list) and len(p1["hits"]) > len(oracle["search"]["hits"])) or (isinstance(xo.get("targets"), list) and len(xo["targets"]) > 1)
        missing = (not p1.get("hits")) or (not fw.get("lines")) or (not xo.get("targets"))
    else:
        p1 = obs.get("phase1") if isinstance(obs.get("phase1"), dict) else {}
        pref = oracle["prefix"]
        add("prefix.flags", p1.get("limit") == pref["limit"] and p1.get("prefix") == pref["prefix"] and p1.get("truncated") is False)
        try:
            recomputed = _select_prefix_candidate(p1, workflow_spec["params"]["selection_rule"], "evidence_mismatch")
        except VerifyError:
            recomputed = None
        ci = pref["candidate_identity"]
        sel_ok = (isinstance(sel, dict) and recomputed is not None and
                  all(sel.get(k) == recomputed.get(k) for k in ("symbol_id", "name", "scheme", "kind", "lang", "container", "auto_selected")) and
                  sel.get("name") == ci["name"] and sel.get("scheme") == ci["scheme"] and sel.get("kind") == ci["kind"] and sel.get("lang") == ci["lang"] and
                  sel.get("container") == ci["container"] and sel.get("auto_selected") is False)
        add("selection.rule", sel_ok)
        sid = sel.get("symbol_id") if isinstance(sel, dict) else None
        loc = obs.get("location") if isinstance(obs.get("location"), dict) else {}
        lo = loc.get("location") if isinstance(loc.get("location"), dict) else {}
        ol = oracle["location"]
        ol_loc = {"path": ol["path"], "line": ol["raw_line1"], "col": ol["raw_col1"], "end_line": ol["raw_end_line1"], "end_col": ol["raw_end_col1"], "start_byte": ol["start_byte"], "end_byte": ol["end_byte"], "role": ol["role"]}
        add("location.expected", loc.get("status") == "located" and loc.get("symbol_id") == sid and loc.get("name") == ci["name"] and loc.get("scheme") == ci["scheme"] and loc.get("kind") == ci["kind"] and all(lo.get(k) == v for k, v in ol_loc.items()))
        fw = obs.get("file") if isinstance(obs.get("file"), dict) else {}
        add("file.window", fw.get("path") == oracle["file_window"]["path"] and fw.get("start_line") == oracle["file_window"]["requested_start_line"] and fw.get("end_line") == oracle["file_window"]["requested_end_line"] and fw.get("total_lines") == oracle["file_window"]["total_lines"] and fw.get("lines") == oracle["file_window"]["lines"])
        refs_obs = obs.get("refs") if isinstance(obs.get("refs"), dict) else {}
        pages = refs_obs.get("pages") if isinstance(refs_obs.get("pages"), list) else []
        p1_obs = pages[0] if len(pages) >= 1 and isinstance(pages[0], dict) else {}
        p2_obs = pages[1] if len(pages) >= 2 and isinstance(pages[1], dict) else {}
        orf = oracle["refs"]
        op1, op2 = orf["page1"], orf["page2"]
        p1_refs = p1_obs.get("references") if isinstance(p1_obs.get("references"), list) else []
        p2_refs = p2_obs.get("references") if isinstance(p2_obs.get("references"), list) else []
        binding = {"snapshot_id": pin, "symbol_id": sid, "exact_path": orf["exact_path"]}
        payload = p1_obs.get("next_cursor_payload") if isinstance(p1_obs.get("next_cursor_payload"), dict) else {}
        p1_ok = (
            p1_obs.get("complete") == op1["complete"] and p1_obs.get("terminal") == op1["terminal"] and
            p1_obs.get("evidence_complete") == op1["evidence_complete"] and p1_obs.get("evidence_budget_reached") == op1["evidence_budget_reached"] and
            p1_obs.get("partial_reason") == op1["partial_reason"] and p1_obs.get("limit") == orf["limit"] and p1_obs.get("exact_path") == orf["exact_path"] and
            p1_obs.get("requested_symbol_id") == sid and p1_obs.get("next_cursor_version") == 2 and isinstance(p1_obs.get("next_cursor"), str) and
            payload.get("v") == 2 and all(payload.get(k) == v for k, v in binding.items()) and
            len(p1_refs) == 1 and isinstance(p1_refs[0], dict) and _ref_matches(p1_refs[0], orf["references"][0])
        )
        add("refs.page1", p1_ok)
        p2_ok = (
            p2_obs.get("complete") == op2["complete"] and p2_obs.get("terminal") == op2["terminal"] and
            p2_obs.get("evidence_complete") == op2["evidence_complete"] and p2_obs.get("evidence_budget_reached") == op2["evidence_budget_reached"] and
            p2_obs.get("partial_reason") == op2["partial_reason"] and p2_obs.get("limit") == orf["limit"] and p2_obs.get("exact_path") == orf["exact_path"] and
            p2_obs.get("requested_symbol_id") == sid and p2_obs.get("next_cursor") is None and p2_obs.get("next_cursor_version") is None and
            len(p2_refs) == 1 and isinstance(p2_refs[0], dict) and _ref_matches(p2_refs[0], orf["references"][1])
        )
        add("refs.page2", p2_ok)
        all_refs = p1_refs + p2_refs
        add("refs.two_pages_complete", len(pages) == 2 and refs_obs.get("pages_requested") == 2 and len(all_refs) == len(orf["references"]) and all(isinstance(a, dict) and _ref_matches(a, b) for a, b in zip(all_refs, orf["references"])) and refs_obs.get("returned_reference_count") == len(orf["references"]))
        wp = workflow_spec["params"]["window_policy"]
        exp_derived = {
            "file": {"path": ol["path"], "start_line": max(0, ol["raw_line1"] - 1 + int(wp["start_offset"])), "end_line": ol["raw_line1"] - 1 + int(wp["end_offset"])},
            "refs_page1": {"symbol_id": sid, "limit": orf["limit"], "exact_path": orf["exact_path"]},
            "refs_page2": {"symbol_id": sid, "limit": orf["limit"], "exact_path": orf["exact_path"], "cursor": p1_obs.get("next_cursor")},
        }
        add("refs.explicit_cursor_continuation", isinstance(derived, dict) and derived.get("file") == exp_derived["file"] and derived.get("refs_page1") == exp_derived["refs_page1"] and derived.get("refs_page2") == exp_derived["refs_page2"])
        returned_refs = len(all_refs)
        for i, ref in enumerate(all_refs):
            if isinstance(ref, dict) and i < len(orf["references"]) and _ref_matches(ref, orf["references"][i]):
                correct_refs += 1
        extra = len(all_refs) > len(orf["references"]) or (isinstance(p1.get("entries"), list) and len([e for e in p1["entries"] if isinstance(e, dict) and e.get("symbol_id") == sid]) > 1)
        missing = (not p1_refs and not p2_refs) or not fw.get("lines") or not isinstance(loc.get("location"), dict)
    matched = sum(1 for c in checks if c["matched"])
    if arm.get("status") != "ok":
        category = "failed"
    elif matched == len(checks):
        category = "correct"
    elif extra:
        category = "extra"
    elif missing:
        category = "missing"
    else:
        category = "partial"
    return {"checks": checks, "category": category, "returned": returned_refs, "correct": correct_refs}


def _validate_observed_pins(task_id: str, arm: dict[str, Any], pin: str) -> None:
    obs = arm.get("observed")
    if not isinstance(obs, dict):
        return
    if task_id == "search_select_file_xref":
        p1 = obs.get("phase1")
        if isinstance(p1, dict):
            require(p1.get("snapshot_id") == pin, "pin_mismatch", "observed search phase1 snapshot_id mismatch", p1.get("snapshot_id"))
        for key in ("file", "xref"):
            item = obs.get(key)
            if isinstance(item, dict):
                require(item.get("snapshot_id") == pin, "pin_mismatch", f"observed {key} snapshot_id mismatch", item.get("snapshot_id"))
    else:
        p1 = obs.get("phase1")
        if isinstance(p1, dict):
            require(p1.get("snapshot_id") == pin, "pin_mismatch", "observed prefix phase1 snapshot_id mismatch", p1.get("snapshot_id"))
        for key in ("location", "file"):
            item = obs.get(key)
            if isinstance(item, dict):
                require(item.get("snapshot_id") == pin, "pin_mismatch", f"observed {key} snapshot_id mismatch", item.get("snapshot_id"))
        refs = obs.get("refs")
        if isinstance(refs, dict):
            for page in refs.get("pages") or []:
                if isinstance(page, dict):
                    require(page.get("snapshot_id") == pin, "pin_mismatch", "observed refs page snapshot_id mismatch", page.get("snapshot_id"))


def _query_to_str(params: dict[str, Any]) -> dict[str, str]:
    out = {}
    for k, v in params.items():
        if isinstance(v, bool):
            out[k] = "true" if v else "false"
        elif v is None:
            out[k] = ""
        else:
            out[k] = str(v)
    return out


def _check_exchange_schema_and_pin(ex: Any, pin: str, label: str) -> None:
    ex = require_dict(ex, "schema_error", label)
    require(isinstance(ex.get("step"), str) and ex["step"], "schema_error", f"{label}: step missing")
    require(ex.get("method") in {"GET", "POST"}, "http_count_mismatch", f"{label}: invalid method")
    require(isinstance(ex.get("path"), str) and ex["path"].startswith("/api/v1/"), "http_count_mismatch", f"{label}: invalid path")
    require(isinstance(ex.get("params"), dict), "schema_error", f"{label}: params must be object")
    require(isinstance(ex.get("depends_on"), list) and all(isinstance(x, str) for x in ex["depends_on"]), "schema_error", f"{label}: depends_on invalid")
    require_int(ex.get("phase"), "http_count_mismatch", f"{label}.phase", minimum=1)
    require_int(ex.get("status"), "http_count_mismatch", f"{label}.status", minimum=0)
    req_b = require_int(ex.get("request_body_bytes"), "bytes_mismatch", f"{label}.request_body_bytes", minimum=0)
    resp_b = require_int(ex.get("response_body_bytes"), "bytes_mismatch", f"{label}.response_body_bytes", minimum=0)
    require_hex(ex.get("request_body_sha256"), 64, "bytes_mismatch", f"{label}.request_body_sha256")
    require_hex(ex.get("response_body_sha256"), 64, "bytes_mismatch", f"{label}.response_body_sha256")
    started = require_number(ex.get("started_ms"), "timing_mismatch", f"{label}.started_ms", minimum=0)
    ended = require_number(ex.get("ended_ms"), "timing_mismatch", f"{label}.ended_ms", minimum=0)
    duration = require_number(ex.get("duration_ms"), "timing_mismatch", f"{label}.duration_ms", minimum=0)
    require(ended >= started, "timing_mismatch", f"{label}: ended_ms < started_ms")
    require(abs(duration - (ended - started)) <= 0.02, "timing_mismatch", f"{label}: duration_ms does not match ended-start")
    # Confirmed pin must appear in every request's params/body and GET query.
    require(ex["params"].get("snapshot_id") == pin, "pin_mismatch", f"{label}: request snapshot_id does not match confirmed pin",
            {"expected": pin, "actual": ex["params"].get("snapshot_id")})
    if ex["method"] == "GET":
        require(req_b == 0 and ex["request_body_sha256"] == sha256_bytes(b""), "bytes_mismatch", f"{label}: GET request_body_bytes must be 0")
        parsed = urllib.parse.urlsplit(ex["path"])
        query = urllib.parse.parse_qs(parsed.query, keep_blank_values=True)
        require(all(len(v) == 1 for v in query.values()), "http_count_mismatch", f"{label}: duplicate/ambiguous GET query parameter")
        actual = {k: v[0] for k, v in query.items()}
        require(actual == _query_to_str(ex["params"]), "evidence_mismatch", f"{label}: GET query does not match recorded params",
                {"actual": actual, "expected": _query_to_str(ex["params"])})
    else:
        require(ex["path"] == "/api/v1/context", "http_count_mismatch", f"{label}: POST route must be /api/v1/context")
        raw = json.dumps(ex["params"], ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        require(req_b == len(raw), "bytes_mismatch", f"{label}: POST request_body_bytes does not match recorded JSON body")
        require(ex["request_body_sha256"] == sha256_bytes(raw), "bytes_mismatch", f"{label}: POST request_body_sha256 does not match recorded JSON body")
    require(resp_b > 0, "bytes_mismatch", f"{label}: successful response_body_bytes must be positive")


def _validate_arm_exchanges(task_id: str, arm_id: str, arm: dict[str, Any], pin: str,
                            manifest_task: dict[str, Any], label: str) -> None:
    workflow_arms = manifest_task["workflow"]["arms"][arm_id]
    expected_ex = []
    for phase in workflow_arms["phases"]:
        for req in phase["requests"]:
            expected_ex.append({**req, "phase": phase["phase"], "parallel": phase["parallel"]})
    exchanges = require_list(arm.get("exchanges"), "http_count_mismatch", f"{label}.exchanges")
    phases = require_list(arm.get("phases"), "http_count_mismatch", f"{label}.phases")
    non_ok = arm.get("status") != "ok"
    if non_ok:
        # Honest partial/failed workflows preserve only the exchanges/phases actually completed (prefix schedule).
        require(len(exchanges) <= len(expected_ex), "http_count_mismatch", f"{label}: too many exchanges for arm")
        require(len(phases) <= len(workflow_arms["phases"]), "http_count_mismatch", f"{label}: too many phases for arm")
        expected_phase_count = max((ex["phase"] for ex in exchanges), default=0)
        require(len(phases) == expected_phase_count, "http_count_mismatch",
                f"{label}: non-ok arm phases must cover completed exchanges", {"phases": len(phases), "exchanges_phase_max": expected_phase_count})
    else:
        require(len(exchanges) == len(expected_ex) == EXPECTED_REQUESTS[(task_id, arm_id)], "http_count_mismatch",
                f"{label}: exchange count mismatch", {"expected": len(expected_ex), "actual": len(exchanges)})
        require(len(phases) == len(workflow_arms["phases"]) == EXPECTED_PHASES[(task_id, arm_id)], "http_count_mismatch",
                f"{label}: phase count mismatch", {"expected": len(workflow_arms["phases"]), "actual": len(phases)})
    require(arm.get("request_count") == len(exchanges), "http_count_mismatch", f"{label}: request_count != len(exchanges)")
    for i, (ex, exp) in enumerate(zip(exchanges, expected_ex)):
        elabel = f"{label}.exchange[{i}]"
        _check_exchange_schema_and_pin(ex, pin, elabel)
        require(ex["method"] == exp["method"] and ex["path"].split("?", 1)[0] == exp["route"] and ex["step"] == exp["step"] and
                ex["phase"] == exp["phase"] and ex["depends_on"] == exp["depends_on"],
                "http_count_mismatch", f"{elabel}: method/route/step/phase/depends sequence mismatch",
                {"actual": {k: ex.get(k) for k in ("method", "path", "step", "phase", "depends_on")}, "expected": exp})
        require(ex["status"] == 200, "evidence_mismatch", f"{elabel}: expected HTTP 200", ex["status"])
        # Confirm no duplicate/retry/extra request hides another request for the same step.
    step_counts: dict[str, int] = {}
    for ex in exchanges:
        step_counts[ex["step"]] = step_counts.get(ex["step"], 0) + 1
    require(all(v == 1 for v in step_counts.values()), "http_count_mismatch", f"{label}: duplicate step requests")
    # Phase records must match the frozen phase schedule and exchange timestamps.
    for i, (phase_rec, exp_phase) in enumerate(zip(phases, workflow_arms["phases"])):
        plabel = f"{label}.phase[{i}]"
        phase_rec = require_dict(phase_rec, "schema_error", plabel)
        require(phase_rec.get("phase") == exp_phase["phase"] and phase_rec.get("parallel") is exp_phase["parallel"] and
                phase_rec.get("request_count") == len(exp_phase["requests"]) and
                phase_rec.get("step_ids") == [r["step"] for r in exp_phase["requests"]],
                "http_count_mismatch", f"{plabel}: phase schema/parallel/count/steps mismatch")
        p_ex = [ex for ex in exchanges if ex["phase"] == phase_rec["phase"]]
        require(len(p_ex) == phase_rec["request_count"], "http_count_mismatch", f"{plabel}: phase exchanges count mismatch")
        exp_started = min(ex["started_ms"] for ex in p_ex)
        exp_ended = max(ex["ended_ms"] for ex in p_ex)
        require(approx(phase_rec.get("started_ms"), exp_started, 0.002) and approx(phase_rec.get("ended_ms"), exp_ended, 0.002) and
                approx(phase_rec.get("duration_ms"), exp_ended - exp_started, 0.01),
                "timing_mismatch", f"{plabel}: phase timing does not match its exchanges")
        if exp_phase["parallel"]:
            require(len(p_ex) >= 2, "baseline_serial_rejected", f"{plabel}: parallel phase must contain >=2 concurrent requests")
            overlap = min(ex["ended_ms"] for ex in p_ex) - max(ex["started_ms"] for ex in p_ex)
            require(overlap > 0, "baseline_serial_rejected",
                    f"{plabel}: parallel phase requests do not overlap (baseline must not be serialized)",
                    {"overlap_ms": overlap})
        completed = require_number(phase_rec.get("completed_ms"), "timing_mismatch", f"{plabel}.completed_ms", minimum=0)
        completion_latency = require_number(phase_rec.get("completion_latency_ms"), "timing_mismatch", f"{plabel}.completion_latency_ms", minimum=0)
        require(completed >= exp_ended - 0.002, "timing_mismatch", f"{plabel}: phase completed_ms precedes last exchange ended_ms",
                {"completed_ms": completed, "ended_ms": exp_ended})
        require(approx(completion_latency, max(0.0, completed - exp_ended), 0.02), "timing_mismatch",
                f"{plabel}: phase completion_latency_ms does not match completed_ms - ended_ms")
    for i in range(1, len(phases)):
        require(phases[i]["started_ms"] >= phases[i - 1]["completed_ms"] - 0.02, "timing_mismatch",
                f"{label}: phase {phases[i]['phase']} overlaps/started before previous phase completion")
    if not phases:
        require(len(exchanges) == 0 and non_ok, "http_count_mismatch", f"{label}: successful arm has no phases")
        require(arm.get("task_ms") == 0.0 or isinstance(arm.get("task_ms"), (int, float)), "timing_mismatch", f"{label}: invalid task_ms")
        return
    # Arm boundary/overhead accounting: retain real end-to-end overhead noise; no arbitrary rejection cap.
    task_ms = require_number(arm.get("task_ms"), "timing_mismatch", f"{label}.task_ms", minimum=0)
    last_end = phases[-1]["ended_ms"]
    last_completed = phases[-1]["completed_ms"]
    overhead = require_number(arm.get("workflow_overhead_ms"), "timing_mismatch", f"{label}.workflow_overhead_ms", minimum=0)
    wf_start = require_number(arm.get("workflow_started_ms"), "timing_mismatch", f"{label}.workflow_started_ms", minimum=0)
    wf_end = require_number(arm.get("workflow_ended_ms"), "timing_mismatch", f"{label}.workflow_ended_ms", minimum=0)
    require(approx(wf_start, 0.0, 0.001), "timing_mismatch", f"{label}: workflow_started_ms must be 0 boundary")
    require(approx(wf_end, task_ms, 0.01), "timing_mismatch", f"{label}: workflow_ended_ms must equal task_ms")
    require(approx(arm.get("last_phase_ended_ms"), last_end, 0.002), "timing_mismatch", f"{label}: last_phase_ended_ms mismatch")
    require(approx(arm.get("last_phase_completed_ms"), last_completed, 0.002), "timing_mismatch", f"{label}: last_phase_completed_ms mismatch")
    require(approx(task_ms, last_completed + overhead, 0.02), "timing_mismatch",
            f"{label}: task_ms does not equal last_phase_completed_ms + workflow_overhead_ms",
            {"task_ms": task_ms, "last_completed": last_completed, "overhead": overhead})
    phase_completion_noise = round(sum(float(p["completion_latency_ms"]) for p in phases), 3)
    scheduling_noise_ms = round(phase_completion_noise + overhead, 3)
    expected_timing_quality = {
        "scheduling_noise_ms": scheduling_noise_ms,
        "threshold_ms": TIMING_NOISE_THRESHOLD_MS,
        "classification": "noisy_scheduling" if scheduling_noise_ms > TIMING_NOISE_THRESHOLD_MS else "normal",
        "included_in_samples": True,
        "exclusion_policy": TIMING_EXCLUSION_POLICY,
    }
    require(arm.get("timing_quality") == expected_timing_quality, "timing_mismatch",
            f"{label}: timing_quality does not match recorded phase completion/overhead",
            {"recorded": arm.get("timing_quality"), "expected": expected_timing_quality})
    # Byte accounting per arm.
    req_sum = sum(ex["request_body_bytes"] for ex in exchanges)
    resp_sum = sum(ex["response_body_bytes"] for ex in exchanges)
    require(arm.get("request_body_bytes") == req_sum, "bytes_mismatch", f"{label}: request_body_bytes sum mismatch")
    require(arm.get("response_body_bytes") == resp_sum, "bytes_mismatch", f"{label}: response_body_bytes sum mismatch")

    if non_ok:
        return
    # Adaptive request construction must derive phase>=2 params from the actual phase-1 data.
    observed = require_dict(arm.get("observed"), "evidence_mismatch", f"{label}.observed")
    if not isinstance(observed, dict):
        raise VerifyError("evidence_mismatch", f"{label}: observed missing")
    if task_id == "search_select_file_xref":
        p1 = require_dict(observed.get("phase1"), "evidence_mismatch", f"{label}.observed.phase1")
        try:
            recomputed_sel = _select_search_candidate(p1, manifest_task["workflow"]["params"]["selection_rule"], "evidence_mismatch")
        except VerifyError as exc:
            raise VerifyError("evidence_mismatch", f"{label}: phase1 cannot satisfy adaptive selection rule", exc.details)
        sel = require_dict(arm.get("selection"), "evidence_mismatch", f"{label}.selection")
        for key in recomputed_sel:
            require(sel.get(key) == recomputed_sel.get(key), "evidence_mismatch", f"{label}: selection.{key} not derived from actual phase1 response",
                    {"recorded": sel.get(key), "recomputed": recomputed_sel.get(key)})
        wp = manifest_task["workflow"]["params"]["window_policy"]
        start_line, end_line = _derive_window(recomputed_sel["line0"], wp, "evidence_mismatch")
        exp_derived = {
            "file": {"path": recomputed_sel["path"], "start_line": start_line, "end_line": end_line},
            "xref": {"path": recomputed_sel["path"], "line": recomputed_sel["line0"], "character": recomputed_sel["character"]},
        }
        recorded_derived = require_dict(arm.get("derived_requests"), "evidence_mismatch", f"{label}.derived_requests")
        require(recorded_derived.get("file") == exp_derived["file"] and recorded_derived.get("xref") == exp_derived["xref"], "evidence_mismatch",
                f"{label}: derived requests not built from actual phase1 selection", {"recorded": recorded_derived, "expected": exp_derived})
        # Check exchange params against frozen routes and derived selection (no oracle injection).
        search_ex, file_or_ctx, xref_or_ctx = exchanges[0], exchanges[1], exchanges[2] if arm_id == "http" else exchanges[1]
        qspec = manifest_task["workflow"]["params"]["query"]
        require(search_ex["params"] == {"snapshot_id": pin, "q": qspec["q"], "limit": qspec["limit"]}, "evidence_mismatch",
                f"{label}: phase1 search params mismatch")
        if arm_id == "http":
            require(file_or_ctx["params"] == {"snapshot_id": pin, **exp_derived["file"]}, "evidence_mismatch", f"{label}: file GET params mismatch")
            require(xref_or_ctx["params"] == {"snapshot_id": pin, **exp_derived["xref"]}, "evidence_mismatch", f"{label}: xref GET params mismatch")
        else:
            body = file_or_ctx["params"]
            require(body == {
                "snapshot_id": pin,
                "items": [
                    {"kind": "file", **exp_derived["file"]},
                    {"kind": "xref", **exp_derived["xref"]},
                ],
            }, "evidence_mismatch", f"{label}: context file+xref POST body does not use actual phase1-derived coordinates")
    else:
        p1 = require_dict(observed.get("phase1"), "evidence_mismatch", f"{label}.observed.phase1")
        try:
            recomputed_sel = _select_prefix_candidate(p1, manifest_task["workflow"]["params"]["selection_rule"], "evidence_mismatch")
        except VerifyError as exc:
            raise VerifyError("evidence_mismatch", f"{label}: prefix phase1 cannot satisfy adaptive selection rule", exc.details)
        sel = require_dict(arm.get("selection"), "evidence_mismatch", f"{label}.selection")
        for key in recomputed_sel:
            require(sel.get(key) == recomputed_sel.get(key), "evidence_mismatch", f"{label}: selection.{key} not derived from actual phase1 response")
        sid = recomputed_sel["symbol_id"]
        loc = require_dict(observed.get("location"), "evidence_mismatch", f"{label}.observed.location")
        loc_obj = require_dict(loc.get("location"), "evidence_mismatch", f"{label}.observed.location.location")
        path = loc_obj.get("path")
        raw_line = loc_obj.get("line")
        require(isinstance(path, str) and isinstance(raw_line, int) and raw_line > 0, "evidence_mismatch", f"{label}: location missing path/line")
        wp = manifest_task["workflow"]["params"]["window_policy"]
        start_line, end_line = _derive_window(raw_line - 1, wp, "evidence_mismatch")
        refs_spec = manifest_task["workflow"]["params"]["refs"]
        exp_derived = {
            "file": {"path": path, "start_line": start_line, "end_line": end_line},
            "refs_page1": {"symbol_id": sid, "limit": refs_spec["limit"], "exact_path": path},
        }
        refs_obs = require_dict(observed.get("refs"), "evidence_mismatch", f"{label}.observed.refs")
        pages = require_list(refs_obs.get("pages"), "evidence_mismatch", f"{label}.observed.refs.pages")
        require(len(pages) == 2, "evidence_mismatch", f"{label}: exact_path refs workflow must perform exactly 2 pages", len(pages))
        p1_page = require_dict(pages[0], "evidence_mismatch", f"{label}.observed.refs.pages[0]")
        cursor1 = p1_page.get("next_cursor")
        require(isinstance(cursor1, str) and p1_page.get("next_cursor_version") == 2, "evidence_mismatch",
                f"{label}: page1 must carry a real exact_path v2 next_cursor")
        binding = {"snapshot_id": pin, "symbol_id": sid, "exact_path": path}
        _decode_exact_cursor(cursor1, binding, "evidence_mismatch")
        require(p1_page.get("next_cursor_payload") == _decode_exact_cursor(cursor1, None, "evidence_mismatch"), "evidence_mismatch",
                f"{label}: page1 recorded decoded cursor payload mismatch")
        exp_derived["refs_page2"] = {"symbol_id": sid, "limit": refs_spec["limit"], "exact_path": path, "cursor": cursor1}
        recorded_derived = require_dict(arm.get("derived_requests"), "evidence_mismatch", f"{label}.derived_requests")
        require(all(recorded_derived.get(k) == v for k, v in exp_derived.items()), "evidence_mismatch",
                f"{label}: derived requests not built from actual responses", {"recorded": recorded_derived, "expected": exp_derived})
        prefix_spec = manifest_task["workflow"]["params"]["prefix"]
        require(exchanges[0]["params"] == {"snapshot_id": pin, "prefix": prefix_spec["prefix"], "limit": prefix_spec["limit"]},
                "evidence_mismatch", f"{label}: prefix phase1 params mismatch")
        if arm_id == "http":
            require(exchanges[1]["params"] == {"snapshot_id": pin, "symbol_id": sid}, "evidence_mismatch", f"{label}: location GET params mismatch")
            require(exchanges[2]["params"] == {"snapshot_id": pin, **exp_derived["file"]}, "evidence_mismatch", f"{label}: file GET params mismatch")
            require(exchanges[3]["params"] == {"snapshot_id": pin, **exp_derived["refs_page1"]}, "evidence_mismatch",
                    f"{label}: refs page1 GET params mismatch")
            require(exchanges[4]["params"] == {"snapshot_id": pin, **exp_derived["refs_page2"]}, "evidence_mismatch",
                    f"{label}: refs page2 GET must explicitly send actual page1 v2 cursor")
        else:
            require(exchanges[1]["params"] == {"snapshot_id": pin, "items": [{"kind": "symbol_location", "symbol_id": sid}]}, "evidence_mismatch",
                    f"{label}: context symbol_location POST body mismatch")
            require(exchanges[2]["params"] == {"snapshot_id": pin, "items": [
                {"kind": "file", **exp_derived["file"]},
                {"kind": "refs", **exp_derived["refs_page1"]},
            ]}, "evidence_mismatch", f"{label}: context file+refs page1 POST body mismatch")
            require(exchanges[3]["params"] == {"snapshot_id": pin, "items": [{"kind": "refs", **exp_derived["refs_page2"]}]}, "evidence_mismatch",
                    f"{label}: context refs page2 POST must explicitly send actual page1 v2 cursor")


def _validate_arm_result(task_id: str, arm_id: str, arm: Any, pin: str, manifest_task: dict[str, Any],
                         bodies: dict[str, dict[str, Any]], label: str) -> dict[str, Any]:
    arm = require_dict(arm, "schema_error", label)
    status = arm.get("status")
    require(status in {"ok", "partial", "failed"}, "evidence_mismatch", f"{label}: arm workflow status invalid", status)
    if status == "ok":
        require(arm.get("error") is None, "evidence_mismatch", f"{label}: successful arm must have no error")
    else:
        err = require_dict(arm.get("error"), "evidence_mismatch", f"{label}.error")
        require(isinstance(err.get("code"), str) and err["code"], "evidence_mismatch", f"{label}: error.code missing")
        if status == "partial":
            require(err.get("code") == "context_batch_partial", "evidence_mismatch",
                    f"{label}: partial arm must come from legal context batch partial", err.get("code"))
    _validate_observed_pins(task_id, arm, pin)
    _validate_arm_exchanges(task_id, arm_id, arm, pin, manifest_task, label)
    raw_binding = _validate_arm_raw_bodies(task_id, arm_id, arm, pin, bodies, label)
    if status == "partial":
        require(bool(raw_binding["partial_steps"]), "evidence_mismatch",
                f"{label}: partial arm must preserve a legal partial/abort context batch raw response")
    ev = _evaluate_arm(task_id, arm, manifest_task["oracle"], pin, manifest_task["workflow"])
    reported_checks = require_list(arm.get("evidence_checks"), "evidence_mismatch", f"{label}.evidence_checks")
    require(reported_checks == ev["checks"], "evidence_mismatch", f"{label}: evidence checks do not match recomputed raw-oracle checks",
            {"recorded": reported_checks, "recomputed": ev["checks"]})
    require(arm.get("result_category") == ev["category"], "evidence_mismatch", f"{label}: result_category does not match recomputed evidence",
            {"recorded": arm.get("result_category"), "recomputed": ev["category"]})
    if status == "ok":
        require(ev["category"] != "failed" and ev["category"] != "partial", "evidence_mismatch",
                f"{label}: ok arm evidence cannot be failed/partial")
    require(arm.get("evidence_checks_total") == len(ev["checks"]), "evidence_mismatch", f"{label}: evidence_checks_total mismatch")
    require(arm.get("evidence_checks_matched") == sum(1 for c in ev["checks"] if c["matched"]), "evidence_mismatch", f"{label}: evidence_checks_matched mismatch")
    require(arm.get("returned_reference_citations") == ev["returned"], "evidence_mismatch", f"{label}: returned_reference_citations mismatch")
    require(arm.get("correct_reference_citations") == ev["correct"], "evidence_mismatch", f"{label}: correct_reference_citations mismatch")
    return {"category": ev["category"], "checks_total": len(ev["checks"]), "checks_matched": sum(1 for c in ev["checks"] if c["matched"]),
            "returned": ev["returned"], "correct": ev["correct"]}


def _arm_equivalence(task_id: str, http_arm: dict[str, Any], ctx_arm: dict[str, Any]) -> dict[str, Any]:
    ho = http_arm.get("observed") if isinstance(http_arm.get("observed"), dict) else None
    co = ctx_arm.get("observed") if isinstance(ctx_arm.get("observed"), dict) else None
    sel_equal = http_arm.get("selection") == ctx_arm.get("selection")
    derived_equal = http_arm.get("derived_requests") == ctx_arm.get("derived_requests")
    if task_id == "search_select_file_xref":
        eq = {
            "phase1_equal": bool(ho and co and ho.get("phase1") == co.get("phase1")),
            "file_equal": bool(ho and co and ho.get("file") == co.get("file")),
            "xref_equal": bool(ho and co and ho.get("xref") == co.get("xref")),
        }
    else:
        eq = {
            "phase1_equal": bool(ho and co and ho.get("phase1") == co.get("phase1")),
            "location_equal": bool(ho and co and ho.get("location") == co.get("location")),
            "file_equal": bool(ho and co and ho.get("file") == co.get("file")),
            "refs_equal": bool(ho and co and ho.get("refs") == co.get("refs")),
        }
    eq["selection_equal"] = sel_equal
    eq["derived_requests_equal"] = derived_equal
    eq["all_equal"] = sel_equal and derived_equal and all(eq.values())
    return eq


def _arm_aggregate(results: list[dict[str, Any]], expected_requests: int, expected_phases: int) -> dict[str, Any]:
    samples = [round(float(r["task_ms"]), 3) for r in results]
    samples_meta = {"samples": samples, "p50_ms": p50_value(samples), "p95_ms": p95_value(samples),
                    "min_ms": min(samples) if samples else 0.0, "max_ms": max(samples) if samples else 0.0,
                    "percentile_method": "p50 = median (average of two middle values for even n); p95 = nearest-rank sorted[ceil(0.95*n)-1]"}
    req_counts = [r["request_count"] for r in results]
    req_bytes = [r["request_body_bytes"] for r in results]
    resp_bytes = [r["response_body_bytes"] for r in results]
    cats = {k: 0 for k in ("correct", "partial", "missing", "extra", "unknown", "failed")}
    for r in results:
        cats[r["result_category"]] = cats.get(r["result_category"], 0) + 1
    noisy_repeats = [i for i, r in enumerate(results) if (r.get("timing_quality") or {}).get("classification") == "noisy_scheduling"]
    return {
        "workflows_total": len(results),
        "request_count_per_workflow": expected_requests,
        "dependent_phases": expected_phases,
        "request_count_observed_per_workflow": req_counts,
        "request_body_bytes_per_workflow": req_bytes[0] if req_bytes and len(set(req_bytes)) == 1 else None,
        "response_body_bytes_per_workflow": resp_bytes[0] if resp_bytes and len(set(resp_bytes)) == 1 else None,
        "task_ms": samples_meta,
        "over_repeats": {"request_count": sum(req_counts), "request_body_bytes": sum(req_bytes), "response_body_bytes": sum(resp_bytes)},
        "result_category_counts": cats,
        "evidence_checks_total": sum(r["evidence_checks_total"] for r in results),
        "evidence_checks_matched": sum(r["evidence_checks_matched"] for r in results),
        "returned_reference_citations": sum(r["returned_reference_citations"] for r in results),
        "correct_reference_citations": sum(r["correct_reference_citations"] for r in results),
        "timing_quality": {
            "threshold_ms": TIMING_NOISE_THRESHOLD_MS,
            "samples_total": len(results),
            "normal_samples": len(results) - len(noisy_repeats),
            "noisy_samples": len(noisy_repeats),
            "noisy_repeats": noisy_repeats,
            "included_in_primary_latency": True,
            "exclusion_policy": TIMING_EXCLUSION_POLICY,
        },
    }


def _validate_validation_section(validation: Any, pin: str, tasks_by_id: dict[str, Any], report_tasks: list[dict[str, Any]], repeats: int,
                                 bodies: dict[str, dict[str, Any]]) -> None:
    v = require_dict(validation, "validation_accounting_mismatch", "report.validation")
    require(v.get("excluded_from_task_metrics") is True, "validation_accounting_mismatch", "validation traffic must be excluded from task metrics")
    require(v.get("same_connection_policy") is True, "validation_accounting_mismatch", "validation connection policy flag missing")
    steps = require_list(v.get("steps"), "validation_accounting_mismatch", "report.validation.steps")
    require(len(steps) == 8 and v.get("requests") == len(steps), "validation_accounting_mismatch", "validation requests count must be 8", len(steps))
    require(v.get("checks_total") == len(steps), "validation_accounting_mismatch", "validation checks_total mismatch")
    require(v.get("request_body_bytes") == sum(s.get("request_body_bytes", -1) if isinstance(s.get("request_body_bytes"), int) else -1 for s in steps),
            "bytes_mismatch", "validation request_body_bytes sum mismatch")
    require(v.get("response_body_bytes") == sum(s.get("response_body_bytes", -1) if isinstance(s.get("response_body_bytes"), int) else -1 for s in steps),
            "bytes_mismatch", "validation response_body_bytes sum mismatch")
    require_number(v.get("elapsed_ms"), "timing_mismatch", "validation.elapsed_ms", minimum=0)
    failed = 0
    for i, (raw_step, (exp_task, exp_step)) in enumerate(zip(steps, EXPECTED_VALIDATION_STEPS)):
        s = require_dict(raw_step, "validation_accounting_mismatch", f"validation.steps[{i}]")
        require(s.get("task") == exp_task and s.get("step") == exp_step, "validation_accounting_mismatch",
                f"validation.steps[{i}]: task/step order mismatch", {"expected": [exp_task, exp_step], "actual": [s.get("task"), s.get("step")]})
        require((s.get("method") == "GET" and str(s.get("path", "")).startswith("/api/v1/")) or
                (s.get("method") == "POST" and s.get("path") == "/api/v1/context"),
                "validation_accounting_mismatch", f"validation.steps[{i}]: invalid route/method")
        require(isinstance(s.get("params"), dict) and s["params"].get("snapshot_id") == pin, "pin_mismatch",
                f"validation.steps[{i}]: validation request must carry confirmed pin")
        require(s.get("status") == 200, "evidence_mismatch", f"validation.steps[{i}]: validation request failed")
        req_b = require_int(s.get("request_body_bytes"), "bytes_mismatch", f"validation.steps[{i}].request_body_bytes", minimum=0)
        resp_b = require_int(s.get("response_body_bytes"), "bytes_mismatch", f"validation.steps[{i}].response_body_bytes", minimum=0)
        req_sha = require_hex(s.get("request_body_sha256"), 64, "bytes_mismatch", f"validation.steps[{i}].request_body_sha256")
        resp_sha = require_hex(s.get("response_body_sha256"), 64, "bytes_mismatch", f"validation.steps[{i}].response_body_sha256")
        require(resp_b > 0, "bytes_mismatch", f"validation.steps[{i}]: response bytes must be positive")
        require(s.get("method") == "GET" and req_b == 0 and req_sha == sha256_bytes(b""), "bytes_mismatch",
                f"validation.steps[{i}]: GET validation request must have 0 request bytes and empty-body SHA-256")
        if s.get("method") == "GET":
            parsed_url = urllib.parse.urlsplit(s["path"])
            query = urllib.parse.parse_qs(parsed_url.query, keep_blank_values=True)
            require(all(len(x) == 1 for x in query.values()) and {k: x[0] for k, x in query.items()} == _query_to_str(s["params"]),
                    "evidence_mismatch", f"validation.steps[{i}]: query params mismatch")
        body_entry = bodies.get(resp_sha)
        require(body_entry is not None, "bytes_mismatch", f"validation.steps[{i}]: raw response body missing for {resp_sha}")
        require(resp_b == body_entry["bytes"], "bytes_mismatch", f"validation.steps[{i}]: declared response bytes do not match raw body")
        parsed_raw = body_entry["parsed"]
        require(parsed_raw.get("snapshot_id") == pin, "pin_mismatch", f"validation.steps[{i}]: raw response snapshot_id mismatch")
        if exp_task == "search_select_file_xref":
            norm = {"search": _norm_search, "file": _norm_file, "xref": _norm_xref}[exp_step](parsed_raw)
        else:
            if exp_step == "prefix":
                norm = _norm_prefix(parsed_raw)
            elif exp_step == "location":
                norm = _norm_location(parsed_raw)
            elif exp_step == "file":
                norm = _norm_file(parsed_raw)
            else:
                http_arm = tasks_by_id[exp_task]["repeats"][-1]["arms"]["http"]
                sel = require_dict(http_arm.get("selection"), "evidence_mismatch", "validation refs selection binding")
                loc_obj = require_dict((http_arm.get("observed") or {}).get("location"), "evidence_mismatch", "validation refs location binding")
                loc_pos = require_dict(loc_obj.get("location"), "evidence_mismatch", "validation refs location position")
                binding = {"snapshot_id": pin, "symbol_id": sel.get("symbol_id"), "exact_path": loc_pos.get("path")}
                norm = _norm_refs_page(parsed_raw, binding)
        require(norm == s.get("observed"), "evidence_mismatch", f"validation.steps[{i}]: raw response parsed fields do not bind to observed evidence")
        started = require_number(s.get("started_ms"), "timing_mismatch", f"validation.steps[{i}].started_ms", minimum=0)
        ended = require_number(s.get("ended_ms"), "timing_mismatch", f"validation.steps[{i}].ended_ms", minimum=0)
        dur = require_number(s.get("duration_ms"), "timing_mismatch", f"validation.steps[{i}].duration_ms", minimum=0)
        require(ended >= started and abs(dur - (ended - started)) <= 0.02, "timing_mismatch", f"validation.steps[{i}]: timing mismatch")
        observed = require_dict(s.get("observed"), "evidence_mismatch", f"validation.steps[{i}].observed")
        http_obs = tasks_by_id[exp_task]["repeats"][-1]["arms"]["http"].get("observed") or {}
        ctx_obs = tasks_by_id[exp_task]["repeats"][-1]["arms"]["context"].get("observed") or {}
        if exp_task == "search_select_file_xref":
            key = {"search": "phase1", "file": "file", "xref": "xref"}[exp_step]
            exp_http = http_obs.get(key)
            exp_ctx = ctx_obs.get(key)
        else:
            if exp_step in ("prefix", "location", "file"):
                key = {"prefix": "phase1", "location": "location", "file": "file"}[exp_step]
                exp_http, exp_ctx = http_obs.get(key), ctx_obs.get(key)
            else:
                idx = 0 if exp_step == "refs_page1" else 1
                exp_http = http_obs["refs"]["pages"][idx]
                refs_ctx = ctx_obs.get("refs") if isinstance(ctx_obs, dict) else None
                exp_ctx = refs_ctx["pages"][idx] if isinstance(refs_ctx, dict) and isinstance(refs_ctx.get("pages"), list) and len(refs_ctx["pages"]) > idx else None
        eq_http = observed == exp_http
        eq_ctx = observed == exp_ctx
        require(s.get("equal_to_http_arm") is eq_http and s.get("equal_to_context_arm") is eq_ctx, "evidence_mismatch",
                f"validation.steps[{i}]: parity flag/observed evidence mismatch")
        if not (eq_http and eq_ctx):
            failed += 1
    # validation page2 must use explicit v2 cursor from validation page1
    p1_obs = steps[6]["observed"] if len(steps) == 8 else {}
    p2_step = steps[7] if len(steps) == 8 else {}
    require(isinstance(p1_obs.get("next_cursor"), str) and p1_obs.get("next_cursor_version") == 2, "evidence_mismatch", "validation page1 cursor missing")
    require(p2_step.get("params", {}).get("cursor") == p1_obs.get("next_cursor"), "evidence_mismatch", "validation page2 must send actual validation page1 v2 cursor")
    require(v.get("parity_checks_failed") == failed and v.get("all_parity_ok") is (failed == 0), "evidence_mismatch",
            "validation parity flags must honestly match recomputed parity", {"failed": failed, "reported": v.get("parity_checks_failed")})
    require(v.get("requests") == sum(1 for _ in steps), "validation_accounting_mismatch", "validation request count mismatch")
    return failed


def _scan_token_claims(obj: Any, path: str = "report") -> None:
    forbidden_keys = re.compile(r"(?i)(token[_ -]?(saving|savings|saved|reduction|usage|estimate|count|consumption)|llm[_ -]?token)")
    claim_sentence = re.compile(r"(?i)\b(token|tokens|llm)\b[^.\n]{0,60}\b(savings?|saved|reduction|reduced|usage|consumption|estimate|estimated|faster)\b|\b(savings?|saved|reduction|reduced|usage|consumption|estimate|estimated)\b[^.\n]{0,60}\b(token|tokens|llm)\b")
    negation = re.compile(r"(?i)\b(no|not|never|without|cannot|isn't|aren't|doesn't|don't)\b")
    if isinstance(obj, dict):
        for k, v in obj.items():
            if k not in {"tokenization", "tokenization_measured"} and forbidden_keys.search(str(k)):
                raise VerifyError("token_claim_rejected", "report contains a forbidden token savings/usage claim field", {"path": f"{path}.{k}"})
            _scan_token_claims(v, f"{path}.{k}")
    elif isinstance(obj, list):
        for i, v in enumerate(obj):
            _scan_token_claims(v, f"{path}[{i}]")
    elif isinstance(obj, str):
        for sentence in re.split(r"(?<=[.!?])\s+|\n+", obj):
            if claim_sentence.search(sentence) and not negation.search(sentence):
                raise VerifyError("token_claim_rejected", "report contains a positive token savings/usage claim without negation", {"path": path, "sentence": sentence})


def _load_old_verifier():
    spec = importlib.util.spec_from_file_location("verify_mcp_real_project_report", OLD_VERIFIER_PATH)
    if spec is None or spec.loader is None:
        raise VerifyError("input_error", "historical #160 verifier is unavailable")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def verify_report(report: Any, tasks_doc: Any, corpus_manifest: Any) -> dict[str, Any]:
    report = require_dict(report, "schema_error", "report")
    if report.get("schema") == OLD_REPORT_SCHEMA:
        old_v = _load_old_verifier()
        if not isinstance(tasks_doc, dict) or tasks_doc.get("schema") != "openxref-mcp-real-project-workflow-tasks-v1":
            tasks_doc = json.loads(OLD_TASKS_PATH.read_text(encoding="utf-8"))
        try:
            result = old_v.verify_report(report, tasks_doc, corpus_manifest)
        except old_v.VerifyError as exc:
            raise VerifyError(exc.code, exc.message, exc.details)
        out = dict(result)
        out["schema"] = VERIFY_SCHEMA
        out["mode"] = "historical_160_compat"
        out["historical_schema"] = OLD_REPORT_SCHEMA
        out["evidence_binding"] = {
            "raw_response_bodies_embedded": False,
            "raw_body_verification_scope": "historical #160 report verified by legacy #160 verifier only; not independently raw-body bound by this v2 verifier",
        }
        return out
    report = require_dict(report, "schema_error", "report")
    validate_manifest(tasks_doc, corpus_manifest)
    require(report.get("schema") != LEGACY_276_SCHEMA, "schema_error",
            "legacy unbound #276 v1 report schema is not accepted; regenerate the raw-response-body-bound v2 report")
    require(report.get("schema") == REPORT_SCHEMA, "schema_error", "unexpected report schema", report.get("schema"))
    require(isinstance(report.get("ok"), bool) and report.get("status") in {"success", "failed"},
            "schema_error", "report ok/status fields invalid", {"ok": report.get("ok"), "status": report.get("status")})
    _scan_host_paths(report)
    # Token/proxy overclaim boundary checks early.
    bench = require_dict(report.get("benchmark"), "schema_error", "benchmark")
    token = require_dict(bench.get("tokenization"), "token_claim_rejected", "benchmark.tokenization")
    require(token.get("measured") is False and token.get("bytes_are_proxy_only") is True, "token_claim_rejected",
            "tokenization must be unmeasured and bytes proxy-only")
    stmt = str(token.get("statement", ""))
    require("tokenizer" in stmt.lower() and "proxy" in stmt.lower() and "no llm" in stmt.lower() and "not guarantee" in stmt.lower(),
            "token_claim_rejected", "tokenization statement must explicitly deny tokenizer/LLM token claims and speed guarantee")
    _scan_token_claims(report)

    require(bench.get("script") == "tools/bench-agent-workflow-ab.py", "schema_error", "unexpected benchmark script")
    require(bench.get("tasks_manifest") == "tools/agent-workflow-ab.tasks.json", "schema_error", "unexpected tasks_manifest path")
    transport = str(bench.get("transport", ""))
    require("direct loopback HTTP/1.1" in transport and "not included" in transport and "mcp" not in transport.lower(),
            "schema_error", "transport must be direct HTTP arms without claiming an MCP stdio arm")
    repeats = require_int(bench.get("repeats"), "aggregate_mismatch", "benchmark.repeats", minimum=3)
    warmup = require_int(bench.get("warmup"), "aggregate_mismatch", "benchmark.warmup", minimum=0)
    seed = require_int(bench.get("seed"), "aggregate_mismatch", "benchmark.seed", minimum=0)
    require(isinstance(bench.get("python"), str) and isinstance(bench.get("platform"), str), "schema_error", "benchmark python/platform missing")
    for policy_key in ("connection_policy", "concurrency_policy", "cache_policy"):
        require(isinstance(bench.get(policy_key), str) and bench[policy_key], "schema_error", f"benchmark.{policy_key} missing")
    lat = str(bench.get("latency_definition", ""))
    require("not production SLO" in lat and "excludes setup" in lat and "warmup" in lat and "validation" in lat and
            "workflow_started_ms" in lat and "workflow_ended_ms" in lat and "noisy_scheduling" in lat,
            "schema_error", "latency definition must state real boundaries, noise flagging, separation and non-SLO diagnostic scope")
    require(bench.get("timing_policy") == EXPECTED_TIMING_POLICY, "timing_mismatch",
            "benchmark.timing_policy does not match the frozen timing/noise contract", bench.get("timing_policy"))
    metric_defs = require_dict(bench.get("metric_definitions"), "schema_error", "benchmark.metric_definitions")
    for key in ("request", "http", "response_body_bytes", "raw_response_bodies", "validation_http", "latency_percentiles",
                "timing_quality", "bytes_comparison"):
        require(isinstance(metric_defs.get(key), str) and metric_defs[key], "schema_error", f"metric definition missing: {key}")
    require("not a tokenizer count" in metric_defs["response_body_bytes"] and "proxy" in metric_defs["response_body_bytes"].lower(),
            "token_claim_rejected", "response_body_bytes definition must state byte proxy and non-tokenizer scope")
    require("no tokenizer" in metric_defs["bytes_comparison"].lower() and "no llm token" in metric_defs["bytes_comparison"].lower(),
            "token_claim_rejected", "bytes_comparison must explicitly deny tokenizer/LLM token claims")
    require("excluded from workflow" in metric_defs["validation_http"] or "excluded from" in metric_defs["validation_http"],
            "schema_error", "validation_http exclusion boundary missing")
    taxonomy = require_dict(bench.get("classification_taxonomy"), "schema_error", "benchmark.classification_taxonomy")
    for key in ("correct", "partial", "missing", "extra", "unknown", "failed"):
        require(isinstance(taxonomy.get(key), str) and taxonomy[key], "schema_error", f"classification taxonomy missing: {key}")

    binary = require_dict(report.get("binary"), "binary_invalid", "report.binary")
    require(isinstance(binary.get("file_name"), str) and binary["file_name"], "binary_invalid", "binary file_name missing")
    require_hex(binary.get("sha256"), 64, "binary_invalid", "binary sha256")
    require_int(binary.get("size"), "binary_invalid", "binary size", minimum=1)
    build = require_dict(binary.get("build_info"), "binary_invalid", "binary.build_info")
    require(build.get("dirty") is False and build.get("dirty_label") == "false", "binary_invalid", "benchmark binary must have clean build-info (dirty=false)")
    require_hex(build.get("commit"), 40, "binary_invalid", "binary build commit")
    require_int(build.get("index_format"), "binary_invalid", "binary index_format", minimum=1)
    require(isinstance(build.get("version"), str) and build["version"], "binary_invalid", "binary version missing")
    require_hex(binary.get("repo_head"), 40, "binary_invalid", "binary repo_head")

    corpus = require_dict(report.get("corpus"), "corpus_mismatch", "report.corpus")
    tasks_corpus = tasks_doc["corpus"]
    for key in ("repository", "upstream_url", "tag", "commit", "digest_sha256", "file_count", "total_bytes", "id", "truth_method", "boundary", "language_coverage", "source_manifest", "generation_b_extra_file", "generation_b_note"):
        require(corpus.get(key) == tasks_corpus.get(key), "corpus_mismatch", f"report corpus.{key} mismatch")
    require(corpus.get("slice_paths") == [e["path"] for e in corpus_manifest["corpus"]["files"]], "corpus_mismatch", "report slice paths mismatch")
    require(corpus.get("files") == corpus_manifest["corpus"]["files"], "corpus_mismatch", "report per-file bytes/sha256/git_blob_sha1 mismatch")
    require(corpus.get("source") in {"fetch", "local_corpus_dir"}, "corpus_mismatch", "corpus source mode invalid")
    tv = require_dict(corpus.get("truth_verification"), "corpus_mismatch", "corpus.truth_verification")
    for key in ("raw_blob_bytes_sha256_git_sha1_verified", "capture_git_show_blob_verified", "oracle_recomputed_from_raw_blobs", "manifest_golden_cross_checked"):
        require(tv.get(key) is True, "corpus_mismatch", f"corpus truth verification flag missing: {key}")
    cap = require_dict(corpus.get("capture"), "corpus_mismatch", "corpus.capture")
    for gen, nfiles in (("generation_a", 7), ("generation_b", 8)):
        g = require_dict(cap.get(gen), "corpus_mismatch", f"corpus.capture.{gen}")
        require_hex(g.get("capture_commit"), 40, "corpus_mismatch", f"corpus.capture.{gen}.capture_commit")
        require(g.get("files") == nfiles and g.get("upstream_blobs_unchanged") is True, "corpus_mismatch", f"corpus.capture.{gen} mismatch")
    require(cap.get("dirty_worktree_used") is False, "corpus_mismatch", "this benchmark must not use a dirty worktree")

    index = require_dict(report.get("index"), "schema_error", "report.index")
    pin_a, pin_b = index.get("pin_a"), index.get("pin_b")
    require(isinstance(pin_a, str) and len(pin_a) >= 4 and isinstance(pin_b, str) and len(pin_b) >= 4 and pin_a != pin_b, "pin_mismatch",
            "index pins invalid or equal", {"pin_a": pin_a, "pin_b": pin_b})
    require(index.get("pins_differ") is True, "pin_mismatch", "index pins_differ must be true")
    require(index.get("pins_used_by_tasks") == ["pin_a"], "pin_mismatch", "all workflow tasks must use pin_a only")
    require(index.get("index_format") == build.get("index_format"), "binary_invalid", "index format mismatch")
    require(index.get("task_manifest_schema") == TASK_SCHEMA and index.get("task_count") == 2, "task_set_mismatch", "index manifest metadata mismatch")
    require(index.get("a_files") == 7 and index.get("b_files") == 8, "corpus_mismatch", "index A/B file counts mismatch")

    setup = require_dict(report.get("setup"), "timing_mismatch", "report.setup")
    require(setup.get("excluded_from_task_ms") is True, "timing_mismatch", "setup must be excluded from task latency")
    setup_parts = 0.0
    for key in ("corpus_load_ms", "corpus_verify_ms", "capture_ms", "index_build_ms", "server_start_ms", "total_setup_ms"):
        setup_parts += require_number(setup.get(key), "timing_mismatch", f"setup.{key}", minimum=0) if key != "total_setup_ms" else 0.0
    require(approx(setup.get("total_setup_ms"), setup_parts, 0.05), "timing_mismatch", "setup total does not equal component sum")

    warm = require_dict(report.get("warmup"), "validation_accounting_mismatch", "report.warmup")
    require(warm.get("excluded_from_task_metrics") is True, "validation_accounting_mismatch", "warmup must be excluded from task metrics")
    require(warm.get("passes") == warmup, "validation_accounting_mismatch", "warmup passes != benchmark.warmup")
    require(warm.get("units_executed") == warmup * 4, "validation_accounting_mismatch", "warmup units count mismatch")
    require(warm.get("requests") == warmup * 14, "validation_accounting_mismatch", "warmup request count mismatch", warm.get("requests"))
    require_int(warm.get("request_body_bytes"), "bytes_mismatch", "warmup.request_body_bytes", minimum=0)
    require_int(warm.get("response_body_bytes"), "bytes_mismatch", "warmup.response_body_bytes", minimum=0)
    require_number(warm.get("elapsed_ms"), "timing_mismatch", "warmup.elapsed_ms", minimum=0)

    tasks = require_list(report.get("tasks"), "schema_error", "report.tasks")
    ids = [t.get("id") if isinstance(t, dict) else None for t in tasks]
    require(len(ids) == len(set(ids)) and ids == TASK_IDS, "task_set_mismatch", "task set/order mismatch", ids)
    manifest_by_id = {t["id"]: t for t in tasks_doc["tasks"]}
    bodies = _load_raw_response_bodies(report)
    _validate_raw_body_references(report, bodies)
    schedule = require_list((report.get("aggregate") or {}).get("schedule"), "aggregate_mismatch", "aggregate.schedule")
    require(len(schedule) == repeats, "aggregate_mismatch", "schedule repeat count mismatch")
    base_units = [(tid, arm) for tid in TASK_IDS for arm in ARM_IDS]
    for r, row in enumerate(schedule):
        expected_units = list(base_units)
        random.Random(seed + r).shuffle(expected_units)
        require(row == [f"{tid}:{arm}" for tid, arm in expected_units], "aggregate_mismatch",
                f"schedule[{r}] does not match fixed-seed deterministic interleaving")

    per_repeat_totals: dict[tuple[str, str], dict[str, Any]] = {}
    all_arm_sums: dict[str, dict[str, int]] = {"http": {"req": 0, "reqb": 0, "respb": 0}, "context": {"req": 0, "reqb": 0, "respb": 0}}
    overall_evidence_total = 0
    overall_evidence_matched = 0
    overall_returned = 0
    overall_correct = 0
    overall_cats = {k: 0 for k in ("correct", "partial", "missing", "extra", "unknown", "failed")}
    tasks_by_id = {t["id"]: t for t in tasks}
    all_arms_correct = True
    all_equivalence = True
    for task in tasks:
        task = require_dict(task, "schema_error", "task")
        tid = task["id"]
        exp = manifest_by_id[tid]
        for key in ("title", "expected_status", "expected_classification", "evidence_class", "oracle", "workflow"):
            require(task.get(key) == exp.get(key), "task_truth_mismatch", f"{tid}: {key} differs from frozen task manifest")
        reps = require_list(task.get("repeats"), "aggregate_mismatch", f"{tid}.repeats")
        require(len(reps) == repeats, "aggregate_mismatch", f"{tid}: repeats count mismatch", {"expected": repeats, "actual": len(reps)})
        arm_totals: dict[str, dict[str, Any]] = {
            arm: {"samples": [], "req_counts": [], "req_bytes": [], "resp_bytes": [], "cats": {k: 0 for k in ("correct", "partial", "missing", "extra", "unknown", "failed")},
                  "ev_total": 0, "ev_matched": 0, "returned": 0, "correct": 0} for arm in ARM_IDS}
        for ri, raw_rep in enumerate(reps):
            rep = require_dict(raw_rep, "schema_error", f"{tid}.repeats[{ri}]")
            label = f"{tid}[{ri}]"
            require(rep.get("repeat") == ri, "schema_error", f"{label}: repeat index mismatch")
            arms = require_dict(rep.get("arms"), "schema_error", f"{label}.arms")
            require(set(arms) == set(ARM_IDS), "schema_error", f"{label}: arms must be exactly http/context")
            for arm_id in ARM_IDS:
                res = _validate_arm_result(tid, arm_id, arms[arm_id], pin_a, exp, bodies, f"{label}.{arm_id}")
                arm = arms[arm_id]
                if arm.get("status") == "ok":
                    require(arm["request_count"] == EXPECTED_REQUESTS[(tid, arm_id)], "http_count_mismatch", f"{label}.{arm_id}: request count mismatch")
                else:
                    require(arm["request_count"] <= EXPECTED_REQUESTS[(tid, arm_id)], "http_count_mismatch", f"{label}.{arm_id}: too many requests for non-ok arm")
                if arm["result_category"] != "correct":
                    all_arms_correct = False
                arm_totals[arm_id]["samples"].append(round(float(arm["task_ms"]), 3))
                arm_totals[arm_id]["req_counts"].append(arm["request_count"])
                arm_totals[arm_id]["req_bytes"].append(arm["request_body_bytes"])
                arm_totals[arm_id]["resp_bytes"].append(arm["response_body_bytes"])
                arm_totals[arm_id]["cats"][arm["result_category"]] += 1
                arm_totals[arm_id]["ev_total"] += res["checks_total"]
                arm_totals[arm_id]["ev_matched"] += res["checks_matched"]
                arm_totals[arm_id]["returned"] += res["returned"]
                arm_totals[arm_id]["correct"] += res["correct"]
                all_arm_sums[arm_id]["req"] += arm["request_count"]
                all_arm_sums[arm_id]["reqb"] += arm["request_body_bytes"]
                all_arm_sums[arm_id]["respb"] += arm["response_body_bytes"]
                overall_evidence_total += res["checks_total"]
                overall_evidence_matched += res["checks_matched"]
                overall_returned += res["returned"]
                overall_correct += res["correct"]
                overall_cats[arm["result_category"]] += 1
            # Recompute cross-arm equivalence.
            eq_expected = _arm_equivalence(tid, arms["http"], arms["context"])
            reported_eq = require_dict(rep.get("equivalence"), "evidence_mismatch", f"{label}.equivalence")
            require(reported_eq.get("task") == tid, "evidence_mismatch", f"{label}.equivalence.task mismatch")
            for key, val in eq_expected.items():
                require(reported_eq.get(key) is val, "evidence_mismatch", f"{label}.equivalence.{key} does not match recomputed arm equivalence",
                        {"recorded": reported_eq.get(key), "recomputed": val})
            if eq_expected["all_equal"] is not True:
                all_equivalence = False
        # Task arm aggregates.
        agg = require_dict(task.get("aggregate"), "aggregate_mismatch", f"{tid}.aggregate")
        agg_arms = require_dict(agg.get("arms"), "aggregate_mismatch", f"{tid}.aggregate.arms")
        require(set(agg_arms) == set(ARM_IDS), "aggregate_mismatch", f"{tid}.aggregate arms mismatch")
        recomputed_aggs = {}
        for arm_id in ARM_IDS:
            arm_results = [rep["arms"][arm_id] for rep in reps]
            rc = _arm_aggregate(arm_results, EXPECTED_REQUESTS[(tid, arm_id)], EXPECTED_PHASES[(tid, arm_id)])
            recomputed_aggs[arm_id] = rc
            require(agg_arms[arm_id] == rc, "aggregate_mismatch", f"{tid}.aggregate.arms.{arm_id} does not match recomputed repeats",
                    {"recorded": agg_arms[arm_id], "recomputed": rc})
        http_agg, ctx_agg = recomputed_aggs["http"], recomputed_aggs["context"]
        http_resp = http_agg["response_body_bytes_per_workflow"]
        ctx_resp = ctx_agg["response_body_bytes_per_workflow"]
        http_req = http_agg["request_body_bytes_per_workflow"]
        ctx_req = ctx_agg["request_body_bytes_per_workflow"]
        comp_expected = {
            "request_count_delta_context_minus_http": ctx_agg["request_count_per_workflow"] - http_agg["request_count_per_workflow"],
            "dependent_phases_equal": http_agg["dependent_phases"] == ctx_agg["dependent_phases"],
            "phase_count_equal": len(EXPECTED_WORKFLOW_ARMS[tid]["http"]["phases"]) == len(EXPECTED_WORKFLOW_ARMS[tid]["context"]["phases"]),
            "request_body_bytes_delta_context_minus_http": (ctx_req - http_req) if (ctx_req is not None and http_req is not None) else None,
            "response_body_bytes_delta_context_minus_http": (ctx_resp - http_resp) if (ctx_resp is not None and http_resp is not None) else None,
            "context_returns_fewer_response_bytes": (ctx_resp < http_resp) if (ctx_resp is not None and http_resp is not None) else None,
            "p50_ms_delta_context_minus_http": round(ctx_agg["task_ms"]["p50_ms"] - http_agg["task_ms"]["p50_ms"], 3),
            "p95_ms_delta_context_minus_http": round(ctx_agg["task_ms"]["p95_ms"] - http_agg["task_ms"]["p95_ms"], 3),
            "context_faster_p50": ctx_agg["task_ms"]["p50_ms"] < http_agg["task_ms"]["p50_ms"],
            "context_faster_p95": ctx_agg["task_ms"]["p95_ms"] < http_agg["task_ms"]["p95_ms"],
        }
        comp = require_dict(agg.get("comparison"), "aggregate_mismatch", f"{tid}.aggregate.comparison")
        for key, val in comp_expected.items():
            require(comp.get(key) == val, "aggregate_mismatch", f"{tid}.aggregate.comparison.{key} does not match recomputed byte/latency accounting",
                    {"recorded": comp.get(key), "recomputed": val})
        note = str(comp.get("bytes_proxy_note", "")).lower()
        require("proxy" in note and "no guarantee" in note and "token" in note, "token_claim_rejected",
                f"{tid}.aggregate.comparison.bytes_proxy_note must state proxy/non-token/no-guarantee boundary")
        eq_agg = require_dict(agg.get("equivalence"), "aggregate_mismatch", f"{tid}.aggregate.equivalence")
        mismatched = [rep["repeat"] for rep in reps if _arm_equivalence(tid, rep["arms"]["http"], rep["arms"]["context"])["all_equal"] is not True]
        require(eq_agg.get("all_repeats_equivalent") is (not mismatched) and eq_agg.get("mismatched_repeats") == mismatched,
                "aggregate_mismatch", f"{tid}.aggregate.equivalence mismatch")
        if mismatched:
            all_equivalence = False

    # Overall aggregate + summary.
    noisy_workflows = 0
    for task in tasks:
        for arm_id in ARM_IDS:
            noisy_workflows += int(task["aggregate"]["arms"][arm_id]["timing_quality"]["noisy_samples"])
    overall_expected = {
        "measured_repeats": repeats,
        "measured_workflows_total": repeats * 4,
        "result_category_counts": overall_cats,
        "evidence_checks_total": overall_evidence_total,
        "evidence_checks_matched": overall_evidence_matched,
        "correct_evidence_rate": round(overall_evidence_matched / overall_evidence_total, 6) if overall_evidence_total else 0.0,
        "returned_reference_citations_total": overall_returned,
        "correct_reference_citations_total": overall_correct,
        "correct_reference_citation_rate": round(overall_correct / overall_returned, 6) if overall_returned else 0.0,
        "workflow_request_count_total": {arm: all_arm_sums[arm]["req"] for arm in ARM_IDS},
        "workflow_request_body_bytes_total": {arm: all_arm_sums[arm]["reqb"] for arm in ARM_IDS},
        "workflow_response_body_bytes_total": {arm: all_arm_sums[arm]["respb"] for arm in ARM_IDS},
        "bytes_are_proxy_only": True,
        "tokenization_measured": False,
        "timing_quality": {
            "threshold_ms": TIMING_NOISE_THRESHOLD_MS,
            "noisy_scheduling_workflows": noisy_workflows,
            "included_in_primary_latency": True,
            "exclusion_policy": TIMING_EXCLUSION_POLICY,
        },
    }
    agg_top = require_dict(report.get("aggregate"), "aggregate_mismatch", "report.aggregate")
    overall = require_dict(agg_top.get("overall"), "aggregate_mismatch", "aggregate.overall")
    for key, val in overall_expected.items():
        require(overall.get(key) == val, "aggregate_mismatch", f"aggregate.overall.{key} mismatch", {"recorded": overall.get(key), "expected": val})
    per_expected = {}
    for task in tasks:
        per_expected[task["id"]] = {arm: {
            "p50_ms": task["aggregate"]["arms"][arm]["task_ms"]["p50_ms"],
            "p95_ms": task["aggregate"]["arms"][arm]["task_ms"]["p95_ms"],
        } for arm in ARM_IDS}
    require(overall.get("per_task_arm") == per_expected, "aggregate_mismatch", "aggregate.overall.per_task_arm mismatch")

    summary = require_dict(report.get("summary"), "aggregate_mismatch", "report.summary")
    summary_expected = {
        "task_count": 2,
        "arm_count": 2,
        "repeats": repeats,
        "checked_workflows": repeats * 4,
        "result_category_counts": overall_cats,
        "correct_evidence_rate": overall_expected["correct_evidence_rate"],
        "correct_reference_citation_rate": overall_expected["correct_reference_citation_rate"],
        "tokenization_measured": False,
        "bytes_are_proxy_only": True,
    }
    require(summary == summary_expected, "aggregate_mismatch", "report summary mismatch", {"recorded": summary, "expected": summary_expected})

    validation_failed = _validate_validation_section(report.get("validation"), pin_a, tasks_by_id, tasks, repeats, bodies)
    expected_ok = bool(all_arms_correct and all_equivalence and validation_failed == 0 and
                       all(tasks_doc["corpus"][k] == corpus_manifest["corpus"][k] for k in ("commit", "digest_sha256", "total_bytes")))
    require(report.get("ok") is expected_ok, "evidence_mismatch",
            "report ok flag does not match recomputed workflow success/partial state",
            {"recorded": report.get("ok"), "expected": expected_ok})
    require(report.get("status") == ("success" if expected_ok else "failed"), "evidence_mismatch",
            "report status does not match recomputed workflow success/partial state",
            {"recorded": report.get("status"), "expected": "success" if expected_ok else "failed"})

    limitations = require_list(report.get("limitations"), "schema_error", "limitations")
    joined = " ".join(str(x) for x in limitations).lower()
    require(len(limitations) >= 5 and "l1" in joined and "scip" in joined and "not production slo" in joined and
            "no mcp" in joined and "proxy" in joined and "not a token count" in joined and "unknown" in joined and
            "evaluated or executed as instructions" in joined and "exact_path" in joined and "validation" in joined and
            "raw_response_bodies" in joined and "noisy_scheduling" in joined,
            "schema_error", "limitations must distinguish L1/SCIP, no MCP arm, non-SLO, proxy/non-token bytes, exact_path pages, validation separation, raw-body binding, timing noise and untrusted source data")
    _scan_token_claims(report)
    require(set(bodies) and len(bodies) > 0, "bytes_mismatch", "raw_response_bodies must be non-empty")

    arm_summaries = {}
    for task in tasks:
        arm_summaries[task["id"]] = {}
        for arm_id in ARM_IDS:
            a = task["aggregate"]["arms"][arm_id]
            arm_summaries[task["id"]][arm_id] = {
                "p50_ms": a["task_ms"]["p50_ms"],
                "p95_ms": a["task_ms"]["p95_ms"],
                "request_count_per_workflow": a["request_count_per_workflow"],
                "dependent_phases": a["dependent_phases"],
                "response_body_bytes_per_workflow": a["response_body_bytes_per_workflow"],
                "result_category_counts": a["result_category_counts"],
            }
    return {
        "schema": VERIFY_SCHEMA,
        "ok": True,
        "status": "success",
        "mode": "agent_workflow_ab",
        "task_count": 2,
        "arm_count": 2,
        "checked_repeats": repeats * 4,
        "pin_a": pin_a,
        "pin_b": pin_b,
        "binary_commit": build["commit"],
        "binary_dirty": False,
        "corpus_commit": corpus["commit"],
        "correct_evidence_rate": overall_expected["correct_evidence_rate"],
        "correct_reference_citation_rate": overall_expected["correct_reference_citation_rate"],
        "timing_quality": overall_expected["timing_quality"],
        "raw_response_bodies_count": len(bodies),
        "benchmark_status": report["status"],
        "benchmark_ok": report["ok"],
        "tasks": [{"id": tid, "arms": arm_summaries[tid]} for tid in TASK_IDS],
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", required=True)
    parser.add_argument("--tasks", default=str(TASKS_PATH))
    parser.add_argument("--corpus-manifest", default=str(CORPUS_MANIFEST_PATH))
    parser.add_argument("--old-tasks", default=str(OLD_TASKS_PATH))
    args = parser.parse_args(argv)
    try:
        report = json.loads(Path(args.report).read_text(encoding="utf-8"))
        corpus_manifest = json.loads(Path(args.corpus_manifest).read_text(encoding="utf-8"))
        tasks_path = Path(args.old_tasks) if isinstance(report, dict) and report.get("schema") == OLD_REPORT_SCHEMA else Path(args.tasks)
        tasks_doc = json.loads(tasks_path.read_text(encoding="utf-8"))
        result = verify_report(report, tasks_doc, corpus_manifest)
        sys.stdout.write(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
        return 0
    except FileNotFoundError as exc:
        payload = {"schema": VERIFY_SCHEMA, "ok": False, "status": "failed", "error": {"code": "input_error", "message": str(exc), "details": None}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    except json.JSONDecodeError as exc:
        payload = {"schema": VERIFY_SCHEMA, "ok": False, "status": "failed", "error": {"code": "input_error", "message": f"invalid JSON: {exc}", "details": None}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    except VerifyError as exc:
        payload = {"schema": VERIFY_SCHEMA, "ok": False, "status": "failed", "error": {"code": exc.code, "message": exc.message, "details": exc.details}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    except Exception as exc:
        payload = {"schema": VERIFY_SCHEMA, "ok": False, "status": "failed", "error": {"code": "internal_error", "message": str(exc), "details": None}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1


if __name__ == "__main__":
    sys.exit(main())
