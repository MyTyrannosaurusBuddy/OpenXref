#!/usr/bin/env python3
"""Offline feasibility study for explicit opt-in Agent context field projection (#277).

Reads the frozen #276 v2 workflow report (raw real public Linux corpus response
bodies), proves context item.data / GET body equivalence, decomposes batch
overhead and work-removal savings, and derives two explicit opt-in offline
projection representations (fields_v1, compact_evidence_v1) while preserving
required evidence, provenance, confidence, completeness, typed errors, refs
continuation cursors and budget/work summaries.  This is measurement/design
only: it does not change production APIs/schemas or rewrite the #276 report,
and byte counts are canonical UTF-8 JSON body proxies, not tokens or latency.
"""

from __future__ import annotations

import argparse
import copy
import errno
import hashlib
import json
import math
import os
import re
import sys
from pathlib import Path
from typing import Any

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
DEFAULT_SOURCE_REPORT = ROOT / "docs" / "data" / "agent-workflow-ab-linux-v6.12-06ac8ac.results.json"
DEFAULT_TASKS = TOOLS / "agent-workflow-ab.tasks.json"
DEFAULT_CORPUS_MANIFEST = ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"
REPORT_SCHEMA = "openxref-agent-context-projection-feasibility-v1"
PROJECTION_MODE_COUNT = 2
MODES = ["fields_v1", "compact_evidence_v1"]
OPT_IN_FIELD = "projection"
SUPPORTED_ITEM_KINDS = ("file", "xref", "refs", "symbol_location")
REFS_SUMMARY_KEYS = ("status", "relation", "confidence", "confidence_scope", "target_rank", "target_symbol_id")
REFS_SUMMARY_MAP = {
    "status": "status", "relation": "relation", "confidence": "confidence",
    "confidence_scope": "confidence_scope", "target_rank": "rank",
    "target_symbol_id": "target_symbol_id",
}
REQUIRED_ITEM_FIELDS = {
    "file": ("path", "start_line", "end_line", "total_lines", "lines", "lang", "encoding"),
    "xref": ("status", "via_reference", "candidates_truncated", "candidate_count", "primary_symbol_id", "targets"),
    "refs": ("complete", "terminal", "evidence_complete", "evidence_budget_reached", "partial_reason",
             "exact_path", "limit", "origin", "next_cursor", "references", "requested_symbol_id",
             "response_bytes", "work"),
    "symbol_location": ("status", "symbol_id", "name", "scheme", "kind", "lang", "container"),
}
REQUIRED_TARGET_FIELDS = ("symbol_id", "name", "kind", "scheme", "role", "origins", "confidence",
                          "confidence_scope", "definition")
REQUIRED_DEFINITION_FIELDS = ("path", "start_line", "end_line", "start_character", "end_character",
                              "start_byte", "end_byte", "role", "origins", "confidence", "confidence_scope")
REQUIRED_REF_FIELDS = ("path", "start_line", "end_line", "start_character", "end_character", "start_byte",
                       "end_byte", "kind", "origins", "untargeted_origins", "evidence", "evidence_partial",
                       "partial_reason", "primary_conflict", "primary_is_final", "candidates_truncated")
REQUIRED_EVIDENCE_FIELDS = ("origin", "rank", "confidence", "confidence_scope", "status", "relation",
                             "raw_target_symbol_id", "target_symbol_id", "via_alias")
REQUIRED_LOCATION_FIELDS = ("path", "line", "col", "end_line", "end_col", "start_byte", "end_byte", "role")
IDENTITY_VALIDATION_TEXT = (
    "supported success item kinds are file/xref/refs/symbol_location; every success item.data must contain "
    "a non-empty string snapshot_id equal to the validated envelope/expected pin; missing/null/wrong-type/mismatch, "
    "unsupported item kinds and missing required provenance fail closed typed in project and reconstruct; "
    "reconstruction never masks missing or mismatched source identity"
)
SOURCE_PATHS = {
    "workflow_report": "docs/data/agent-workflow-ab-linux-v6.12-06ac8ac.results.json",
    "tasks_manifest": "tools/agent-workflow-ab.tasks.json",
    "corpus_manifest": "docs/data/linux-v6.12-sched.manifest.json",
}
REQUIRED_LIMITATION_PHRASES = [
    "not a token count", "proxy", "no tokenizer", "no llm", "exact",
    "cursor", "provenance", "work", "latency",
]
# Contract data is explicit and fixed; verifier checks equality to this contract.
CONTRACTS: dict[str, Any] = {
    "fields_v1": {
        "mode": "fields_v1",
        "default_off": True,
        "supported_item_kinds": ["file", "xref", "refs", "symbol_location"],
        "identity_validation": IDENTITY_VALIDATION_TEXT,
        "opt_in_request": {
            "target": "POST /api/v1/context",
            "field": "projection",
            "value": "fields_v1",
            "encoding": "canonical compact JSON POST body; existing snapshot_id/items unchanged; projection member added",
            "counting": "request body bytes include the added projection request parameter; response bytes include projected response encoding and recomputed response_bytes",
        },
        "safe_dedup": [
            {
                "id": "item_data_snapshot_id",
                "target": "context item success data",
                "condition": "data.snapshot_id == envelope.snapshot_id",
                "remove": ["snapshot_id"],
                "reconstruct": "restore snapshot_id from envelope snapshot_id",
            },
            {
                "id": "xref_definitions_array",
                "target": "kind=xref target",
                "condition": "definitions is a singleton array exactly equal to definition",
                "remove": ["definitions"],
                "reconstruct": "definitions=[definition]",
            },
            {
                "id": "xref_locations_array",
                "target": "kind=xref target",
                "condition": "locations is a singleton array exactly equal to definition",
                "remove": ["locations"],
                "reconstruct": "locations=[definition]",
            },
        ],
        "explicit_omissions": [
            {
                "path": "xref.refs_endpoint",
                "reason": "caller explicitly opts into omitting the refs routing convenience pointer; not required evidence or provenance",
            },
            {
                "path": "xref.refs_for",
                "reason": "caller explicitly opts into omitting the duplicate refs convenience pointer; primary_symbol_id and target symbol_id remain",
            },
        ],
        "preserved": [
            "context envelope schema_version/snapshot_id/complete/partial_reason/limit_status/work/budget; response_bytes is recomputed to the projected actual byte length",
            "item wrapper index/kind/ok and typed error object; errors are never converted to success or projected",
            "all source evidence lines, path, 0-based UTF-16/byte coordinates, lang/encoding",
            "symbol identity name/kind/scheme/symbol_id/role, origins, confidence/confidence_scope, raw_symbol, rank, via, definition",
            "refs exact_path/limit/origin/complete/terminal/evidence_complete/evidence_budget_reached/partial_reason/requested_symbol_id, references/evidence/origins/untargeted_origins and the exact real next_cursor continuation",
            "symbol_location container/kind/lang/location/symbol_id/name/scheme/status",
            "budget/work partition counts, file_bytes_read, per-item work and limit_status",
        ],
        "reconstruction_contract": "safe dedup fields are deterministically reconstructed from retained fields; explicit omissions are declared and verified as non-required convenience fields; no custom compression or alternate wire encoding is used.",
        "backward_compatibility": "default responses unchanged; opt-in mode only; not implemented in production by this study",
    },
    "compact_evidence_v1": {
        "mode": "compact_evidence_v1",
        "default_off": True,
        "supported_item_kinds": ["file", "xref", "refs", "symbol_location"],
        "identity_validation": IDENTITY_VALIDATION_TEXT,
        "opt_in_request": {
            "target": "POST /api/v1/context",
            "field": "projection",
            "value": "compact_evidence_v1",
            "encoding": "canonical compact JSON POST body; existing snapshot_id/items unchanged; projection member added",
            "counting": "request body bytes include the added projection request parameter; response bytes include projected response encoding and recomputed response_bytes",
        },
        "safe_dedup": [
            {
                "id": "item_data_snapshot_id",
                "target": "context item success data",
                "condition": "data.snapshot_id == envelope.snapshot_id",
                "remove": ["snapshot_id"],
                "reconstruct": "restore snapshot_id from envelope snapshot_id",
            },
            {
                "id": "xref_definitions_array",
                "target": "kind=xref target",
                "condition": "definitions is a singleton array exactly equal to definition",
                "remove": ["definitions"],
                "reconstruct": "definitions=[definition]",
            },
            {
                "id": "xref_locations_array",
                "target": "kind=xref target",
                "condition": "locations is a singleton array exactly equal to definition",
                "remove": ["locations"],
                "reconstruct": "locations=[definition]",
            },
            {
                "id": "refs_duplicate_summary_scalars",
                "target": "kind=refs references[]",
                "condition": (
                    "refs item has evidence_complete=true, evidence_budget_reached=false, partial_reason=null, "
                    "and is either complete=true or a real non-terminal continuation with preserved string next_cursor; "
                    "each reference has exactly one resolved primary tuple; via_alias=false; "
                    "origins == [evidence.origin] single origin; untargeted_origins=[]; "
                    "primary_conflict=false; primary_is_final=true; evidence_partial=false; "
                    "partial_reason=null; candidates_truncated=false; status=resolved; relation=primary; "
                    "and each listed scalar equals the corresponding tuple field"
                ),
                "remove": ["status", "relation", "confidence", "confidence_scope", "target_rank", "target_symbol_id"],
                "reconstruct": "copy omitted summary scalars from the single resolved primary evidence tuple (rank->target_rank); any alias/multi-origin/untargeted/conflict/partial/mixed reference keeps all summary scalars and full evidence untouched",
            },
        ],
        "explicit_omissions": [
            {
                "path": "xref.refs_endpoint",
                "reason": "caller explicitly opts into omitting the refs routing convenience pointer; not required evidence or provenance",
            },
            {
                "path": "xref.refs_for",
                "reason": "caller explicitly opts into omitting the duplicate refs convenience pointer; primary_symbol_id and target symbol_id remain",
            },
        ],
        "preserved": [
            "context envelope schema_version/snapshot_id/complete/partial_reason/limit_status/work/budget; response_bytes recomputed to projected bytes",
            "item wrapper index/kind/ok and typed error object",
            "file lines/path/coords/lang/encoding and symbol_location full identity/coords",
            "xref target identity, origins, confidence/confidence_scope, definition, raw_symbol, rank, via and full evidence",
            "refs full evidence array (all origins/ranks/confidences/target ids), origins/untargeted_origins/primary_conflict/primary_is_final/partial flags, multi-origin scalars, exact next_cursor and continuation fields",
            "budget/work partition counts, file_bytes_read, per-item work and limit_status",
        ],
        "reconstruction_contract": "single resolved-primary non-alias single-origin non-conflict non-partial evidence tuple redundant refs summary scalars are deterministically reconstructed from the retained full evidence tuple only when the refs item is evidence-complete, not budget-reached/partial, and either complete or a real non-terminal continuation with next_cursor; alias/untargeted/multi-origin/multi-tuple/conflicting/partial references are never trimmed; xref/file snapshot_id and duplicate xref arrays reconstruct exactly; no custom compression or dictionary encoding.",
        "backward_compatibility": "default responses unchanged; opt-in mode only; not implemented in production by this study",
    },
}


class ProjectionError(Exception):
    def __init__(self, code: str, message: str, details: Any = None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.details = details


def fail(code: str, message: str, details: Any = None) -> None:
    raise ProjectionError(code, message, details)


def contracts() -> dict[str, Any]:
    return copy.deepcopy(CONTRACTS)


def canonical_json_text(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False)


def canonical_json_bytes(value: Any) -> bytes:
    return canonical_json_text(value).encode("utf-8")


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_json(value: Any) -> str:
    return hashlib.sha256(
        json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False).encode("utf-8")
    ).hexdigest()


def _require_context_shape(body: Any, expected_pin: str) -> None:
    if not isinstance(body, dict):
        fail("invalid_context_body", "context body must be a JSON object")
    required = {"schema_version", "snapshot_id", "items", "complete", "partial_reason", "limit_status", "work"}
    if not required <= set(body):
        fail("invalid_context_body", "context body missing required envelope fields", sorted(required - set(body)))
    if body.get("snapshot_id") != expected_pin:
        fail("pin_mismatch", "context snapshot_id does not match confirmed pin",
             {"expected": expected_pin, "actual": body.get("snapshot_id")})
    if body.get("schema_version") != 1 or isinstance(body.get("schema_version"), bool):
        fail("invalid_context_body", "context schema_version must be 1", body.get("schema_version"))
    if not isinstance(body.get("items"), list):
        fail("invalid_context_body", "context items must be a list")
    if not isinstance(body.get("work"), dict):
        fail("invalid_context_body", "context work must be an object")


def _refs_item_compact_eligible_non_summary(data: dict[str, Any]) -> bool:
    if data.get("evidence_complete") is not True:
        return False
    if data.get("evidence_budget_reached") is not False:
        return False
    if data.get("partial_reason") is not None:
        return False
    complete = data.get("complete")
    if complete is True:
        return True
    if complete is False:
        # A real non-terminal continuation page with a preserved next_cursor is pagination,
        # not an incomplete-evidence/partial result; only that case remains eligible.
        return (data.get("terminal") is False and isinstance(data.get("next_cursor"), str)
                and bool(data.get("next_cursor")))
    return False


def _compact_refs_eligible_non_summary(data: dict[str, Any], ref: Any) -> bool:
    if not _refs_item_compact_eligible_non_summary(data):
        return False
    if not isinstance(ref, dict):
        return False
    evidence = ref.get("evidence")
    if not (isinstance(evidence, list) and len(evidence) == 1 and isinstance(evidence[0], dict)):
        return False
    ev = evidence[0]
    if ev.get("via_alias") is not False:
        return False
    if not isinstance(ev.get("origin"), str) or not ev.get("origin"):
        return False
    if ref.get("origins") != [ev.get("origin")]:
        return False
    if ref.get("untargeted_origins") != []:
        return False
    if ref.get("primary_conflict") is not False:
        return False
    if ref.get("primary_is_final") is not True:
        return False
    if ref.get("evidence_partial") is not False:
        return False
    if ref.get("partial_reason") is not None:
        return False
    if ref.get("candidates_truncated") is not False:
        return False
    if ev.get("status") != "resolved" or ev.get("relation") != "primary":
        return False
    if "status" in ref and ref.get("status") != "resolved":
        return False
    if "relation" in ref and ref.get("relation") != "primary":
        return False
    return True


def _validate_context_items(body: dict[str, Any], expected_pin: str, *, projected: bool,
                            mode: str | None = None) -> None:
    items = body.get("items")
    if not isinstance(items, list):
        fail("invalid_context_body", "context items must be a list")
    for index, item in enumerate(items):
        if not isinstance(item, dict):
            fail("invalid_context_body", f"context items[{index}] must be an object")
        kind = item.get("kind")
        if kind not in SUPPORTED_ITEM_KINDS:
            fail("unsupported_item_kind", f"unsupported context item kind at items[{index}]",
                 {"kind": kind, "supported": list(SUPPORTED_ITEM_KINDS)})
        ok = item.get("ok")
        if ok is False:
            if not isinstance(item.get("error"), dict):
                fail("invalid_context_body", f"context items[{index}] error wrapper missing error object")
            continue
        if ok is not True:
            fail("invalid_context_body", f"context items[{index}] ok must be boolean")
        data = item.get("data")
        if not isinstance(data, dict):
            fail("invalid_context_body", f"context items[{index}] success data must be an object")
        # Every success item must have a valid snapshot identity equal to the validated envelope pin.
        if "snapshot_id" not in data:
            if not projected:
                fail("missing_item_snapshot_identity", f"context items[{index}].data.snapshot_id is required",
                     {"kind": kind})
        else:
            nested_pin = data.get("snapshot_id")
            if not isinstance(nested_pin, str) or not nested_pin:
                fail("invalid_item_snapshot_identity", f"context items[{index}].data.snapshot_id must be a non-empty string",
                     {"kind": kind, "value": nested_pin})
            if nested_pin != expected_pin:
                fail("pin_mismatch", f"context items[{index}].data.snapshot_id does not match envelope/expected pin",
                     {"expected": expected_pin, "actual": nested_pin, "kind": kind})
        required = REQUIRED_ITEM_FIELDS[kind]
        missing = [k for k in required if k not in data]
        if missing:
            fail("missing_item_provenance", f"context items[{index}] kind={kind} missing required provenance fields",
                 {"missing": missing})
        if kind == "xref":
            targets = data.get("targets")
            if not isinstance(targets, list):
                fail("missing_item_provenance", f"context items[{index}] xref targets must be a list")
            for ti, target in enumerate(targets):
                if not isinstance(target, dict):
                    fail("missing_item_provenance", f"context items[{index}].targets[{ti}] must be an object")
                tmiss = [k for k in REQUIRED_TARGET_FIELDS if k not in target]
                if tmiss:
                    fail("missing_item_provenance", f"context items[{index}].targets[{ti}] missing target provenance",
                         {"missing": tmiss})
                definition = target.get("definition")
                if not isinstance(definition, dict):
                    fail("missing_item_provenance", f"context items[{index}].targets[{ti}].definition must be an object")
                dmiss = [k for k in REQUIRED_DEFINITION_FIELDS if k not in definition]
                if dmiss:
                    fail("missing_item_provenance", f"context items[{index}].targets[{ti}].definition missing provenance",
                         {"missing": dmiss})
        elif kind == "refs":
            refs = data.get("references")
            if not isinstance(refs, list):
                fail("missing_item_provenance", f"context items[{index}] refs references must be a list")
            for ri, ref in enumerate(refs):
                if not isinstance(ref, dict):
                    fail("missing_item_provenance", f"context items[{index}].references[{ri}] must be an object")
                rmiss = [k for k in REQUIRED_REF_FIELDS if k not in ref]
                if rmiss:
                    fail("missing_item_provenance", f"context items[{index}].references[{ri}] missing reference provenance",
                         {"missing": rmiss})
                evidence = ref.get("evidence")
                if not isinstance(evidence, list):
                    fail("missing_item_provenance", f"context items[{index}].references[{ri}].evidence must be a list")
                for ei, ev in enumerate(evidence):
                    if not isinstance(ev, dict):
                        fail("missing_item_provenance", f"context items[{index}].references[{ri}].evidence[{ei}] must be an object")
                    em = [k for k in REQUIRED_EVIDENCE_FIELDS if k not in ev]
                    if em:
                        fail("missing_item_provenance",
                             f"context items[{index}].references[{ri}].evidence[{ei}] missing tuple provenance",
                             {"missing": em})
                missing_summary = [k for k in REFS_SUMMARY_KEYS if k not in ref]
                if not projected:
                    if missing_summary:
                        fail("missing_item_provenance",
                             f"context items[{index}].references[{ri}] missing summary provenance",
                             {"missing": missing_summary})
                elif missing_summary:
                    if (mode != "compact_evidence_v1" or len(missing_summary) != len(REFS_SUMMARY_KEYS)
                            or not _compact_refs_eligible_non_summary(data, ref)):
                        fail("missing_item_provenance",
                             f"context items[{index}].references[{ri}] compact projection omitted summary scalars without conservative eligibility",
                             {"missing": missing_summary})
        elif kind == "symbol_location":
            status = data.get("status")
            if status == "located":
                location = data.get("location")
                if not isinstance(location, dict):
                    fail("missing_item_provenance", f"context items[{index}] located symbol_location missing location")
                lmiss = [k for k in REQUIRED_LOCATION_FIELDS if k not in location]
                if lmiss:
                    fail("missing_item_provenance", f"context items[{index}].location missing provenance",
                         {"missing": lmiss})
            elif status == "no_readable_location":
                if "location" in data:
                    fail("missing_item_provenance", f"context items[{index}] no_readable_location must not carry location")


def project_context_body(mode: str, original: dict[str, Any], expected_pin: str) -> dict[str, Any]:
    if mode not in MODES:
        fail("invalid_mode", f"unknown projection mode: {mode}")
    _require_context_shape(original, expected_pin)
    _validate_context_items(original, expected_pin, projected=False)
    projected = copy.deepcopy(original)
    for item in projected["items"]:
        if not isinstance(item, dict) or item.get("ok") is not True:
            continue
        data = item.get("data")
        if not isinstance(data, dict):
            continue
        if data.get("snapshot_id") == expected_pin:
            data.pop("snapshot_id", None)
        kind = item.get("kind")
        if kind == "xref":
            data.pop("refs_endpoint", None)
            data.pop("refs_for", None)
            targets = data.get("targets")
            if isinstance(targets, list):
                for target in targets:
                    if not isinstance(target, dict):
                        continue
                    definition = target.get("definition")
                    if definition is not None:
                        defs = target.get("definitions")
                        if isinstance(defs, list) and len(defs) == 1 and defs[0] == definition:
                            target.pop("definitions", None)
                        locs = target.get("locations")
                        if isinstance(locs, list) and len(locs) == 1 and locs[0] == definition:
                            target.pop("locations", None)
        elif kind == "refs" and mode == "compact_evidence_v1" and _refs_item_compact_eligible_non_summary(data):
            refs = data.get("references")
            if isinstance(refs, list):
                for ref in refs:
                    if not isinstance(ref, dict) or not _compact_refs_eligible_non_summary(data, ref):
                        continue
                    ev = ref["evidence"][0]
                    if all(k in ref for k in REFS_SUMMARY_KEYS) and all(
                            ref.get(k) == ev.get(ev_key) for k, ev_key in REFS_SUMMARY_MAP.items()):
                        for key in REFS_SUMMARY_KEYS:
                            ref.pop(key, None)
    projected["response_bytes"] = 0
    for _ in range(12):
        raw = canonical_json_bytes(projected)
        if projected.get("response_bytes") == len(raw):
            break
        projected["response_bytes"] = len(raw)
    return projected


def project_request_body(mode: str, original_request: dict[str, Any], expected_pin: str) -> dict[str, Any]:
    if mode not in MODES:
        fail("invalid_mode", f"unknown projection mode: {mode}")
    if not isinstance(original_request, dict):
        fail("invalid_request_body", "context request body must be an object")
    if original_request.get("snapshot_id") != expected_pin:
        fail("pin_mismatch", "context request snapshot_id does not match confirmed pin",
             {"expected": expected_pin, "actual": original_request.get("snapshot_id")})
    if not isinstance(original_request.get("items"), list):
        fail("invalid_request_body", "context request items must be a list")
    projected = copy.deepcopy(original_request)
    projected[OPT_IN_FIELD] = mode
    return projected


def reconstruct_context_body(mode: str, projected: dict[str, Any], expected_pin: str) -> dict[str, Any]:
    if mode not in MODES:
        fail("invalid_mode", f"unknown projection mode: {mode}")
    _require_context_shape(projected, expected_pin)
    _validate_context_items(projected, expected_pin, projected=True, mode=mode)
    reconstructed = copy.deepcopy(projected)
    for item in reconstructed["items"]:
        if not isinstance(item, dict) or item.get("ok") is not True:
            continue
        data = item.get("data")
        if not isinstance(data, dict):
            continue
        if "snapshot_id" not in data:
            data["snapshot_id"] = reconstructed["snapshot_id"]
        kind = item.get("kind")
        if kind == "xref":
            targets = data.get("targets")
            if isinstance(targets, list):
                for target in targets:
                    if not isinstance(target, dict):
                        continue
                    definition = target.get("definition")
                    if definition is not None:
                        if "definitions" not in target:
                            target["definitions"] = [copy.deepcopy(definition)]
                        if "locations" not in target:
                            target["locations"] = [copy.deepcopy(definition)]
        elif kind == "refs" and mode == "compact_evidence_v1":
            refs = data.get("references")
            if isinstance(refs, list):
                for ref in refs:
                    if not isinstance(ref, dict):
                        continue
                    missing_summary = [k for k in REFS_SUMMARY_KEYS if k not in ref]
                    if not missing_summary:
                        continue
                    if len(missing_summary) != len(REFS_SUMMARY_KEYS) or not _compact_refs_eligible_non_summary(data, ref):
                        fail("missing_item_provenance", "projected refs summary scalars omitted without conservative eligibility")
                    ev = ref["evidence"][0]
                    for key, ev_key in REFS_SUMMARY_MAP.items():
                        ref[key] = ev.get(ev_key)
    return reconstructed


def comparable_without_declared_changes(mode: str, body: dict[str, Any]) -> dict[str, Any]:
    comparable = copy.deepcopy(body)
    comparable.pop("response_bytes", None)
    for item in comparable.get("items", []):
        if isinstance(item, dict) and item.get("ok") is True and item.get("kind") == "xref":
            data = item.get("data")
            if isinstance(data, dict):
                data.pop("refs_endpoint", None)
                data.pop("refs_for", None)
    return comparable


def safe_reconstruction_equal(mode: str, original: dict[str, Any], projected: dict[str, Any], expected_pin: str) -> bool:
    if mode not in MODES:
        return False
    try:
        _require_context_shape(original, expected_pin)
        _validate_context_items(original, expected_pin, projected=False, mode=mode)
        reconstructed = reconstruct_context_body(mode, projected, expected_pin)
    except ProjectionError:
        return False
    return comparable_without_declared_changes(mode, reconstructed) == comparable_without_declared_changes(mode, original)


def decompose_context_response(body: dict[str, Any]) -> dict[str, Any]:
    if not isinstance(body, dict) or not isinstance(body.get("items"), list) or not isinstance(body.get("work"), dict):
        fail("invalid_context_body", "context decomposition requires items and work")
    raw = canonical_json_bytes(body)
    raw_len = len(raw)
    if body.get("response_bytes") != raw_len:
        fail("invalid_context_body", "context response_bytes does not equal canonical body length")
    items_ser = len(('"items":' + canonical_json_text(body["items"])).encode("utf-8"))
    work_ser = len(('"work":' + canonical_json_text(body["work"])).encode("utf-8"))
    data_bytes = 0
    for item in body["items"]:
        if isinstance(item, dict) and item.get("ok") is True and isinstance(item.get("data"), dict):
            data_bytes += len(canonical_json_bytes(item["data"]))
    wrapper = items_ser - data_bytes
    envelope_other = raw_len - items_ser - work_ser
    if wrapper < 0 or envelope_other < 0:
        fail("invalid_context_body", "context byte decomposition negative")
    without_work = {k: v for k, v in body.items() if k != "work"}
    without_work_raw = canonical_json_bytes(without_work)
    work_removal_delta = raw_len - len(without_work_raw)
    if data_bytes + wrapper + work_ser + envelope_other != raw_len:
        fail("invalid_context_body", "context byte decomposition does not sum to raw body bytes")
    return {
        "response_body_bytes": raw_len,
        "data_bytes": data_bytes,
        "item_wrapper_and_framing_bytes": wrapper,
        "work_serialized_bytes": work_ser,
        "envelope_other_bytes": envelope_other,
        "work_removal_delta_bytes": work_removal_delta,
        "hypothetical_without_work_response_bytes": len(without_work_raw),
    }


def _raw_body_map(source_report: dict[str, Any]) -> dict[str, str]:
    raw = source_report.get("raw_response_bodies")
    if not isinstance(raw, dict) or not raw:
        fail("raw_body_hash_mismatch", "source report raw_response_bodies missing")
    out = {}
    for sha, entry in raw.items():
        if not isinstance(entry, dict) or entry.get("encoding") != "utf-8" or not isinstance(entry.get("body"), str):
            fail("raw_body_hash_mismatch", f"raw body {sha} invalid encoding entry")
        data = entry["body"].encode("utf-8")
        if len(data) != entry.get("bytes") or sha256_bytes(data) != sha:
            fail("raw_body_hash_mismatch", f"raw body {sha} bytes/SHA-256 mismatch")
        try:
            parsed = json.loads(data.decode("utf-8"))
        except Exception as exc:
            fail("raw_body_hash_mismatch", f"raw body {sha} invalid JSON: {exc}")
        if not isinstance(parsed, dict) or canonical_json_bytes(parsed) != data:
            fail("raw_body_hash_mismatch", f"raw body {sha} not canonical JSON object")
        out[sha] = entry["body"]
    return out


def _projection_changes(mode: str, original: dict[str, Any], projected: dict[str, Any]) -> dict[str, list[str]]:
    safe = set()
    omitted = set()
    for before, after in zip(original.get("items", []), projected.get("items", [])):
        if not isinstance(before, dict) or before.get("ok") is not True:
            continue
        bd = before.get("data")
        ad = after.get("data")
        if not isinstance(bd, dict) or not isinstance(ad, dict):
            continue
        if "snapshot_id" in bd and "snapshot_id" not in ad:
            safe.add("item_data_snapshot_id")
        if before.get("kind") == "xref":
            if "refs_endpoint" in bd and "refs_endpoint" not in ad:
                omitted.add("xref.refs_endpoint")
            if "refs_for" in bd and "refs_for" not in ad:
                omitted.add("xref.refs_for")
            for bt, at in zip(bd.get("targets", []) if isinstance(bd.get("targets"), list) else [],
                              ad.get("targets", []) if isinstance(ad.get("targets"), list) else []):
                if isinstance(bt, dict) and isinstance(at, dict):
                    if "definitions" in bt and "definitions" not in at:
                        safe.add("xref_definitions_array")
                    if "locations" in bt and "locations" not in at:
                        safe.add("xref_locations_array")
        if before.get("kind") == "refs" and mode == "compact_evidence_v1":
            for br, ar in zip(bd.get("references", []) if isinstance(bd.get("references"), list) else [],
                              ad.get("references", []) if isinstance(ad.get("references"), list) else []):
                if isinstance(br, dict) and isinstance(ar, dict):
                    for key in ("status", "relation", "confidence", "confidence_scope", "target_rank", "target_symbol_id"):
                        if key in br and key not in ar:
                            safe.add("refs_duplicate_summary_scalars")
    return {
        "safe_dedup_detected": sorted(safe),
        "explicit_omissions_detected": sorted(omitted),
    }


def _select_from_phase1(task_id: str, phase1_body: dict[str, Any], workflow: dict[str, Any]) -> dict[str, Any]:
    params = workflow["params"]
    if task_id == "search_select_file_xref":
        rule = params["selection_rule"]
        pattern = re.compile(rule["text_regex"])
        matched = []
        for hit in phase1_body.get("hits", []):
            text = hit.get("text", "")
            sc, ec = hit.get("start_character"), hit.get("end_character")
            if hit.get("kind") == "match" and isinstance(text, str) and isinstance(sc, int) and isinstance(ec, int):
                if pattern.search(text) and text[sc:ec] == rule["symbol_slice"]:
                    matched.append(hit)
        if len(matched) != 1:
            fail("selection_failed", "phase1 search selection is not unique")
        hit = matched[0]
        line0 = hit["start_line"]
        wp = params["window_policy"]
        return {
            "selection": {"path": hit["path"], "line0": line0, "character": hit["highlight_start"]},
            "items": [
                {"kind": "file", "path": hit["path"],
                 "start_line": max(0, line0 + int(wp["start_offset"])),
                 "end_line": line0 + int(wp["end_offset"])},
                {"kind": "xref", "path": hit["path"], "line": line0, "character": hit["highlight_start"]},
            ],
        }
    exact = params["selection_rule"]["exact_fields"]
    matched = [e for e in phase1_body.get("entries", [])
               if isinstance(e, dict) and all(e.get(k) == v for k, v in exact.items())]
    if len(matched) != 1:
        fail("selection_failed", "phase1 prefix selection is not unique")
    return {"selection": {"symbol_id": matched[0]["symbol_id"]}}


def _check_workflow_evidence(source_task: dict[str, Any], source_report: dict[str, Any], tasks_doc: dict[str, Any],
                            mode: str, projected_by_step: dict[str, dict[str, Any]],
                            projected_requests: dict[str, dict[str, Any]]) -> dict[str, Any]:
    task_id = source_task["id"]
    manifest_task = next(t for t in tasks_doc["tasks"] if t["id"] == task_id)
    oracle = manifest_task["oracle"]
    workflow = manifest_task["workflow"]
    raw_map = _raw_body_map(source_report)
    ctx_arm = source_task["repeats"][0]["arms"]["context"]
    http_arm = source_task["repeats"][0]["arms"]["http"]
    checks: list[dict[str, Any]] = []

    def add(cid: str, cond: bool) -> None:
        checks.append({"id": cid, "matched": bool(cond)})

    # Phase 1 GET must be unchanged and must derive phase2 requests without oracle.
    phase1_ex = next(ex for ex in ctx_arm["exchanges"] if ex["method"] == "GET")
    phase1_body = json.loads(raw_map[phase1_ex["response_body_sha256"]])
    selected = _select_from_phase1(task_id, phase1_body, workflow)
    source_context_posts = [ex for ex in ctx_arm["exchanges"] if ex["method"] == "POST"]
    http_post_ex = http_arm["exchanges"]
    if task_id == "search_select_file_xref":
        expected_items = selected["items"]
        source_items_match = (len(source_context_posts) == 1 and
                              source_context_posts[0]["params"].get("items") == expected_items)
        candidate_items_match = True
        for step in projected_by_step:
            source_ex = next(ex for ex in source_context_posts if ex["step"] == step)
            cand_req = projected_requests.get(step) or {}
            candidate_items_match = (candidate_items_match and
                                     cand_req.get("items") == source_ex["params"].get("items") and
                                     cand_req.get("snapshot_id") == source_ex["params"].get("snapshot_id") and
                                     cand_req.get("projection") == mode)
        # candidate projected request objects are derived in build_report; verify source derivation independent of oracle
        derivation_ok = source_items_match and candidate_items_match
        # evidence checks against frozen oracle
        projected_file = projected_by_step["context_file_xref"]["items"][0]["data"]
        projected_xref = projected_by_step["context_file_xref"]["items"][1]["data"]
        add("phase1_unchanged_and_derived_without_oracle", derivation_ok)
        add("phase1_search_body_unchanged", phase1_ex["response_body_sha256"] ==
            next(ex for ex in http_arm["exchanges"] if ex["step"] == "search")["response_body_sha256"])
        add("search_hits_equal_oracle", phase1_body.get("hits") == oracle["search"]["hits"])
        add("file_evidence_equal_oracle",
            projected_file.get("path") == oracle["file_window"]["path"] and
            projected_file.get("start_line") == oracle["file_window"]["requested_start_line"] and
            projected_file.get("end_line") == oracle["file_window"]["requested_end_line"] and
            projected_file.get("total_lines") == oracle["file_window"]["total_lines"] and
            projected_file.get("lines") == oracle["file_window"]["lines"])
        expected = oracle["xref_point"]["expected_target"]
        targets = projected_xref.get("targets", [])
        target_ok = False
        if projected_xref.get("status") == "resolved" and projected_xref.get("via_reference") is False and \
                projected_xref.get("candidates_truncated") is False and projected_xref.get("candidate_count") == 1 and \
                isinstance(targets, list) and len(targets) == 1:
            t = targets[0]
            definition = t.get("definition") or {}
            target_ok = (t.get("name") == expected["name"] and t.get("kind") == expected["kind"] and
                         t.get("scheme") == expected["scheme"] and t.get("role") == expected["role"] and
                         t.get("origins") == expected["origins"] and t.get("confidence") == expected["confidence"] and
                         t.get("confidence_scope") == expected["confidence_scope"] and
                         definition.get("path") == expected["path"] and
                         definition.get("start_line") == expected["line0"] and definition.get("end_line") == expected["line0"] and
                         definition.get("start_character") == expected["start_character"] and
                         definition.get("end_character") == expected["end_character"] and
                         definition.get("start_byte") == expected["start_byte"] and definition.get("end_byte") == expected["end_byte"])
        add("xref_evidence_equal_oracle", target_ok)
    else:
        # Task 2: prefix -> location -> file + refs page1 -> explicit cursor page2; all derived from actual responses.
        loc_ex = next(ex for ex in source_context_posts if ex["step"] == "context_symbol_location")
        loc_data = json.loads(raw_map[loc_ex["response_body_sha256"]])["items"][0]["data"]
        path = loc_data["location"]["path"]
        line0 = loc_data["location"]["line"] - 1
        wp = workflow["params"]["window_policy"]
        file_item = {"kind": "file", "path": path,
                     "start_line": max(0, line0 + int(wp["start_offset"])),
                     "end_line": line0 + int(wp["end_offset"])}
        refs_spec = workflow["params"]["refs"]
        refs_item = {"kind": "refs", "symbol_id": selected["selection"]["symbol_id"],
                     "limit": refs_spec["limit"], "exact_path": path}
        file_refs_ex = next(ex for ex in source_context_posts if ex["step"] == "context_file_refs_page1")
        page1_data = json.loads(raw_map[file_refs_ex["response_body_sha256"]])["items"][1]["data"]
        cursor1 = page1_data.get("next_cursor")
        page2_ex = next(ex for ex in source_context_posts if ex["step"] == "context_refs_page2")
        derivation_ok = (
            loc_ex["params"].get("items") == [{"kind": "symbol_location", "symbol_id": selected["selection"]["symbol_id"]}]
            and file_refs_ex["params"].get("items") == [file_item, refs_item]
            and page2_ex["params"].get("items") == [{"kind": "refs", **refs_item, "cursor": cursor1}]
            and isinstance(cursor1, str) and cursor1.startswith("refs1:")
        )
        for step, projected in projected_by_step.items():
            source_ex = next(ex for ex in source_context_posts if ex["step"] == step)
            cand_req = projected_requests.get(step) or {}
            derivation_ok = (derivation_ok and cand_req.get("items") == source_ex["params"].get("items") and
                             cand_req.get("snapshot_id") == source_ex["params"].get("snapshot_id") and
                             cand_req.get("projection") == mode)
        add("phase1_unchanged_and_derived_without_oracle", derivation_ok)
        add("phase1_prefix_body_unchanged", phase1_ex["response_body_sha256"] ==
            next(ex for ex in http_arm["exchanges"] if ex["step"] == "prefix")["response_body_sha256"])
        loc_proj = projected_by_step["context_symbol_location"]["items"][0]["data"]
        ol = oracle["location"]
        add("location_evidence_equal_oracle",
            loc_proj.get("status") == ol["status"] and
            (loc_proj.get("location") or {}).get("path") == ol["path"] and
            (loc_proj.get("location") or {}).get("line") == ol["raw_line1"] and
            (loc_proj.get("location") or {}).get("col") == ol["raw_col1"] and
            (loc_proj.get("location") or {}).get("start_byte") == ol["start_byte"] and
            (loc_proj.get("location") or {}).get("end_byte") == ol["end_byte"] and
            loc_proj.get("name") == oracle["prefix"]["candidate_identity"]["name"] and
            loc_proj.get("symbol_id") == selected["selection"]["symbol_id"])
        file_proj = projected_by_step["context_file_refs_page1"]["items"][0]["data"]
        add("file_evidence_equal_oracle",
            file_proj.get("path") == oracle["file_window"]["path"] and
            file_proj.get("start_line") == oracle["file_window"]["requested_start_line"] and
            file_proj.get("end_line") == oracle["file_window"]["requested_end_line"] and
            file_proj.get("total_lines") == oracle["file_window"]["total_lines"] and
            file_proj.get("lines") == oracle["file_window"]["lines"])
        refs1_proj = projected_by_step["context_file_refs_page1"]["items"][1]["data"]
        refs2_proj = projected_by_step["context_refs_page2"]["items"][0]["data"]
        orf = oracle["refs"]

        def ref_ok(obs: dict[str, Any], exp: dict[str, Any]) -> bool:
            return (obs.get("path") == exp["path"] and obs.get("start_line") == exp["line0"] and
                    obs.get("start_character") == exp["start_character"] and
                    obs.get("end_character") == exp["end_character"] and
                    obs.get("start_byte") == exp["start_byte"] and obs.get("end_byte") == exp["end_byte"] and
                    obs.get("kind") == exp["kind"] and obs.get("origins") == exp["origins"])
        ref1_ok = (refs1_proj.get("complete") == orf["page1"]["complete"] and
                   refs1_proj.get("terminal") == orf["page1"]["terminal"] and
                   refs1_proj.get("next_cursor") == cursor1 and isinstance(cursor1, str) and
                   len(refs1_proj.get("references", [])) == 1 and ref_ok(refs1_proj["references"][0], orf["references"][0]))
        ref2_ok = (refs2_proj.get("complete") == orf["page2"]["complete"] and
                   refs2_proj.get("terminal") == orf["page2"]["terminal"] and
                   refs2_proj.get("next_cursor") is None and
                   len(refs2_proj.get("references", [])) == 1 and ref_ok(refs2_proj["references"][0], orf["references"][1]))
        add("refs_evidence_equal_oracle", ref1_ok and ref2_ok and
            refs1_proj.get("exact_path") == orf["exact_path"] and refs2_proj.get("exact_path") == orf["exact_path"])
        add("refs_real_continuation_cursor_preserved",
            refs1_proj.get("next_cursor") == page1_data.get("next_cursor") and
            isinstance(cursor1, str) and cursor1.startswith("refs1:") and
            page2_ex["params"]["items"][0]["cursor"] == cursor1 and
            projected_by_step["context_refs_page2"]["items"][0].get("next_cursor") is None)
    return {
        "all_checks_passed": all(c["matched"] for c in checks),
        "checks": checks,
    }


def _task_candidate_checks(source_task: dict[str, Any], source_report: dict[str, Any], tasks_doc: dict[str, Any],
                           mode: str, projected_batch_bodies: dict[str, dict[str, Any]],
                           projected_requests: dict[str, dict[str, Any]]) -> dict[str, Any]:
    checks: list[dict[str, Any]] = []
    raw_map = _raw_body_map(source_report)
    ctx_posts = [ex for ex in source_task["repeats"][0]["arms"]["context"]["exchanges"] if ex["method"] == "POST"]

    def add(cid: str, cond: bool) -> None:
        checks.append({"id": cid, "matched": bool(cond)})

    safe_ok = True
    envelope_ok = True
    wrappers_ok = True
    provenance_ok = True
    budget_ok = True
    cursor_ok = True
    for ex in ctx_posts:
        step = ex["step"]
        original = json.loads(raw_map[ex["response_body_sha256"]])
        projected = projected_batch_bodies[step]
        reconstructed = reconstruct_context_body(mode, projected, source_report["index"]["pin_a"])
        if not safe_reconstruction_equal(mode, original, projected, source_report["index"]["pin_a"]):
            safe_ok = False
        if len(projected.get("items", [])) != len(original.get("items", [])):
            envelope_ok = False
        for key in ("schema_version", "snapshot_id", "complete", "partial_reason", "limit_status", "work"):
            if projected.get(key) != original.get(key):
                envelope_ok = False
        if projected.get("response_bytes") != len(canonical_json_bytes(projected)):
            envelope_ok = False
        if projected.get("work") != original.get("work") or projected.get("limit_status") != original.get("limit_status"):
            budget_ok = False
        for before, after in zip(original["items"], projected["items"]):
            if before.get("index") != after.get("index") or before.get("kind") != after.get("kind") or before.get("ok") != after.get("ok"):
                wrappers_ok = False
            if before.get("ok") is False:
                if after != before:
                    wrappers_ok = False
            else:
                if not isinstance(after.get("data"), dict) or after.get("data", {}).get("snapshot_id") == source_report["index"]["pin_a"]:
                    wrappers_ok = False
        # provenance/confidence/origins/evidence/cursor/budget checks on reconstructed vs original
        if comparable_without_declared_changes(mode, reconstructed) != comparable_without_declared_changes(mode, original):
            provenance_ok = False
        for before, after in zip(original["items"], projected["items"]):
            if before.get("ok") is not True:
                continue
            bd, ad = before["data"], after["data"]
            kind = before["kind"]
            if kind == "refs":
                if ad.get("next_cursor") != bd.get("next_cursor"):
                    cursor_ok = False
                for k in ("complete", "terminal", "evidence_complete", "evidence_budget_reached", "partial_reason",
                          "exact_path", "limit", "origin", "requested_symbol_id"):
                    if ad.get(k) != bd.get(k):
                        provenance_ok = False
                if len(ad.get("references", [])) != len(bd.get("references", [])):
                    provenance_ok = False
                else:
                    for br, ar in zip(bd["references"], ad["references"]):
                        if ar.get("evidence") != br.get("evidence") or ar.get("origins") != br.get("origins") or \
                                ar.get("untargeted_origins") != br.get("untargeted_origins") or \
                                ar.get("path") != br.get("path") or ar.get("start_line") != br.get("start_line") or \
                                ar.get("end_line") != br.get("end_line") or ar.get("start_byte") != br.get("start_byte") or \
                                ar.get("end_byte") != br.get("end_byte"):
                            provenance_ok = False
                if ad.get("work") != bd.get("work"):
                    budget_ok = False
            elif kind == "xref":
                if ad.get("status") != bd.get("status") or ad.get("via_reference") != bd.get("via_reference") or \
                        ad.get("candidates_truncated") != bd.get("candidates_truncated") or \
                        ad.get("candidate_count") != bd.get("candidate_count") or \
                        ad.get("primary_symbol_id") != bd.get("primary_symbol_id"):
                    provenance_ok = False
                for bt, at in zip(bd.get("targets", []), ad.get("targets", [])):
                    for key in ("symbol_id", "name", "kind", "scheme", "role", "origins", "confidence",
                                "confidence_scope", "raw_symbol", "rank", "via", "definition"):
                        if at.get(key) != bt.get(key):
                            provenance_ok = False
            elif kind == "file":
                for key in ("encoding", "end_line", "lang", "lines", "path", "start_line", "total_lines"):
                    if ad.get(key) != bd.get(key):
                        provenance_ok = False
            elif kind == "symbol_location":
                for key in ("container", "kind", "lang", "location", "name", "scheme", "status", "symbol_id"):
                    if ad.get(key) != bd.get(key):
                        provenance_ok = False
    add("safe_reconstruction_equal", safe_ok)
    add("envelope_work_and_limits_preserved", envelope_ok)
    add("items_wrappers_and_errors_preserved", wrappers_ok)
    add("provenance_confidence_origins_preserved", provenance_ok)
    add("budget_work_preserved", budget_ok)
    add("refs_cursor_preserved_in_projected_bodies", cursor_ok)
    source_derived = _check_workflow_evidence(source_task, source_report, tasks_doc, mode, projected_batch_bodies, projected_requests)
    for c in source_derived["checks"]:
        add(c["id"], c["matched"])
    add("refs_cursor_and_continuation_preserved",
        cursor_ok and all(c["matched"] for c in source_derived["checks"] if c["id"] == "refs_real_continuation_cursor_preserved"))
    task_oracle_ok = all(c["matched"] for c in source_derived["checks"] if "oracle" in c["id"] or c["id"] in {
        "search_hits_equal_oracle", "file_evidence_equal_oracle", "xref_evidence_equal_oracle",
        "location_evidence_equal_oracle", "refs_evidence_equal_oracle"})
    add("task_oracle_evidence_preserved", task_oracle_ok)
    add("candidate_derivation_without_oracle",
        next(c["matched"] for c in source_derived["checks"] if c["id"] == "phase1_unchanged_and_derived_without_oracle"))
    by_id = {c["id"]: c["matched"] for c in checks}
    result: dict[str, Any] = {"all_checks_passed": all(c["matched"] for c in checks), "checks": checks}
    for key in ("safe_reconstruction_equal", "envelope_work_and_limits_preserved",
                "items_wrappers_and_errors_preserved", "provenance_confidence_origins_preserved",
                "refs_cursor_and_continuation_preserved", "task_oracle_evidence_preserved",
                "candidate_derivation_without_oracle"):
        result[key] = bool(by_id.get(key, False))
    return result


def build_report(source_report: dict[str, Any], tasks_doc: dict[str, Any], corpus_manifest: dict[str, Any],
                 source_paths: dict[str, str] | None = None) -> dict[str, Any]:
    if not isinstance(source_report, dict) or source_report.get("schema") != "openxref-agent-workflow-ab-benchmark-v2":
        fail("source_report_invalid", "source report must be #276 v2 benchmark report")
    if source_report.get("ok") is not True or source_report.get("status") != "success":
        fail("source_report_invalid", "source report is not successful")
    raw_map = _raw_body_map(source_report)
    index = source_report.get("index", {})
    pin_a, pin_b = index.get("pin_a"), index.get("pin_b")
    if not isinstance(pin_a, str) or not isinstance(pin_b, str) or not pin_a or not pin_b or pin_a == pin_b:
        fail("pin_mismatch", "source report index pins invalid")
    source_tasks = {t["id"]: t for t in source_report["tasks"]}
    paths = dict(SOURCE_PATHS)
    if source_paths:
        paths.update(source_paths)
    source = {
        **paths,
        "workflow_report_schema": source_report["schema"],
        "workflow_report_canonical_sha256": sha256_json(source_report),
        "tasks_manifest_canonical_sha256": sha256_json(tasks_doc),
        "corpus_manifest_canonical_sha256": sha256_json(corpus_manifest),
        "pin_a": pin_a,
        "pin_b": pin_b,
        "raw_response_bodies_count": len(raw_map),
        "raw_response_body_hashes": {sha: sha256_bytes(text.encode("utf-8")) for sha, text in sorted(raw_map.items())},
        "raw_response_body_bytes": {sha: len(text.encode("utf-8")) for sha, text in sorted(raw_map.items())},
        "raw_source_report_unmodified_by_tool": True,
        "tasks_oracle_sha256": {t["id"]: sha256_json(t["oracle"]) for t in tasks_doc["tasks"]},
    }

    # Verify deterministic repeats: all 20 repeats have identical exchange raw bodies/bytes/requests.
    deterministic = {}
    for task_id, task in source_tasks.items():
        sig = None
        for rep in task["repeats"]:
            cur = []
            for arm in ("http", "context"):
                for ex in rep["arms"][arm]["exchanges"]:
                    cur.append((arm, ex["phase"], ex["step"], ex["method"], ex["path"], ex["request_body_bytes"],
                                ex["request_body_sha256"], ex["response_body_bytes"], ex["response_body_sha256"],
                                ex["params"]))
            if sig is None:
                sig = cur
            elif cur != sig:
                fail("source_report_invalid", f"source task {task_id} repeats are not byte-deterministic")
        deterministic[task_id] = {"repeats_checked": len(task["repeats"]), "all_repeats_identical": True}

    # Context item.data vs corresponding GET body equivalence.
    pairs = []
    get_step_for = {
        "search_select_file_xref": {
            "context_file_xref": ["file", "xref"],
        },
        "prefix_location_file_refs_exact_pages": {
            "context_symbol_location": ["location"],
            "context_file_refs_page1": ["file", "refs_page1"],
            "context_refs_page2": ["refs_page2"],
        },
    }
    for task_id, task in source_tasks.items():
        http_ex = {ex["step"]: ex for ex in task["repeats"][0]["arms"]["http"]["exchanges"]}
        for ex in task["repeats"][0]["arms"]["context"]["exchanges"]:
            if ex["method"] != "POST":
                continue
            body = json.loads(raw_map[ex["response_body_sha256"]])
            expected_steps = get_step_for[task_id][ex["step"]]
            if len(expected_steps) != len(body["items"]):
                fail("equivalence_mismatch", f"{task_id}/{ex['step']} item count mismatch")
            for item, get_step in zip(body["items"], expected_steps):
                if item.get("ok") is not True:
                    fail("equivalence_mismatch", f"{task_id}/{ex['step']} error item cannot bind GET body")
                data_raw = canonical_json_bytes(item["data"])
                get_raw = raw_map[http_ex[get_step]["response_body_sha256"]].encode("utf-8")
                pairs.append({
                    "task": task_id, "context_step": ex["step"], "item_index": item["index"],
                    "kind": item["kind"], "context_body_sha256": ex["response_body_sha256"],
                    "item_data_sha256": sha256_bytes(data_raw), "item_data_bytes": len(data_raw),
                    "get_step": get_step, "get_body_sha256": http_ex[get_step]["response_body_sha256"],
                    "get_body_bytes": len(get_raw),
                    "equal_bytes": len(data_raw) == len(get_raw),
                    "equal_sha256": sha256_bytes(data_raw) == http_ex[get_step]["response_body_sha256"],
                })
    equivalence = {
        "context_item_data_vs_get": pairs,
        "all_equal": all(p["equal_bytes"] and p["equal_sha256"] for p in pairs),
        "checked_unique_pairs": len(pairs),
    }

    byte_tasks = {}
    for task_id, task in source_tasks.items():
        http_ex = task["repeats"][0]["arms"]["http"]["exchanges"]
        ctx_ex = task["repeats"][0]["arms"]["context"]["exchanges"]
        plain_get = {
            "request_body_bytes": sum(ex["request_body_bytes"] for ex in http_ex),
            "response_body_bytes": sum(ex["response_body_bytes"] for ex in http_ex),
        }
        plain_get["total_body_bytes"] = plain_get["request_body_bytes"] + plain_get["response_body_bytes"]
        existing = {
            "request_body_bytes": sum(ex["request_body_bytes"] for ex in ctx_ex),
            "response_body_bytes": sum(ex["response_body_bytes"] for ex in ctx_ex),
        }
        existing["total_body_bytes"] = existing["request_body_bytes"] + existing["response_body_bytes"]
        batches = []
        for ex in ctx_ex:
            if ex["method"] != "POST":
                continue
            raw_req = canonical_json_bytes(ex["params"])
            if len(raw_req) != ex["request_body_bytes"] or sha256_bytes(raw_req) != ex["request_body_sha256"]:
                fail("bytes_mismatch", f"{task_id}/{ex['step']} source request bytes/hash mismatch")
            body = json.loads(raw_map[ex["response_body_sha256"]])
            dec = decompose_context_response(body)
            batches.append({
                "step": ex["step"],
                "original_response_sha256": ex["response_body_sha256"],
                "request_body_sha256": ex["request_body_sha256"],
                "request_body_bytes": ex["request_body_bytes"],
                **dec,
            })
        existing["context_batches"] = batches
        for key in ("data_bytes", "item_wrapper_and_framing_bytes", "work_serialized_bytes", "envelope_other_bytes",
                    "work_removal_delta_bytes"):
            existing[f"{key}_total"] = sum(b[key] for b in batches)
        existing["response_bytes_delta_vs_get"] = existing["response_body_bytes"] - plain_get["response_body_bytes"]
        existing["total_body_bytes_delta_vs_get"] = existing["total_body_bytes"] - plain_get["total_body_bytes"]
        existing["response_bytes_delta_after_work_removal_vs_get"] = (
            existing["response_bytes_delta_vs_get"] - existing["work_removal_delta_bytes_total"])
        existing["total_body_bytes_delta_after_work_removal_vs_get"] = (
            existing["total_body_bytes_delta_vs_get"] - existing["work_removal_delta_bytes_total"])
        existing["work_removal_alone_offsets_response_delta"] = (
            existing["response_bytes_delta_after_work_removal_vs_get"] <= 0)
        existing["work_removal_alone_offsets_total_body_delta"] = (
            existing["total_body_bytes_delta_after_work_removal_vs_get"] <= 0)

        candidates = {}
        for mode in MODES:
            projected_by_step: dict[str, dict[str, Any]] = {}
            projected_reqs_by_step: dict[str, dict[str, Any]] = {}
            cand_batches = []
            cand_response_bytes = 0
            cand_request_bytes = 0
            phase1_get_response_bytes = 0
            for ex in ctx_ex:
                if ex["method"] == "GET":
                    phase1_get_response_bytes += ex["response_body_bytes"]
                    cand_response_bytes += ex["response_body_bytes"]
                else:
                    original_body = json.loads(raw_map[ex["response_body_sha256"]])
                    projected_body = project_context_body(mode, original_body, pin_a)
                    projected_raw = canonical_json_bytes(projected_body)
                    projected_req = project_request_body(mode, ex["params"], pin_a)
                    projected_req_raw = canonical_json_bytes(projected_req)
                    changes = _projection_changes(mode, original_body, projected_body)
                    projected_by_step[ex["step"]] = projected_body
                    projected_reqs_by_step[ex["step"]] = projected_req
                    cand_response_bytes += len(projected_raw)
                    cand_request_bytes += len(projected_req_raw)
                    cand_batches.append({
                        "step": ex["step"],
                        "projection_field": mode,
                        "original_response_sha256": ex["response_body_sha256"],
                        "original_response_bytes": ex["response_body_bytes"],
                        "projected_response_sha256": sha256_bytes(projected_raw),
                        "projected_response_bytes": len(projected_raw),
                        "original_request_sha256": ex["request_body_sha256"],
                        "original_request_bytes": ex["request_body_bytes"],
                        "projected_request_sha256": sha256_bytes(projected_req_raw),
                        "projected_request_bytes": len(projected_req_raw),
                        "response_delta_vs_original_context": len(projected_raw) - ex["response_body_bytes"],
                        "request_delta_vs_original_context": len(projected_req_raw) - ex["request_body_bytes"],
                        "safe_dedup_fields_removed": changes["safe_dedup_detected"],
                        "explicit_omissions_applied": changes["explicit_omissions_detected"],
                        "projection_contract": mode,
                    })
            evidence_checks = _task_candidate_checks(task, source_report, tasks_doc, mode, projected_by_step, projected_reqs_by_step)
            candidates[mode] = {
                "request_body_bytes": cand_request_bytes,
                "response_body_bytes": cand_response_bytes,
                "total_body_bytes": cand_request_bytes + cand_response_bytes,
                "phase1_get_response_bytes": phase1_get_response_bytes,
                "context_batches": cand_batches,
                "response_bytes_delta_vs_get": cand_response_bytes - plain_get["response_body_bytes"],
                "response_body_bytes_delta_vs_get": cand_response_bytes - plain_get["response_body_bytes"],
                "total_body_bytes_delta_vs_get": cand_request_bytes + cand_response_bytes - plain_get["total_body_bytes"],
                "response_bytes_delta_vs_context": cand_response_bytes - existing["response_body_bytes"],
                "response_body_bytes_delta_vs_context": cand_response_bytes - existing["response_body_bytes"],
                "total_body_bytes_delta_vs_context": cand_request_bytes + cand_response_bytes - existing["total_body_bytes"],
                "response_body_bytes_saving_vs_context": existing["response_body_bytes"] - cand_response_bytes,
                "total_body_bytes_saving_vs_context": existing["total_body_bytes"] - (cand_request_bytes + cand_response_bytes),
                "evidence_equivalence": evidence_checks,
            }
        byte_tasks[task_id] = {
            "workflow": {
                "repeats_checked": deterministic[task_id]["repeats_checked"],
                "all_repeats_identical": deterministic[task_id]["all_repeats_identical"],
                "plain_get": plain_get,
                "existing_context": existing,
            },
            "candidates": candidates,
        }

    any_get = any(byte_tasks[tid]["candidates"][mode]["total_body_bytes"] <
                  byte_tasks[tid]["workflow"]["plain_get"]["total_body_bytes"]
                  for tid in byte_tasks for mode in MODES)
    any_ctx = any(byte_tasks[tid]["candidates"][mode]["total_body_bytes"] <
                  byte_tasks[tid]["workflow"]["existing_context"]["total_body_bytes"]
                  for tid in byte_tasks for mode in MODES)
    recommendation = "propose_minimal_slice" if any_get else "do_not_implement"
    basis = (
        "Canonical UTF-8 JSON body bytes only (request body incl. explicit projection field + response encoding); "
        "bytes are only a proxy, not a token count, no tokenizer/LLM token savings or inference/latency performance is measured or claimed. "
        f"Any candidate beats plain GET total body bytes: {any_get}; beats existing context total body bytes: {any_ctx}. "
        "The #276 context overhead + explicit projection request bytes exceed the reducible duplicated fields on these frozen workflows."
    )
    conclusion = {
        "recommendation": recommendation,
        "any_candidate_beats_plain_get_total_body_bytes": bool(any_get),
        "any_candidate_beats_existing_context_total_body_bytes": bool(any_ctx),
        "best_candidate_vs_plain_get_total_body_bytes": {
            tid: {mode: byte_tasks[tid]["candidates"][mode]["total_body_bytes_delta_vs_get"] for mode in MODES}
            for tid in byte_tasks
        },
        "best_candidate_vs_existing_context_total_body_bytes": {
            tid: {mode: byte_tasks[tid]["candidates"][mode]["total_body_bytes_delta_vs_context"] for mode in MODES}
            for tid in byte_tasks
        },
        "basis": basis,
        "tokenization_measured": False,
        "latency_measured": False,
        "bytes_are_proxy_only": True,
        "no_token_savings_claim": True,
        "no_latency_claim": True,
    }
    limitations = [
        "Byte counts are canonical UTF-8 JSON body bytes including explicit projection request field and projected response encoding; bytes are only a proxy, not a token count, no tokenizer is run and no LLM token savings or inference performance is claimed.",
        "No latency/end-to-end measurement or production optimization is performed; projection is offline only and does not modify production HTTP/CLI/MCP/Web/API/schema, nor does it rewrite or replace #276 raw report/tasks/verifier.",
        "Context batch envelope/work/budget, snapshot_id pin, exact source lines/coordinates, provenance/identity fields, origins, confidence/confidence_scope, completeness/partial/ambiguous/typed error semantics, refs evidence and real exact_path v2 continuation cursor are preserved; safe dedup is reconstructible, while explicit omissions are declared caller-selected convenience fields (xref.refs_endpoint/refs_for), never required task evidence.",
        "Candidate derivation uses only actual phase-1 response bodies and #276-derived context request parameters; no hidden oracle is injected into request construction/selection; L1 heuristic scope is not promoted to semantic proof and cross-project/generation bare symbol mixing is rejected by pin/snapshot checks.",
        "Empty/partial/ambiguous/typed error/cursor/multi-origin/budget edge cases require the offline projection contract to fail closed or preserve data; the archived report covers the frozen Linux v6.12 A slice tasks only, not full API capability claims.",
        "This study is diagnostic and may report negative byte benefit; no recommendation to implement production projection is made unless reproducible net byte benefit is proven, and no custom compression/protocol complexity is used.",
    ]
    return {
        "schema": REPORT_SCHEMA,
        "ok": True,
        "status": "success",
        "source": source,
        "contracts": contracts(),
        "equivalence": equivalence,
        "byte_decomposition": {
            "tasks": byte_tasks,
            "tokenization_measured": False,
            "latency_measured": False,
            "bytes_are_proxy_only": True,
        },
        "conclusion": conclusion,
        "limitations": limitations,
    }


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source-report", default=str(DEFAULT_SOURCE_REPORT))
    parser.add_argument("--tasks", default=str(DEFAULT_TASKS))
    parser.add_argument("--corpus-manifest", default=str(DEFAULT_CORPUS_MANIFEST))
    parser.add_argument("--out", default="-", help="new report target (refuses existing/symlink) or - for stdout")
    args = parser.parse_args(argv)
    if args.out != "-":
        raw_target = Path(args.out)
        if raw_target.is_symlink():
            fail("output_symlink", f"refusing symlink output target: {raw_target}")
        target = Path(os.path.abspath(raw_target))
        if not target.parent.exists():
            fail("output_parent_missing", f"output directory does not exist: {target.parent}")
        if target.exists():
            fail("output_exists", f"refusing to overwrite existing output target: {target}")
        args.out = str(target)
    return args


def main(argv: list[str] | None = None) -> int:
    args = None
    try:
        args = parse_args(list(sys.argv[1:] if argv is None else argv))
        source_report = json.loads(Path(args.source_report).read_text(encoding="utf-8"))
        tasks_doc = json.loads(Path(args.tasks).read_text(encoding="utf-8"))
        corpus_manifest = json.loads(Path(args.corpus_manifest).read_text(encoding="utf-8"))
        report = build_report(source_report, tasks_doc, corpus_manifest)
    except ProjectionError as exc:
        payload = {"schema": REPORT_SCHEMA, "ok": False, "status": "failed",
                   "error": {"code": exc.code, "message": exc.message, "details": exc.details}}
        text = json.dumps(payload, ensure_ascii=False, indent=2) + "\n"
        if args is not None and args.out != "-":
            try:
                flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
                if hasattr(os, "O_NOFOLLOW"):
                    flags |= os.O_NOFOLLOW
                fd = os.open(args.out, flags, 0o644)
                with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fh:
                    fh.write(text)
            except OSError:
                pass
        sys.stdout.write(text)
        return 1
    except Exception as exc:
        payload = {"schema": REPORT_SCHEMA, "ok": False, "status": "failed",
                   "error": {"code": "internal_error", "message": str(exc), "details": None}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    text = json.dumps(report, ensure_ascii=False, indent=2) + "\n"
    if args.out == "-":
        sys.stdout.write(text)
        sys.stdout.flush()
        return 0
    try:
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
        if hasattr(os, "O_NOFOLLOW"):
            flags |= os.O_NOFOLLOW
        fd = os.open(args.out, flags, 0o644)
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fh:
            fh.write(text)
    except FileExistsError:
        payload = {"schema": REPORT_SCHEMA, "ok": False, "status": "failed",
                   "error": {"code": "output_exists", "message": f"refusing to overwrite existing output target: {args.out}"}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    except OSError as exc:
        code = "output_symlink" if getattr(exc, "errno", None) == errno.ELOOP else "output_failed"
        payload = {"schema": REPORT_SCHEMA, "ok": False, "status": "failed",
                   "error": {"code": code, "message": str(exc)}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
