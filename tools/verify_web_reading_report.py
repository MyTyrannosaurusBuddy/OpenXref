#!/usr/bin/env python3
"""Fail-closed verifier for the real-project Web reading benchmark report (#161).

Checks the report against the frozen task truth manifest and pinned public
corpus manifest: exact task set, per-repeat evidence against raw Git-derived
truth, pins, HTTP/action/byte counts, timing aggregates and summary totals.
Missing tasks, extra tasks, forged counts, wrong pins or mismatched evidence
are rejected with a typed JSON error and non-zero exit status.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import re
import sys
from pathlib import Path
from typing import Any

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
DEFAULT_TASKS = TOOLS / "real-project-web-reading.tasks.json"
VERIFY_SCHEMA = "openxref-web-reading-report-verification-v1"
REPORT_SCHEMA = "openxref-web-reading-benchmark-v1"
TASK_SCHEMA = "openxref-web-reading-tasks-v1"
EXPECTED_TASK_IDS = [
    "search_definition_read",
    "long_file_outline_find",
    "ambiguous_candidate_selection",
    "refs_preview_and_return",
    "permalink_new_page",
    "negative_controls",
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


def median_value(values: list[float]) -> float:
    ordered = sorted(values)
    mid = len(ordered) // 2
    if len(ordered) % 2 == 1:
        return ordered[mid]
    return (ordered[mid - 1] + ordered[mid]) / 2.0


def approx(a: Any, b: Any, tol: float = 0.002) -> bool:
    return (
        isinstance(a, (int, float))
        and isinstance(b, (int, float))
        and not isinstance(a, bool)
        and not isinstance(b, bool)
        and math.isfinite(float(a))
        and math.isfinite(float(b))
        and abs(float(a) - float(b)) <= tol
    )


def require_number(value: Any, code: str, label: str, *, minimum: float | None = None) -> float:
    require(
        isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(float(value)),
        code,
        f"{label} must be a finite number",
        value,
    )
    number = float(value)
    if minimum is not None:
        require(number >= minimum, code, f"{label} must be >= {minimum}", value)
    return number


def require_int(value: Any, code: str, label: str, *, minimum: int | None = None) -> int:
    require(
        isinstance(value, int) and not isinstance(value, bool),
        code,
        f"{label} must be an integer",
        value,
    )
    if minimum is not None:
        require(value >= minimum, code, f"{label} must be >= {minimum}", value)
    return value


def require_dict(value: Any, code: str, label: str) -> dict[str, Any]:
    require(isinstance(value, dict), code, f"{label} must be an object", value)
    return value


def require_list(value: Any, code: str, label: str) -> list[Any]:
    require(isinstance(value, list), code, f"{label} must be an array", value)
    return value


def require_hex(value: Any, length: int, code: str, label: str) -> str:
    require(
        isinstance(value, str)
        and len(value) == length
        and all(c in "0123456789abcdef" for c in value),
        code,
        f"{label} must be {length} lowercase hex characters",
        value,
    )
    return value


def validate_manifest(tasks_doc: dict[str, Any], corpus_manifest: dict[str, Any]) -> None:
    require(tasks_doc.get("schema") == TASK_SCHEMA, "schema_error", "unexpected task manifest schema")
    corpus = require_dict(tasks_doc.get("corpus"), "schema_error", "tasks.corpus")
    expected_corpus = corpus_manifest["corpus"]
    require(corpus.get("commit") == expected_corpus["commit"], "corpus_mismatch", "task manifest commit differs from public corpus manifest")
    require(corpus.get("repository") == expected_corpus["repository"], "corpus_mismatch", "task manifest repository differs")
    require(corpus.get("tag") == expected_corpus.get("tag"), "corpus_mismatch", "task manifest tag differs")
    require(corpus.get("file_count") == len(expected_corpus["files"]), "corpus_mismatch", "task manifest file count differs")
    require(corpus.get("total_bytes") == sum(f["bytes"] for f in expected_corpus["files"]), "corpus_mismatch", "task manifest total bytes differs")
    require(corpus.get("digest_sha256") == expected_corpus.get("digest_sha256"), "corpus_mismatch", "task manifest digest differs")
    require(
        corpus.get("slice_paths") == [f["path"] for f in expected_corpus["files"]],
        "corpus_mismatch",
        "task manifest slice paths differ from public corpus manifest",
    )
    tasks = require_list(tasks_doc.get("tasks"), "schema_error", "tasks")
    require([t.get("id") for t in tasks] == EXPECTED_TASK_IDS, "task_set_mismatch", "task manifest task ids differ from frozen task set")
    # Internal consistency of frozen truth values.
    by_id = {t["id"]: t for t in tasks}
    for task in tasks:
        require(task.get("expected_status") in {"success", "partial"}, "schema_error", f"invalid expected_status for {task.get('id')}")
        require(isinstance(task.get("expected_classification"), str) and task["expected_classification"], "schema_error", f"missing expected_classification for {task['id']}")
        truth = require_dict(task.get("truth"), "schema_error", f"{task['id']}.truth")
        if task["id"] == "long_file_outline_find":
            entries = require_list(truth.get("find_entries"), "truth_mismatch", "W2 find_entries")
            require(len(entries) == 20, "truth_mismatch", "W2 find_entries must contain 20 entries")
            require(sha256_json(entries) == truth.get("find_entries_sha256"), "truth_mismatch", "W2 find_entries_sha256 mismatch")
            require(int(truth["selected_find_index"]) == 19, "truth_mismatch", "W2 selected index mismatch")
            selected = truth["selected_entry"]
            entry = entries[19]
            for key in ("path", "line0", "line1", "start_character", "end_character", "start_byte", "end_byte"):
                require(selected.get(key) == entry.get(key), "truth_mismatch", f"W2 selected_entry.{key} differs from entries[19]")
            require(sha256_text(truth["target_window"]["line_text"]) == truth["target_window"]["line_sha256"], "truth_mismatch", "W2 target line hash mismatch")
        elif task["id"] == "search_definition_read":
            require(sha256_text(truth["line_text"]) == truth["line_sha256"], "truth_mismatch", "W1 line hash mismatch")
            require(truth["line_text"][truth["start_character"]:truth["end_character"]] == truth["symbol"], "truth_mismatch", "W1 symbol slice mismatch")
        elif task["id"] == "refs_preview_and_return":
            require(sha256_text(truth["definition"]["line_text"]) == truth["definition"]["line_sha256"], "truth_mismatch", "W4 definition hash mismatch")
            for line in truth["preview"]["lines"]:
                require(sha256_text(line["text"]) == line["sha256"], "truth_mismatch", "W4 preview line hash mismatch")
        elif task["id"] == "negative_controls":
            decl = truth["partial_declaration_only"]
            require(sha256_text(decl["hit_line_text"]) == decl["hit_line_sha256"], "truth_mismatch", "W6 hit line hash mismatch")
            require(decl["declaration_loc_label"] == "kernel/sched/pelt.h:5:5", "truth_mismatch", "W6 declaration loc mismatch")


def validate_http_phase(phase: Any, label: str, *, require_api: bool = False) -> dict[str, int]:
    obj = require_dict(phase, "http_count_mismatch", label)
    requests = require_int(obj.get("requests"), "http_count_mismatch", f"{label}.requests", minimum=0)
    total_bytes = require_int(obj.get("total_response_bytes"), "http_count_mismatch", f"{label}.total_response_bytes", minimum=0)
    api_requests = require_int(obj.get("api_requests"), "http_count_mismatch", f"{label}.api_requests", minimum=0)
    api_bytes = require_int(obj.get("api_response_bytes"), "http_count_mismatch", f"{label}.api_response_bytes", minimum=0)
    exchanges = require_list(obj.get("exchanges"), "http_count_mismatch", f"{label}.exchanges")
    require(len(exchanges) == requests, "http_count_mismatch", f"{label}: requests != len(exchanges)", {"requests": requests, "exchanges": len(exchanges)})
    computed_total = 0
    computed_api_count = 0
    computed_api_bytes = 0
    for index, raw in enumerate(exchanges):
        ex = require_dict(raw, "http_count_mismatch", f"{label}.exchanges[{index}]")
        method = ex.get("method")
        path = ex.get("path")
        status = ex.get("status")
        size = ex.get("bytes")
        api = ex.get("api")
        require(isinstance(method, str) and method in {"GET", "POST", "HEAD", "PUT", "DELETE", "PATCH"}, "http_count_mismatch", f"{label}: invalid method", ex)
        require(isinstance(path, str) and path.startswith("/"), "http_count_mismatch", f"{label}: invalid path", ex)
        require_int(status, "http_count_mismatch", f"{label}.status", minimum=0)
        require_int(size, "http_count_mismatch", f"{label}.bytes", minimum=0)
        require(isinstance(api, bool), "http_count_mismatch", f"{label}: api flag must be bool", ex)
        require(api == path.startswith("/api/v1/"), "http_count_mismatch", f"{label}: api flag/path mismatch", ex)
        computed_total += size
        if api:
            computed_api_count += 1
            computed_api_bytes += size
    require(computed_total == total_bytes, "http_count_mismatch", f"{label}: response byte total does not equal exchange sum", {"declared": total_bytes, "computed": computed_total})
    require(computed_api_count == api_requests, "http_count_mismatch", f"{label}: api request count does not equal exchange count", {"declared": api_requests, "computed": computed_api_count})
    require(computed_api_bytes == api_bytes, "http_count_mismatch", f"{label}: api response byte total does not equal exchange sum", {"declared": api_bytes, "computed": computed_api_bytes})
    if require_api:
        require(api_requests >= 1 and api_bytes > 0, "http_count_mismatch", f"{label}: expected at least one API response", obj)
    return {"requests": requests, "total_response_bytes": total_bytes, "api_requests": api_requests, "api_response_bytes": api_bytes}


def validate_actions_and_metrics(repeat: dict[str, Any], repeat_label: str) -> dict[str, Any]:
    actions = require_dict(repeat.get("actions"), "action_count_mismatch", f"{repeat_label}.actions")
    clicks = require_int(actions.get("clicks"), "action_count_mismatch", "clicks", minimum=0)
    keys = require_int(actions.get("key_presses"), "action_count_mismatch", "key_presses", minimum=0)
    text_inputs = require_int(actions.get("text_inputs"), "action_count_mismatch", "text_inputs", minimum=0)
    scrolls = require_int(actions.get("scrolls"), "action_count_mismatch", "scrolls", minimum=0)
    total = require_int(actions.get("total_actions"), "action_count_mismatch", "total_actions", minimum=0)
    require(total == clicks + keys + text_inputs + scrolls, "action_count_mismatch", f"{repeat_label}: total_actions does not equal declared action sum", actions)
    require_int(actions.get("waits"), "action_count_mismatch", "waits", minimum=0)
    require_number(actions.get("waited_ms"), "action_count_mismatch", "waited_ms", minimum=0)
    timing = require_dict(repeat.get("timing"), "timing_mismatch", f"{repeat_label}.timing")
    initial_ms = require_number(timing.get("initial_load_ms"), "timing_mismatch", "initial_load_ms", minimum=0)
    task_ms = require_number(timing.get("task_ms"), "timing_mismatch", "task_ms", minimum=0)
    require(initial_ms > 0 and task_ms > 0, "timing_mismatch", f"{repeat_label}: timings must be positive", timing)
    http = require_dict(repeat.get("http"), "http_count_mismatch", f"{repeat_label}.http")
    init = validate_http_phase(http.get("initial_load"), f"{repeat_label}.http.initial_load", require_api=True)
    ops = validate_http_phase(http.get("task_operations"), f"{repeat_label}.http.task_operations", require_api=True)
    require(init["total_response_bytes"] > 0 and ops["total_response_bytes"] > 0, "http_count_mismatch", f"{repeat_label}: response bytes must be positive", http)
    return {
        "task_ms": float(timing["task_ms"]),
        "initial_load_ms": float(timing["initial_load_ms"]),
        "http": {"initial_load": init, "task_operations": ops},
        "actions": actions,
    }


def validate_w1(observed: dict[str, Any], truth: dict[str, Any], pin: str) -> None:
    require(observed.get("pin") == pin, "pin_mismatch", "W1 observed pin mismatch")
    require(observed.get("path") == truth["hit_path"], "evidence_mismatch", "W1 path mismatch")
    require(observed.get("line1") == truth["hit_line1"], "evidence_mismatch", "W1 line mismatch")
    require(observed.get("line_text") == truth["line_text"], "evidence_mismatch", "W1 line text mismatch")
    require(observed.get("line_sha256") == truth["line_sha256"] == sha256_text(truth["line_text"]), "evidence_mismatch", "W1 line hash mismatch")
    context = require_list(observed.get("visible_context_lines"), "evidence_mismatch", "W1 visible_context_lines")
    for ctx in truth["context"]:
        require(ctx["text"] in context, "evidence_mismatch", "W1 context line missing", ctx)
    require(observed.get("visible_context_sha256") == sha256_json(context), "evidence_mismatch", "W1 context hash mismatch")
    require(isinstance(observed.get("xref_status"), str) and "RESOLVED" in observed["xref_status"], "evidence_mismatch", "W1 xref status mismatch", observed.get("xref_status"))
    require(observed.get("xref_definition_loc") == "kernel/sched/cpufreq_schedutil.c:391:13", "evidence_mismatch", "W1 xref definition loc mismatch")
    url = require_dict(observed.get("url"), "evidence_mismatch", "W1 url")
    require(url.get("snapshot_id") == pin and url.get("path") == truth["hit_path"], "pin_mismatch", "W1 URL pin/path mismatch", url)


def validate_w2(observed: dict[str, Any], truth: dict[str, Any], pin: str) -> None:
    require(observed.get("pin") == pin, "pin_mismatch", "W2 observed pin mismatch")
    require(observed.get("path") == "kernel/sched/fair.c", "evidence_mismatch", "W2 path mismatch")
    require(observed.get("total_lines") == truth["file_total_lines"], "evidence_mismatch", "W2 total lines mismatch")
    require(observed.get("open_hit_line1") == truth["open_hit_line1"], "evidence_mismatch", "W2 open hit line mismatch")
    require(observed.get("open_hit_line_text") == truth["open_hit_line_text"], "evidence_mismatch", "W2 open hit text mismatch")
    outline_count = require_int(observed.get("outline_row_count"), "evidence_mismatch", "W2 outline_row_count", minimum=0)
    require(outline_count >= truth["outline_min_rows"], "evidence_mismatch", "W2 outline row count below minimum", outline_count)
    require(observed.get("outline_contains") == truth["outline_contains"], "evidence_mismatch", "W2 outline symbols mismatch", observed.get("outline_contains"))
    require(observed.get("find_outcome") == truth["find_outcome"], "evidence_mismatch", "W2 find outcome mismatch")
    require(observed.get("find_entries_returned") == truth["find_entries_returned"], "evidence_mismatch", "W2 find entries count mismatch")
    require(observed.get("find_matches_seen") == truth["find_matches_seen"], "evidence_mismatch", "W2 find matches_seen mismatch")
    entries = require_list(observed.get("find_entries"), "evidence_mismatch", "W2 find_entries")
    require(entries == truth["find_entries"], "evidence_mismatch", "W2 DOM entries mismatch frozen truth")
    require(sha256_json(entries) == truth["find_entries_sha256"], "evidence_mismatch", "W2 entries sha mismatch")
    require(observed.get("find_entries_sha256") == truth["find_entries_sha256"], "evidence_mismatch", "W2 observed entries sha mismatch")
    require(observed.get("selected_find_index") == truth["selected_find_index"], "evidence_mismatch", "W2 selected index mismatch")
    selected = require_dict(observed.get("selected_entry"), "evidence_mismatch", "W2 selected_entry")
    for key, value in truth["selected_entry"].items():
        require(selected.get(key) == value, "evidence_mismatch", f"W2 selected_entry.{key} mismatch", {"expected": value, "actual": selected.get(key)})
    window = require_dict(observed.get("target_window"), "evidence_mismatch", "W2 target_window")
    require(window.get("start_line") == truth["target_window"]["start_line"], "evidence_mismatch", "W2 target window start mismatch", window)
    require(window.get("end_line") == truth["target_window"]["end_line"], "evidence_mismatch", "W2 target window end mismatch", window)
    require(window.get("document_line1") == truth["target_window"]["document_line1"], "evidence_mismatch", "W2 target document line mismatch", window)
    require(window.get("line_text") == truth["target_window"]["line_text"], "evidence_mismatch", "W2 target line text mismatch", window)
    require(observed.get("filebar_lines") == truth["target_window"]["filebar_lines_text"], "evidence_mismatch", "W2 filebar lines mismatch", observed.get("filebar_lines"))
    hl = require_dict(observed.get("highlight"), "evidence_mismatch", "W2 highlight")
    require(hl.get("text") == truth["target_window"]["highlight_text"], "evidence_mismatch", "W2 highlight text mismatch")
    require(hl.get("visible") is True and hl.get("top_is_match") is True, "evidence_mismatch", "W2 highlight not visibly hit-tested", hl)
    require(require_int(hl.get("visible_source_lines"), "evidence_mismatch", "W2 visible_source_lines", minimum=0) >= 5, "evidence_mismatch", "W2 too few visible source lines", hl)
    require(require_number(hl.get("editor_height"), "evidence_mismatch", "W2 editor_height", minimum=0) > 0, "evidence_mismatch", "W2 editor height missing")
    require(require_number(hl.get("scroller_rect", {}).get("height"), "evidence_mismatch", "W2 scroller height", minimum=0) >= 120, "evidence_mismatch", "W2 scroller too short to read source", hl)
    url = require_dict(observed.get("url"), "evidence_mismatch", "W2 url")
    require(url.get("snapshot_id") == pin and url.get("path") == "kernel/sched/fair.c" and url.get("line") == "6085", "pin_mismatch", "W2 URL pin/line mismatch", url)


def validate_w3(observed: dict[str, Any], truth: dict[str, Any], pin: str) -> None:
    require(observed.get("pin") == pin, "pin_mismatch", "W3 observed pin mismatch")
    require(observed.get("path") == truth["hit_path"], "evidence_mismatch", "W3 path mismatch")
    require(observed.get("search_hit_line1") == truth["hit_line1"], "evidence_mismatch", "W3 search hit line mismatch")
    require(isinstance(observed.get("xref_status"), str) and "AMBIGUOUS" in observed["xref_status"], "evidence_mismatch", "W3 xref ambiguous status missing")
    require(observed.get("candidate_count") == truth["candidate_count"], "evidence_mismatch", "W3 candidate count mismatch")
    labels = require_list(observed.get("candidate_loc_labels"), "evidence_mismatch", "W3 candidate labels")
    require(labels == truth["candidate_loc_labels"], "evidence_mismatch", "W3 candidate labels mismatch", labels)
    require(observed.get("auto_selected") is False, "evidence_mismatch", "W3 auto_selected must be false")
    require(observed.get("selected_candidate_loc_label") == truth["selected_candidate_loc_label"], "evidence_mismatch", "W3 selected candidate label mismatch")
    selected = require_dict(observed.get("selected_definition"), "evidence_mismatch", "W3 selected definition")
    for key in ("path", "line0", "line1", "start_character", "start_character1", "line_text", "line_sha256"):
        require(selected.get(key) == truth["selected_definition"][key], "evidence_mismatch", f"W3 selected_definition.{key} mismatch")
    require(isinstance(selected.get("xref_loc_label"), str) and "kernel/sched/fair.c:4824:20" in selected["xref_loc_label"], "evidence_mismatch", "W3 xref loc label mismatch")
    post = require_dict(observed.get("post_selection_url"), "evidence_mismatch", "W3 post selection URL")
    require(post.get("snapshot_id") == pin and post.get("path") == truth["selected_definition"]["path"] and post.get("line") == truth["post_selection_url"]["line"] and post.get("char") == truth["post_selection_url"]["char"], "pin_mismatch", "W3 post selection URL mismatch", post)
    require(observed.get("classification") == "partial_ambiguous_l1", "evidence_mismatch", "W3 classification must record expected L1 partial ambiguity")


def validate_w4(observed: dict[str, Any], truth: dict[str, Any], pin: str) -> None:
    require(observed.get("pin") == pin, "pin_mismatch", "W4 observed pin mismatch")
    require(observed.get("path") == truth["definition"]["path"], "evidence_mismatch", "W4 path mismatch")
    definition = require_dict(observed.get("definition"), "evidence_mismatch", "W4 definition")
    require(definition.get("line1") == truth["definition"]["line1"], "evidence_mismatch", "W4 definition line mismatch")
    require(definition.get("line_text") == truth["definition"]["line_text"] and definition.get("line_sha256") == truth["definition"]["line_sha256"], "evidence_mismatch", "W4 definition text/hash mismatch")
    require(isinstance(observed.get("xref_status"), str) and "RESOLVED" in observed["xref_status"], "evidence_mismatch", "W4 xref status mismatch")
    require(observed.get("ref_loc_labels") == truth["ref_loc_labels"], "evidence_mismatch", "W4 ref loc labels mismatch", observed.get("ref_loc_labels"))
    preview = require_dict(observed.get("preview"), "evidence_mismatch", "W4 preview")
    require(preview.get("snapshot_id") == pin and preview.get("path") == "kernel/sched/fair.c", "pin_mismatch", "W4 preview pin/path mismatch")
    require(preview.get("reference_line0") == truth["preview"]["reference_line0"], "evidence_mismatch", "W4 preview reference line mismatch")
    require(preview.get("reference_character") == truth["preview"]["reference_character"], "evidence_mismatch", "W4 preview reference character mismatch")
    require(preview.get("window_start_line") == truth["preview"]["window_start_line"], "evidence_mismatch", "W4 preview window start mismatch")
    require(preview.get("window_end_line") == truth["preview"]["window_end_line"], "evidence_mismatch", "W4 preview window end mismatch")
    expected_lines = [line["text"] for line in truth["preview"]["lines"]]
    require(preview.get("lines") == expected_lines, "evidence_mismatch", "W4 preview line texts mismatch", preview.get("lines"))
    require(preview.get("start_marker_line1") == truth["preview"]["start_marker_line1"], "evidence_mismatch", "W4 preview start marker mismatch")
    require(preview.get("keeps_editor_url_unchanged") is True and preview.get("keeps_editor_context_unchanged") is True, "evidence_mismatch", "W4 preview must not change main editor/URL")
    ref_click = require_dict(observed.get("after_ref_click"), "evidence_mismatch", "W4 after_ref_click")
    ref_url = require_dict(ref_click.get("url"), "evidence_mismatch", "W4 ref URL")
    require(ref_url.get("snapshot_id") == pin and ref_url.get("path") == truth["definition"]["path"] and ref_url.get("line") == truth["after_ref_click_url"]["line"] and ref_url.get("char") == truth["after_ref_click_url"]["char"], "pin_mismatch", "W4 ref click URL mismatch", ref_url)
    require(ref_click.get("line1") == truth["after_ref_click_line1"] and ref_click.get("line_text") == truth["after_ref_click_line_text"], "evidence_mismatch", "W4 ref target line mismatch")
    back = require_dict(observed.get("after_back"), "evidence_mismatch", "W4 after_back")
    back_url = require_dict(back.get("url"), "evidence_mismatch", "W4 back URL")
    require(back_url.get("snapshot_id") == pin and back_url.get("path") == truth["definition"]["path"] and back_url.get("line") == truth["after_back_url"]["line"] and back_url.get("char") == truth["after_back_url"]["char"], "pin_mismatch", "W4 Back URL mismatch", back_url)
    require(back.get("line1") == truth["after_back_line1"] and back.get("line_text") == truth["after_back_line_text"], "evidence_mismatch", "W4 Back line mismatch")


def validate_w5(observed: dict[str, Any], truth: dict[str, Any], pin: str) -> None:
    require(observed.get("pin") == pin, "pin_mismatch", "W5 observed pin mismatch")
    require(observed.get("clipboard_status") == "Copied", "evidence_mismatch", "W5 clipboard copy status mismatch")
    clipboard_url = observed.get("clipboard_url")
    require(isinstance(clipboard_url, str) and clipboard_url.startswith("http://127.0.0.1:"), "evidence_mismatch", "W5 clipboard URL invalid", clipboard_url)
    params = require_dict(observed.get("clipboard_url_params"), "evidence_mismatch", "W5 clipboard params")
    require(params.get("snapshot_id") == pin and params.get("path") == truth["expected_permalink_params"]["path"] and params.get("line") == truth["expected_permalink_params"]["line"] and params.get("char") == truth["expected_permalink_params"]["char"], "pin_mismatch", "W5 clipboard permalink params mismatch", params)
    new_params = require_dict(observed.get("new_page_url_params"), "evidence_mismatch", "W5 new page params")
    for key in ("snapshot_id", "path", "line", "char"):
        require(new_params.get(key) == params.get(key), "evidence_mismatch", f"W5 new page URL param {key} mismatch", new_params)
    require(observed.get("new_page_filebar_lines") == truth["expected_filebar_lines_text"], "evidence_mismatch", "W5 new page filebar lines mismatch", observed.get("new_page_filebar_lines"))
    require(observed.get("reproduced_line1") == truth["reproduced_line1"] and observed.get("reproduced_line_text") == truth["reproduced_line_text"], "evidence_mismatch", "W5 reproduced line mismatch")
    require(observed.get("new_page_pin_matches") is True, "pin_mismatch", "W5 new page pin mismatch")


def validate_w6(observed: dict[str, Any], truth: dict[str, Any], pin: str) -> None:
    require(observed.get("pin") == pin, "pin_mismatch", "W6 observed pin mismatch")
    stats_text = observed.get("stats_text")
    require(isinstance(stats_text, str) and truth["coverage"]["stats_text_contains"] in stats_text, "evidence_mismatch", "W6 L1-only coverage stats text missing", stats_text)
    coverage = require_dict(observed.get("coverage"), "evidence_mismatch", "W6 coverage")
    require(coverage.get("l2_covered") == 0 and coverage.get("uncovered_snapshot_files") == 7, "evidence_mismatch", "W6 coverage values mismatch", coverage)
    require(coverage.get("active_origin") is None and coverage.get("by_origin") == [], "evidence_mismatch", "W6 active_origin/by_origin mismatch", coverage)
    require(coverage.get("stats_text_contains_expected") is True, "evidence_mismatch", "W6 coverage stats check false")
    controls = require_dict(observed.get("controls"), "evidence_mismatch", "W6 controls")
    dirty_search = controls.get("dirty_search_no_matches")
    require(isinstance(dirty_search, str) and "No matches" in dirty_search, "evidence_mismatch", "W6 dirty search was not a confirmed no-match", dirty_search)
    no_hit = require_dict(controls.get("no_hit_literal"), "evidence_mismatch", "W6 no_hit")
    require(no_hit.get("literal") == truth["no_hit_literal"] and no_hit.get("outcome") == "complete" and no_hit.get("hits") == 0, "evidence_mismatch", "W6 no-hit literal control mismatch", no_hit)
    require(isinstance(no_hit.get("empty"), str) and "No literal matches" in no_hit["empty"], "evidence_mismatch", "W6 no-hit empty message missing", no_hit)
    dirty_find = require_dict(controls.get("dirty_literal_find"), "evidence_mismatch", "W6 dirty_literal_find")
    require(dirty_find.get("literal") == truth["dirty_literal"] and dirty_find.get("outcome") == "complete" and dirty_find.get("hits") == 0, "evidence_mismatch", "W6 dirty literal find leaked dirty content", dirty_find)
    dirty_path = require_dict(controls.get("dirty_untracked_not_readable"), "evidence_mismatch", "W6 dirty untracked")
    require(dirty_path.get("blocked") is True and dirty_path.get("path") == truth["dirty_untracked_path"], "evidence_mismatch", "W6 dirty untracked path control mismatch", dirty_path)
    require(isinstance(dirty_path.get("error"), str) and len(dirty_path["error"]) > 0 and truth["dirty_literal"] not in dirty_path["error"], "evidence_mismatch", "W6 dirty untracked error invalid/leaks dirty content", dirty_path)
    wrong = require_dict(controls.get("wrong_pin_no_fallback"), "evidence_mismatch", "W6 wrong pin")
    require(wrong.get("prompt_contains_pin") is True and wrong.get("forbidden_data_requests") == 0 and wrong.get("url_unchanged") is True and wrong.get("find_entry_count") == 0, "evidence_mismatch", "W6 wrong pin control mismatch", wrong)
    require(isinstance(wrong.get("url"), str) and truth["wrong_pin"] in wrong["url"], "pin_mismatch", "W6 wrong pin URL mismatch", wrong.get("url"))
    decl_truth = truth["partial_declaration_only"]
    decl = require_dict(controls.get("partial_declaration_only"), "evidence_mismatch", "W6 partial declaration")
    for key in ("classification", "search_query", "hit_path", "hit_line1", "hit_line_text", "panel_text", "declaration_loc_label"):
        require(decl.get(key) == decl_truth[key], "evidence_mismatch", f"W6 partial_declaration_only.{key} mismatch", {"expected": decl_truth[key], "actual": decl.get(key)})
    require(isinstance(decl.get("xref_status"), str) and "RESOLVED" in decl["xref_status"], "evidence_mismatch", "W6 declaration xref status mismatch")
    require(decl.get("definition_is_null") is True and decl.get("origins") == ["l1"], "evidence_mismatch", "W6 declaration identity/origin control mismatch", decl)
    l1 = require_dict(controls.get("l1_only_evidence"), "evidence_mismatch", "W6 L1 evidence")
    require(l1.get("l2_covered") == 0 and l1.get("uncovered_snapshot_files") == 7 and l1.get("active_origin") is None and l1.get("by_origin") == [], "evidence_mismatch", "W6 L1 evidence fields mismatch", l1)
    require(isinstance(l1.get("note"), str) and "L1" in l1["note"] and "SCIP" in l1["note"], "evidence_mismatch", "W6 L1 evidence note missing")


TASK_VALIDATORS = {
    "search_definition_read": validate_w1,
    "long_file_outline_find": validate_w2,
    "ambiguous_candidate_selection": validate_w3,
    "refs_preview_and_return": validate_w4,
    "permalink_new_page": validate_w5,
    "negative_controls": validate_w6,
}


def verify_report(report: Any, tasks_doc: dict[str, Any], corpus_manifest: dict[str, Any]) -> dict[str, Any]:
    validate_manifest(tasks_doc, corpus_manifest)
    report = require_dict(report, "schema_error", "report")
    require(report.get("schema") == REPORT_SCHEMA, "schema_error", "unexpected report schema", report.get("schema"))
    require(report.get("ok") is True and report.get("status") == "success", "report_not_success", "report is not a successful benchmark run", {"ok": report.get("ok"), "status": report.get("status"), "error": report.get("error")})
    benchmark = require_dict(report.get("benchmark"), "schema_error", "benchmark")
    require(benchmark.get("script") == "tools/bench-web-reading.mjs", "schema_error", "unexpected benchmark script")
    require(benchmark.get("tasks_manifest") == "tools/real-project-web-reading.tasks.json", "schema_error", "unexpected tasks_manifest path")
    require(benchmark.get("input_mode") == "mouse", "schema_error", "unexpected input_mode")
    repeats = require_int(benchmark.get("repeats"), "aggregate_mismatch", "benchmark.repeats", minimum=3)
    warmup = require_int(benchmark.get("warmup"), "aggregate_mismatch", "benchmark.warmup", minimum=0)
    viewport = require_dict(benchmark.get("viewport"), "schema_error", "benchmark.viewport")
    require(viewport.get("width") == 1280 and viewport.get("height") == 720, "schema_error", "benchmark viewport must be 1280x720")
    require(isinstance(benchmark.get("node"), str) and benchmark["node"], "schema_error", "missing node version")
    require(isinstance(benchmark.get("platform"), str) and benchmark["platform"], "schema_error", "missing platform")
    browser = require_dict(report.get("browser"), "schema_error", "browser")
    require(browser.get("name") == "chromium" and isinstance(browser.get("version"), str) and browser["version"], "schema_error", "browser must be real Chromium")
    require(browser.get("headless") is True, "schema_error", "browser must be headless")

    corpus = require_dict(report.get("corpus"), "corpus_mismatch", "report.corpus")
    expected_corpus = corpus_manifest["corpus"]
    for key in ("repository", "upstream_url", "tag", "commit", "digest_sha256", "file_count", "total_bytes"):
        require(corpus.get(key) == tasks_doc["corpus"].get(key), "corpus_mismatch", f"report corpus.{key} differs from task manifest", {"expected": tasks_doc["corpus"].get(key), "actual": corpus.get(key)})
    expected_files = [
        {"path": e["path"], "bytes": e["bytes"], "sha256": e["sha256"], "git_blob_sha1": e["git_blob_sha1"]}
        for e in expected_corpus["files"]
    ]
    require(corpus.get("files") == expected_files, "corpus_mismatch", "report corpus files/hashes do not match pinned upstream manifest")
    require(corpus.get("slice_paths") == [e["path"] for e in expected_corpus["files"]], "corpus_mismatch", "report slice_paths mismatch")
    require(isinstance(corpus.get("truth_method"), str) and "git" in corpus["truth_method"].lower(), "corpus_mismatch", "truth_method must mention git-show blob truth")
    capture = require_dict(corpus.get("capture"), "corpus_mismatch", "report corpus.capture")
    require(capture.get("upstream_blobs_unchanged_in_capture") is True, "corpus_mismatch", "captured upstream blobs must be unchanged")
    require(capture.get("worktree_dirty_after_index") is True, "corpus_mismatch", "dirty exclusion capture flag missing")
    require_hex(capture.get("capture_commit"), 40, "corpus_mismatch", "capture_commit")
    dirty_mutations = require_list(capture.get("dirty_mutations"), "corpus_mismatch", "dirty_mutations")
    require(any("DIRTY_LIVE_ONLY_WEB_BENCH_61c2" in str(x) for x in dirty_mutations), "corpus_mismatch", "dirty mutation marker missing")

    binary = require_dict(report.get("binary"), "binary_invalid", "report.binary")
    require(isinstance(binary.get("path"), str) and binary["path"], "binary_invalid", "binary.path missing")
    require_hex(binary.get("sha256"), 64, "binary_invalid", "binary.sha256")
    require_int(binary.get("size"), "binary_invalid", "binary.size", minimum=1)
    build = require_dict(binary.get("build_info"), "binary_invalid", "binary.build_info")
    require(build.get("dirty") is False and build.get("dirty_label") == "false", "binary_invalid", "benchmark binary must have a clean build-info (dirty=false)")
    commit = build.get("commit")
    require(isinstance(commit, str) and re.fullmatch(r"[0-9a-f]{40}", commit) is not None, "binary_invalid", "binary build-info commit must be a full 40-hex SHA")
    require(isinstance(build.get("version"), str) and build["version"], "binary_invalid", "binary version missing")
    require_int(build.get("index_format"), "binary_invalid", "binary index_format", minimum=1)
    repo_head = binary.get("repo_head")
    require(isinstance(repo_head, str) and re.fullmatch(r"[0-9a-f]{40}", repo_head) is not None, "binary_invalid", "repo_head must be a full 40-hex SHA")

    index = require_dict(report.get("index"), "schema_error", "report.index")
    pin = index.get("pin")
    require(isinstance(pin, str) and len(pin) >= 4 and not any(c.isspace() for c in pin), "pin_mismatch", "invalid index pin", pin)
    require(index.get("task_manifest_schema") == TASK_SCHEMA, "schema_error", "index task manifest schema mismatch")
    require(index.get("task_count") == len(EXPECTED_TASK_IDS), "task_set_mismatch", "index task_count mismatch")
    require(index.get("index_format") == build.get("index_format"), "binary_invalid", "index index_format differs from binary build-info")

    tasks = require_list(report.get("tasks"), "schema_error", "report.tasks")
    report_ids = [t.get("id") if isinstance(t, dict) else None for t in tasks]
    if len(report_ids) != len(set(report_ids)):
        raise VerifyError("task_set_mismatch", "duplicate task ids in report", report_ids)
    missing = [tid for tid in EXPECTED_TASK_IDS if tid not in report_ids]
    extra = [tid for tid in report_ids if tid not in EXPECTED_TASK_IDS]
    if missing or extra or len(report_ids) != len(EXPECTED_TASK_IDS):
        raise VerifyError("task_set_mismatch", "report task set differs from frozen task manifest", {"missing": missing, "extra": extra})
    require(report_ids == EXPECTED_TASK_IDS, "task_set_mismatch", "report tasks are missing/reordered/extra", {"expected": EXPECTED_TASK_IDS, "actual": report_ids})

    manifest_by_id = {t["id"]: t for t in tasks_doc["tasks"]}
    repeat_total_task: list[float] = [0.0 for _ in range(repeats)]
    repeat_total_with_initial: list[float] = [0.0 for _ in range(repeats)]
    checked_repeats = 0
    for task in tasks:
        task = require_dict(task, "schema_error", "task entry")
        task_id = task["id"]
        expected_task = manifest_by_id[task_id]
        for key in ("title", "expected_status", "expected_classification", "evidence_class", "truth"):
            require(task.get(key) == expected_task.get(key), "task_truth_mismatch", f"{task_id}: {key} differs from frozen task manifest", {"key": key})
        require(task.get("status") == expected_task["expected_status"], "task_status_mismatch", f"{task_id}: task status != expected_status", {"expected": expected_task["expected_status"], "actual": task.get("status")})
        require(task.get("classification") == expected_task["expected_classification"], "task_status_mismatch", f"{task_id}: classification != expected_classification", {"expected": expected_task["expected_classification"], "actual": task.get("classification")})
        require(task.get("ok") is True, "forged_success", f"{task_id}: task ok is not true")
        task_repeats = require_list(task.get("repeats"), "task_set_mismatch", f"{task_id}.repeats")
        require(len(task_repeats) == repeats, "task_set_mismatch", f"{task_id}: repeats count mismatch", {"expected": repeats, "actual": len(task_repeats)})
        task_ms_samples: list[float] = []
        initial_ms_samples: list[float] = []
        aggregate_http = {
            "initial_load": {"requests": 0, "total_response_bytes": 0, "api_requests": 0, "api_response_bytes": 0},
            "task_operations": {"requests": 0, "total_response_bytes": 0, "api_requests": 0, "api_response_bytes": 0},
        }
        for repeat_index, repeat in enumerate(task_repeats):
            repeat = require_dict(repeat, "schema_error", f"{task_id}.repeats[{repeat_index}]")
            label = f"{task_id}[{repeat_index}]"
            require(repeat.get("repeat") == repeat_index, "schema_error", f"{label}: repeat index mismatch")
            require("error" not in repeat, "task_status_mismatch", f"{label}: repeat contains an error", repeat.get("error"))
            require(repeat.get("status") == expected_task["expected_status"], "task_status_mismatch", f"{label}: repeat status mismatch", {"expected": expected_task["expected_status"], "actual": repeat.get("status")})
            require(repeat.get("classification") == expected_task["expected_classification"], "task_status_mismatch", f"{label}: repeat classification mismatch")
            require(repeat.get("expected_status_ok") is True and repeat.get("expected_classification_ok") is True, "forged_success", f"{label}: expected status/classification flags must be true")
            observed = require_dict(repeat.get("observed"), "schema_error", f"{label}.observed")
            TASK_VALIDATORS[task_id](observed, expected_task["truth"], pin)
            metrics = validate_actions_and_metrics(repeat, label)
            task_ms_samples.append(metrics["task_ms"])
            initial_ms_samples.append(metrics["initial_load_ms"])
            repeat_total_task[repeat_index] += metrics["task_ms"]
            repeat_total_with_initial[repeat_index] += metrics["task_ms"] + metrics["initial_load_ms"]
            for phase in ("initial_load", "task_operations"):
                for key in aggregate_http[phase]:
                    aggregate_http[phase][key] += metrics["http"][phase][key]
            checked_repeats += 1
        aggregate = require_dict(task.get("aggregate"), "aggregate_mismatch", f"{task_id}.aggregate")
        wall = require_dict(aggregate.get("wall_ms"), "aggregate_mismatch", f"{task_id}.aggregate.wall_ms")
        require(wall.get("samples") == task_ms_samples, "aggregate_mismatch", f"{task_id}: wall_ms.samples do not match repeat timings", {"expected": task_ms_samples, "actual": wall.get("samples")})
        require(approx(wall.get("min_ms"), min(task_ms_samples)), "aggregate_mismatch", f"{task_id}: wall min mismatch")
        require(approx(wall.get("median_ms"), median_value(task_ms_samples)), "aggregate_mismatch", f"{task_id}: wall median mismatch")
        require(approx(wall.get("max_ms"), max(task_ms_samples)), "aggregate_mismatch", f"{task_id}: wall max mismatch")
        init_agg = require_dict(aggregate.get("initial_load_ms"), "aggregate_mismatch", f"{task_id}.aggregate.initial_load_ms")
        require(init_agg.get("samples") == initial_ms_samples, "aggregate_mismatch", f"{task_id}: initial_load_ms.samples mismatch")
        require(approx(init_agg.get("min_ms"), min(initial_ms_samples)) and approx(init_agg.get("median_ms"), median_value(initial_ms_samples)) and approx(init_agg.get("max_ms"), max(initial_ms_samples)), "aggregate_mismatch", f"{task_id}: initial_load_ms min/median/max mismatch")
        require(aggregate.get("http_totals_over_repeats") == aggregate_http, "http_count_mismatch", f"{task_id}: aggregate HTTP totals mismatch", {"declared": aggregate.get("http_totals_over_repeats"), "computed": aggregate_http})
        require(isinstance(aggregate.get("note"), str) and "not a production SLO" in aggregate["note"], "aggregate_mismatch", f"{task_id}: timing note missing diagnostic disclaimer")

    warm = require_dict(report.get("warm_repeats"), "aggregate_mismatch", "report.warm_repeats")
    require(warm.get("repeats") == repeats and warm.get("warmup_passes") == warmup, "aggregate_mismatch", "warm_repeats repeats/warmup mismatch")
    per_task = require_dict(warm.get("per_task_wall_ms"), "aggregate_mismatch", "warm_repeats.per_task_wall_ms")
    require(list(per_task.keys()) == EXPECTED_TASK_IDS, "task_set_mismatch", "warm_repeats per-task keys mismatch")
    for task in tasks:
        require(per_task[task["id"]] == task["aggregate"]["wall_ms"], "aggregate_mismatch", f"warm_repeats per_task_wall_ms mismatch for {task['id']}")
    repeat_agg = require_dict(warm.get("repeat_total_task_ms"), "aggregate_mismatch", "warm_repeats.repeat_total_task_ms")
    require(len(repeat_agg.get("samples", [])) == repeats, "aggregate_mismatch", "repeat_total_task_ms samples count mismatch")
    for declared, computed in zip(repeat_agg["samples"], repeat_total_task):
        require(approx(declared, computed, tol=0.01), "aggregate_mismatch", "repeat_total_task_ms sample mismatch", {"declared": declared, "computed": computed})
    require(approx(repeat_agg.get("min_ms"), min(repeat_agg["samples"]), tol=0.01) and approx(repeat_agg.get("median_ms"), median_value(repeat_agg["samples"]), tol=0.01) and approx(repeat_agg.get("max_ms"), max(repeat_agg["samples"]), tol=0.01), "aggregate_mismatch", "repeat_total_task_ms min/median/max mismatch")
    repeat_initial_agg = require_dict(warm.get("repeat_total_with_initial_load_ms"), "aggregate_mismatch", "warm_repeats.repeat_total_with_initial_load_ms")
    require(len(repeat_initial_agg.get("samples", [])) == repeats, "aggregate_mismatch", "repeat_total_with_initial_load_ms samples count mismatch")
    for declared, computed in zip(repeat_initial_agg["samples"], repeat_total_with_initial):
        require(approx(declared, computed, tol=0.01), "aggregate_mismatch", "repeat_total_with_initial_load_ms sample mismatch")
    require(isinstance(warm.get("timing_definition"), str) and "diagnostic" in warm["timing_definition"] and "not a production SLO" in warm["timing_definition"], "aggregate_mismatch", "timing definition disclaimer missing")

    summary = require_dict(report.get("summary"), "aggregate_mismatch", "report.summary")
    expected_summary = {
        "task_count": 6,
        "success_tasks": sum(1 for t in tasks_doc["tasks"] if t["expected_status"] == "success"),
        "partial_tasks": sum(1 for t in tasks_doc["tasks"] if t["expected_status"] == "partial"),
        "failed_tasks": 0,
        "expected_partial_tasks": [t["id"] for t in tasks_doc["tasks"] if t["expected_status"] == "partial"],
    }
    require(summary == expected_summary, "aggregate_mismatch", "report summary counts mismatch", {"expected": expected_summary, "actual": summary})
    limitations = require_list(report.get("limitations"), "schema_error", "report.limitations")
    require(len(limitations) >= 4 and all(isinstance(x, str) and x for x in limitations), "schema_error", "limitations must be a non-empty list")
    joined_limits = " ".join(limitations).lower()
    require("l1" in joined_limits and "scip" in joined_limits, "schema_error", "limitations must distinguish L1 heuristic vs SCIP/L2 evidence")
    require("not" in joined_limits and "slo" in joined_limits, "schema_error", "limitations must disclaim production SLO")
    return {
        "schema": VERIFY_SCHEMA,
        "ok": True,
        "status": "success",
        "task_count": len(tasks),
        "success_tasks": expected_summary["success_tasks"],
        "partial_tasks": expected_summary["partial_tasks"],
        "checked_repeats": checked_repeats,
        "pin": pin,
        "binary_commit": commit,
        "binary_dirty": False,
        "corpus_commit": corpus["commit"],
        "tasks": [
            {
                "id": t["id"],
                "status": t["status"],
                "classification": t["classification"],
                "wall_ms": t["aggregate"]["wall_ms"],
            }
            for t in tasks
        ],
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", required=True, help="benchmark report JSON to verify")
    parser.add_argument("--tasks", default=str(DEFAULT_TASKS), help="frozen task truth manifest")
    parser.add_argument("--corpus-manifest", default=str(ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"), help="pinned public corpus manifest")
    args = parser.parse_args(argv)
    try:
        tasks_doc = json.loads(Path(args.tasks).read_text(encoding="utf-8"))
        corpus_manifest = json.loads(Path(args.corpus_manifest).read_text(encoding="utf-8"))
        report = json.loads(Path(args.report).read_text(encoding="utf-8"))
        result = verify_report(report, tasks_doc, corpus_manifest)
    except (OSError, json.JSONDecodeError) as exc:
        payload = {
            "schema": VERIFY_SCHEMA,
            "ok": False,
            "status": "failed",
            "error": {"code": "input_error", "message": str(exc)},
        }
        print(json.dumps(payload, ensure_ascii=False, indent=2))
        return 1
    except VerifyError as exc:
        payload = {
            "schema": VERIFY_SCHEMA,
            "ok": False,
            "status": "failed",
            "error": {"code": exc.code, "message": exc.message, "details": exc.details},
        }
        print(json.dumps(payload, ensure_ascii=False, indent=2))
        return 1
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
