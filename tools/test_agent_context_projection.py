#!/usr/bin/env python3
"""Unit, synthetic edge, CLI and verifier negative-control tests for #277 context projection feasibility."""

from __future__ import annotations

import copy
import hashlib
import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
SOURCE_REPORT_PATH = ROOT / "docs" / "data" / "agent-workflow-ab-linux-v6.12-06ac8ac.results.json"
TASKS_PATH = TOOLS / "agent-workflow-ab.tasks.json"
CORPUS_MANIFEST_PATH = ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"
REPORT_PATH = ROOT / "docs" / "data" / "agent-context-projection-linux-v6.12-06ac8ac.results.json"
TOOL_PATH = TOOLS / "agent_context_projection.py"
VERIFIER_PATH = TOOLS / "verify_agent_context_projection_report.py"
WORKFLOW_VERIFIER_PATH = TOOLS / "verify_agent_workflow_ab_report.py"
LEGACY_REPORT_PATH = ROOT / "docs" / "data" / "mcp-real-project-linux-v6.12-8dfdec5.results.json"
LEGACY_TASKS_PATH = TOOLS / "real-project-mcp-workflow.tasks.json"
LEGACY_VERIFIER_PATH = TOOLS / "verify_mcp_real_project_report.py"


def _load(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


T = _load("agent_context_projection", TOOL_PATH)
V = _load("verify_agent_context_projection_report", VERIFIER_PATH)
V276 = _load("verify_agent_workflow_ab_report", WORKFLOW_VERIFIER_PATH)
V160 = _load("verify_mcp_real_project_report", LEGACY_VERIFIER_PATH)


def make_context_body(items, *, complete=True, partial_reason=None, limit_status=None,
                      work=None, pin="gen-pin-277", work_bytes=None):
    body = {
        "schema_version": 1,
        "snapshot_id": pin,
        "complete": complete,
        "partial_reason": partial_reason,
        "limit_status": limit_status if limit_status is not None else {"hit": False, "kind": None, "limit": None, "used": None},
        "response_bytes": 0,
        "items": items,
        "work": work if work is not None else {
            "budget": {"deadline_ms": 5000, "items": 16, "request_bytes": 262144, "response_bytes": 2097152, "work_file_bytes": 8388608},
            "failed_items": 0, "file_bytes_read": 0, "file_items_ok": 0, "items_processed": len(items),
            "items_requested": len(items), "refs_items_ok": 0, "relationships_items_ok": 0,
            "search_items_ok": 0, "skipped_items": 0, "successful_items": len(items),
            "symbol_location_items_ok": 0, "xref_items_ok": 0,
        },
    }
    for _ in range(8):
        raw = json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        if body["response_bytes"] == len(raw):
            break
        body["response_bytes"] = len(raw)
    return body


def make_error_item(index, kind, code="batch_deadline_exceeded", retryable=True, limit=None):
    error = {"error": "context batch deadline exceeded", "code": code, "retryable": retryable}
    if limit is not None:
        error["limit"] = limit
    return {"index": index, "kind": kind, "ok": False, "error": error}


class ProjectionContractTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.source = json.loads(SOURCE_REPORT_PATH.read_text(encoding="utf-8"))
        cls.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        cls.corpus = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))
        cls.pin = cls.source["index"]["pin_a"]
        cls.raw = cls.source["raw_response_bodies"]

    def test_contracts_define_two_opt_in_modes_with_controlled_fields(self):
        contracts = T.contracts()
        self.assertEqual(T.MODES, ["fields_v1", "compact_evidence_v1"])
        self.assertEqual(set(contracts), set(T.MODES))
        self.assertEqual(T.OPT_IN_FIELD, "projection")
        for mode in T.MODES:
            c = contracts[mode]
            self.assertEqual(c["mode"], mode)
            self.assertIs(c["default_off"], True)
            self.assertEqual(c["opt_in_request"]["field"], "projection")
            self.assertEqual(c["opt_in_request"]["value"], mode)
            self.assertIn("request", c["opt_in_request"]["counting"].lower())
            self.assertIsInstance(c["safe_dedup"], list)
            self.assertGreater(len(c["safe_dedup"]), 0)
            self.assertIsInstance(c["explicit_omissions"], list)
            self.assertGreater(len(c["explicit_omissions"]), 0)
            self.assertIn("work", str(c["preserved"]).lower())
            self.assertIn("cursor", str(c["preserved"]).lower())
            self.assertIn("confidence", str(c["preserved"]).lower())
            self.assertIn("error", str(c["preserved"]).lower())
            self.assertIn("reconstruct", str(c).lower())
            self.assertNotIn("gzip", json.dumps(c).lower())
            self.assertNotIn("zstd", json.dumps(c).lower())

    def test_projection_reconstructs_real_context_bodies_without_hiding_work(self):
        context_body_hashes = set()
        for task in self.source["tasks"]:
            for rep in task["repeats"]:
                for ex in rep["arms"]["context"]["exchanges"]:
                    if ex["method"] == "POST":
                        context_body_hashes.add(ex["response_body_sha256"])
        self.assertEqual(len(context_body_hashes), 4)
        for sha in context_body_hashes:
            raw = self.raw[sha]["body"].encode("utf-8")
            original = json.loads(raw)
            for mode in T.MODES:
                projected = T.project_context_body(mode, original, self.pin)
                pbytes = T.canonical_json_bytes(projected)
                self.assertEqual(projected["response_bytes"], len(pbytes))
                self.assertLess(len(pbytes), len(raw), f"{mode} should reduce bytes on {sha[:8]}")
                self.assertEqual(projected["complete"], original["complete"])
                self.assertEqual(projected["partial_reason"], original["partial_reason"])
                self.assertEqual(projected["limit_status"], original["limit_status"])
                self.assertEqual(projected["work"], original["work"], "work/budget summary must not be hidden or altered")
                self.assertEqual(projected["schema_version"], original["schema_version"])
                self.assertEqual(projected["snapshot_id"], original["snapshot_id"])
                self.assertEqual(len(projected["items"]), len(original["items"]))
                for before_item, after_item in zip(original["items"], projected["items"]):
                    self.assertEqual(after_item["index"], before_item["index"])
                    self.assertEqual(after_item["kind"], before_item["kind"])
                    self.assertEqual(after_item["ok"], before_item["ok"])
                    if after_item["ok"]:
                        self.assertNotIn("snapshot_id", after_item["data"])
                    else:
                        self.assertEqual(after_item, before_item)
                reconstructed = T.reconstruct_context_body(mode, projected, self.pin)
                self.assertTrue(T.safe_reconstruction_equal(mode, original, projected, self.pin))
                self.assertEqual(
                    T.comparable_without_declared_changes(mode, reconstructed),
                    T.comparable_without_declared_changes(mode, original),
                )
                for before_item, after_item in zip(original["items"], projected["items"]):
                    if after_item["kind"] == "refs":
                        self.assertEqual(after_item["data"]["next_cursor"],
                                         before_item["data"]["next_cursor"])

    def test_request_projection_only_adds_explicit_opt_in_and_counts_bytes(self):
        pin = self.pin
        context_exchanges = []
        for task in self.source["tasks"]:
            for ex in task["repeats"][0]["arms"]["context"]["exchanges"]:
                if ex["method"] == "POST":
                    context_exchanges.append(ex)
        self.assertEqual(len(context_exchanges), 4)
        for ex in context_exchanges:
            original_req = ex["params"]
            raw_original = T.canonical_json_bytes(original_req)
            self.assertEqual(len(raw_original), ex["request_body_bytes"])
            self.assertEqual(T.sha256_bytes(raw_original), ex["request_body_sha256"])
            for mode in T.MODES:
                projected_req = T.project_request_body(mode, original_req, pin)
                expected = copy.deepcopy(original_req)
                expected["projection"] = mode
                self.assertEqual(projected_req, expected)
                self.assertEqual(projected_req["snapshot_id"], original_req["snapshot_id"])
                self.assertEqual(projected_req["items"], original_req["items"])
                pbytes = T.canonical_json_bytes(projected_req)
                self.assertGreater(len(pbytes), len(raw_original))
                self.assertEqual(len(pbytes) - len(raw_original), len((',' + json.dumps("projection", ensure_ascii=False) + ':' + json.dumps(mode, ensure_ascii=False)).encode("utf-8")))
        with self.assertRaises(T.ProjectionError) as ctx:
            T.project_request_body("fields_v1", context_exchanges[0]["params"], "gen-wrong-pin")
        self.assertEqual(ctx.exception.code, "pin_mismatch")

    def test_projection_rejects_wrong_pin_and_invalid_body(self):
        context_sha = next(
            ex["response_body_sha256"]
            for task in self.source["tasks"] for rep in task["repeats"]
            for ex in rep["arms"]["context"]["exchanges"] if ex["method"] == "POST"
        )
        original = json.loads(self.raw[context_sha]["body"])
        with self.assertRaises(T.ProjectionError) as ctx:
            T.project_context_body("fields_v1", original, "gen-wrong-pin")
        self.assertEqual(ctx.exception.code, "pin_mismatch")
        with self.assertRaises(T.ProjectionError):
            T.project_context_body("unknown_mode", original, self.pin)
        with self.assertRaises(T.ProjectionError):
            T.project_context_body("fields_v1", {"snapshot_id": self.pin}, self.pin)

    def test_p1_nested_item_snapshot_identity_supported_kinds_and_provenance_fail_closed(self):
        pin_a = self.source["index"]["pin_a"]
        pin_b = self.source["index"]["pin_b"]
        context_bodies = {}
        for task in self.source["tasks"]:
            for ex in task["repeats"][0]["arms"]["context"]["exchanges"]:
                if ex["method"] == "POST":
                    body = json.loads(self.raw[ex["response_body_sha256"]]["body"])
                    context_bodies[ex["step"]] = body
        task1_body = copy.deepcopy(context_bodies["context_file_xref"])
        task2_refs_body = copy.deepcopy(context_bodies["context_refs_page2"])
        for mode in T.MODES:
            # Correct A control succeeds and reconstructs.
            good = T.project_context_body(mode, task1_body, pin_a)
            self.assertTrue(T.safe_reconstruction_equal(mode, task1_body, good, pin_a))
            restored = T.reconstruct_context_body(mode, good, pin_a)
            self.assertEqual(restored["items"][0]["data"]["snapshot_id"], pin_a)
            # Nested item.data pin B is rejected fail-closed in both project and reconstruct.
            nested_b = copy.deepcopy(task1_body)
            nested_b["items"][0]["data"]["snapshot_id"] = pin_b
            with self.assertRaises(T.ProjectionError) as ctx:
                T.project_context_body(mode, nested_b, pin_a)
            self.assertEqual(ctx.exception.code, "pin_mismatch")
            self.assertFalse(T.safe_reconstruction_equal(mode, nested_b, good, pin_a))
            crafted = copy.deepcopy(good)
            crafted["items"][0]["data"]["snapshot_id"] = pin_b
            with self.assertRaises(T.ProjectionError) as ctx2:
                T.reconstruct_context_body(mode, crafted, pin_a)
            self.assertEqual(ctx2.exception.code, "pin_mismatch")
            # Missing / null / wrong-type nested snapshot identity is rejected, never masked by reconstruction.
            for mutation, expected_code in (
                (lambda d: d.pop("snapshot_id", None), "missing_item_snapshot_identity"),
                (lambda d: d.__setitem__("snapshot_id", None), "invalid_item_snapshot_identity"),
                (lambda d: d.__setitem__("snapshot_id", 123), "invalid_item_snapshot_identity"),
                (lambda d: d.__setitem__("snapshot_id", ""), "invalid_item_snapshot_identity"),
            ):
                bad = copy.deepcopy(task1_body)
                mutation(bad["items"][0]["data"])
                with self.assertRaises(T.ProjectionError) as ctx3:
                    T.project_context_body(mode, bad, pin_a)
                self.assertEqual(ctx3.exception.code, expected_code)
                self.assertFalse(T.safe_reconstruction_equal(mode, bad, good, pin_a))
                if expected_code != "missing_item_snapshot_identity":
                    # A projected body already legitimately omits deduped snapshot_id; only present-but-invalid values reject.
                    crafted_bad = copy.deepcopy(good)
                    mutation(crafted_bad["items"][0]["data"])
                    with self.assertRaises(T.ProjectionError):
                        T.reconstruct_context_body(mode, crafted_bad, pin_a)
            # Projected body legitimately missing snapshot_id reconstructs from validated envelope pin.
            dedup = copy.deepcopy(good)
            self.assertNotIn("snapshot_id", dedup["items"][0]["data"])
            self.assertEqual(T.reconstruct_context_body(mode, dedup, pin_a)["items"][0]["data"]["snapshot_id"], pin_a)
            # Unsupported item kinds are rejected, including error wrappers, never pretended supported.
            for ok_value in (True, False):
                bad_kind = copy.deepcopy(task1_body)
                bad_kind["items"][0]["kind"] = "search"
                if ok_value is False:
                    bad_kind["items"][0] = make_error_item(0, "search", code="bad_request", retryable=False)
                else:
                    bad_kind["items"][0]["ok"] = True
                with self.assertRaises(T.ProjectionError) as ctx4:
                    T.project_context_body(mode, bad_kind, pin_a)
                self.assertEqual(ctx4.exception.code, "unsupported_item_kind")
                crafted_kind = copy.deepcopy(good)
                crafted_kind["items"][0]["kind"] = "search"
                with self.assertRaises(T.ProjectionError) as ctx5:
                    T.reconstruct_context_body(mode, crafted_kind, pin_a)
                self.assertEqual(ctx5.exception.code, "unsupported_item_kind")
            # Missing required provenance fails closed in project and reconstruct.
            for bad_body, mutate in (
                (task1_body, lambda b: b["items"][0]["data"].pop("lines")),
                (task1_body, lambda b: b["items"][1]["data"]["targets"][0].pop("origins")),
                (task2_refs_body, lambda b: b["items"][0]["data"]["references"][0].pop("evidence")),
            ):
                missing_prov = copy.deepcopy(bad_body)
                mutate(missing_prov)
                with self.assertRaises(T.ProjectionError) as ctx6:
                    T.project_context_body(mode, missing_prov, pin_a)
                self.assertEqual(ctx6.exception.code, "missing_item_provenance")
                self.assertFalse(T.safe_reconstruction_equal(mode, missing_prov, good, pin_a))

    def test_p2_compact_boundary_alias_multi_origin_untargeted_conflict_partial(self):
        pin = self.source["index"]["pin_a"]
        base = None
        page1 = None
        for task in self.source["tasks"]:
            if task["id"] != "prefix_location_file_refs_exact_pages":
                continue
            for ex in task["repeats"][0]["arms"]["context"]["exchanges"]:
                if ex["step"] == "context_refs_page2":
                    base = json.loads(self.raw[ex["response_body_sha256"]]["body"])
                elif ex["step"] == "context_file_refs_page1":
                    page1 = json.loads(self.raw[ex["response_body_sha256"]]["body"])
        self.assertIsNotNone(base)
        self.assertIsNotNone(page1)
        self.assertEqual(base["items"][0]["kind"], "refs")
        self.assertEqual(len(base["items"][0]["data"]["references"]), 1)
        summary_keys = ("status", "relation", "confidence", "confidence_scope", "target_rank", "target_symbol_id")

        def ref_of(body):
            return body["items"][0]["data"]["references"][0]

        # Control: conservative eligible single evidence tuple is compacted; fields_v1 never rewrites refs summary.
        for mode, should_drop in (("fields_v1", False), ("compact_evidence_v1", True)):
            projected = T.project_context_body(mode, copy.deepcopy(base), pin)
            pref = ref_of(projected)
            for key in summary_keys:
                if should_drop:
                    self.assertNotIn(key, pref)
                else:
                    self.assertIn(key, pref)
            self.assertEqual(pref["evidence"], ref_of(base)["evidence"])
            self.assertTrue(T.safe_reconstruction_equal(mode, base, projected, pin))
        # Real non-terminal continuation page (complete=false, terminal=false, evidence_complete=true,
        # preserved next_cursor) stays eligible and keeps its exact continuation cursor.
        page1_index = next(i for i, item in enumerate(page1["items"]) if item["kind"] == "refs")
        page1_refs = page1["items"][page1_index]["data"]
        self.assertIs(page1_refs["complete"], False)
        self.assertIs(page1_refs["terminal"], False)
        self.assertIs(page1_refs["evidence_complete"], True)
        self.assertIsInstance(page1_refs["next_cursor"], str)
        page1_proj = T.project_context_body("compact_evidence_v1", copy.deepcopy(page1), pin)
        page1_proj_refs = page1_proj["items"][page1_index]["data"]
        self.assertEqual(page1_proj_refs["next_cursor"], page1_refs["next_cursor"])
        for key in summary_keys:
            self.assertNotIn(key, page1_proj_refs["references"][0])
        self.assertTrue(T.safe_reconstruction_equal("compact_evidence_v1", page1, page1_proj, pin))
        variants = []

        def via_alias(b):
            ref_of(b)["evidence"][0]["via_alias"] = True
        variants.append(("via_alias", via_alias))

        def multi_origin_untargeted(b):
            ref = ref_of(b)
            ref["origins"] = ["l1", "scip"]
            ref["untargeted_origins"] = ["scip"]
        variants.append(("multi_origin_untargeted", multi_origin_untargeted))

        def single_target_untargeted_scip(b):
            ref_of(b)["untargeted_origins"] = ["scip"]
        variants.append(("untargeted_only", single_target_untargeted_scip))

        def primary_conflict(b):
            ref_of(b)["primary_conflict"] = True
        variants.append(("primary_conflict", primary_conflict))

        def evidence_partial(b):
            ref = ref_of(b)
            ref["evidence_partial"] = True
            ref["primary_is_final"] = False
            ref["partial_reason"] = "evidence budget reached"
        variants.append(("evidence_partial", evidence_partial))

        def mixed_relation(b):
            ref_of(b)["relation"] = "mixed"
        variants.append(("mixed_relation", mixed_relation))

        def two_evidence(b):
            ref = ref_of(b)
            ev2 = copy.deepcopy(ref["evidence"][0])
            ev2["origin"] = "scip"
            ev2["rank"] = 1
            ev2["target_symbol_id"] = 999
            ev2["confidence"] = "exact"
            ref["evidence"].append(ev2)
        variants.append(("two_evidence", two_evidence))

        def item_evidence_incomplete(b):
            b["items"][0]["data"]["evidence_complete"] = False
        variants.append(("item_evidence_incomplete", item_evidence_incomplete))

        def item_evidence_budget_reached(b):
            b["items"][0]["data"]["evidence_budget_reached"] = True
        variants.append(("item_evidence_budget_reached", item_evidence_budget_reached))

        def item_partial_reason(b):
            b["items"][0]["data"]["partial_reason"] = "context deadline exceeded"
        variants.append(("item_partial_reason", item_partial_reason))

        def item_incomplete_without_cursor(b):
            d = b["items"][0]["data"]
            d["complete"] = False
            d["terminal"] = False
            d["next_cursor"] = None
        variants.append(("item_incomplete_without_cursor", item_incomplete_without_cursor))

        def item_incomplete_terminal(b):
            d = b["items"][0]["data"]
            d["complete"] = False
            d["terminal"] = True
            d["next_cursor"] = None
        variants.append(("item_incomplete_terminal", item_incomplete_terminal))

        for name, mutate in variants:
            body = copy.deepcopy(base)
            mutate(body)
            for mode in T.MODES:
                projected = T.project_context_body(mode, body, pin)
                pref = ref_of(projected)
                for key in summary_keys:
                    self.assertIn(key, pref, (name, mode, key))
                self.assertEqual(pref["evidence"], ref_of(body)["evidence"], (name, mode))
                self.assertEqual(pref["origins"], ref_of(body)["origins"], (name, mode))
                self.assertEqual(pref["untargeted_origins"], ref_of(body)["untargeted_origins"], (name, mode))
                self.assertEqual(pref["primary_conflict"], ref_of(body)["primary_conflict"], (name, mode))
                self.assertEqual(pref["evidence_partial"], ref_of(body)["evidence_partial"], (name, mode))
                self.assertEqual(pref["partial_reason"], ref_of(body)["partial_reason"], (name, mode))
                self.assertTrue(T.safe_reconstruction_equal(mode, body, projected, pin))
        # Crafted compact projection dropping summary scalars on a non-eligible (alias) ref must fail closed.
        bad_body = copy.deepcopy(base)
        via_alias(bad_body)
        projected = T.project_context_body("compact_evidence_v1", bad_body, pin)
        for key in summary_keys:
            projected["items"][0]["data"]["references"][0].pop(key)
        with self.assertRaises(T.ProjectionError) as ctx:
            T.reconstruct_context_body("compact_evidence_v1", projected, pin)
        self.assertEqual(ctx.exception.code, "missing_item_provenance")
        self.assertFalse(T.safe_reconstruction_equal("compact_evidence_v1", bad_body, projected, pin))
        # Crafted compact projection dropping summary scalars on a partial/budget-reached item must fail closed.
        for mutate in (item_evidence_incomplete, item_evidence_budget_reached, item_partial_reason,
                       item_incomplete_without_cursor):
            partial_body = copy.deepcopy(base)
            mutate(partial_body)
            projected = T.project_context_body("compact_evidence_v1", partial_body, pin)
            for key in summary_keys:
                projected["items"][0]["data"]["references"][0].pop(key)
            with self.assertRaises(T.ProjectionError) as ctx_partial:
                T.reconstruct_context_body("compact_evidence_v1", projected, pin)
            self.assertEqual(ctx_partial.exception.code, "missing_item_provenance")
            self.assertFalse(T.safe_reconstruction_equal("compact_evidence_v1", partial_body, projected, pin))
            # fields_v1 must also reject refs summary omissions (no implicit compact mode).
            fields_body = copy.deepcopy(base)
            mutate(fields_body)
            fields_proj = T.project_context_body("fields_v1", fields_body, pin)
            for key in summary_keys:
                fields_proj["items"][0]["data"]["references"][0].pop(key)
            with self.assertRaises(T.ProjectionError) as ctx_fields:
                T.reconstruct_context_body("fields_v1", fields_proj, pin)
            self.assertEqual(ctx_fields.exception.code, "missing_item_provenance")

    def test_projection_handles_empty_partial_ambiguous_error_cursor_multi_origin_budget(self):
        pin = "gen-pin-277"
        # Empty result lists remain present; no field collapse into success.
        empty_refs_data = {
            "complete": True, "evidence_budget_reached": False, "evidence_complete": True,
            "exact_path": "a.c", "limit": 1, "next_cursor": None, "origin": None,
            "partial_reason": None, "references": [], "requested_symbol_id": 7,
            "response_bytes": 1, "snapshot_id": pin, "terminal": True,
            "work": {"posting_rows": 0, "ref_rows": 0, "target_rows": 0, "evidence_rows": 0, "sqlite_vm_steps": 1},
        }
        empty_file_data = {
            "encoding": "utf-8-lossy", "end_line": 0, "lang": "c", "lines": [],
            "path": "a.c", "snapshot_id": pin, "start_line": 0, "total_lines": 0,
        }
        empty_xref_data = {
            "candidate_count": 0, "candidate_count_raw": 0, "candidates_truncated": False,
            "primary_symbol_id": None, "refs_endpoint": "/api/v1/refs", "refs_for": None,
            "snapshot_id": pin, "status": "unresolved", "targets": [], "via_reference": False,
        }
        empty_body = make_context_body([
            {"index": 0, "kind": "file", "ok": True, "data": empty_file_data},
            {"index": 1, "kind": "refs", "ok": True, "data": empty_refs_data},
            {"index": 2, "kind": "xref", "ok": True, "data": empty_xref_data},
        ], pin=pin)
        for mode in T.MODES:
            proj = T.project_context_body(mode, empty_body, pin)
            self.assertEqual(len(proj["items"][0]["data"]["lines"]), 0)
            self.assertEqual(len(proj["items"][1]["data"]["references"]), 0)
            self.assertEqual(len(proj["items"][2]["data"]["targets"]), 0)
            self.assertEqual(proj["items"][2]["data"]["status"], "unresolved")
            self.assertTrue(T.safe_reconstruction_equal(mode, empty_body, proj, pin))

        # Legal partial/abort + typed error item: complete/limit/work/error preserved, never promoted.
        limit = {"kind": "deadline", "limit": 5000, "used": 5000}
        partial_work = {
            "budget": {"deadline_ms": 5000, "items": 16, "request_bytes": 262144, "response_bytes": 2097152, "work_file_bytes": 8388608},
            "failed_items": 1, "file_bytes_read": 12, "file_items_ok": 0, "items_processed": 1,
            "items_requested": 2, "refs_items_ok": 0, "relationships_items_ok": 0,
            "search_items_ok": 0, "skipped_items": 1, "successful_items": 0,
            "symbol_location_items_ok": 0, "xref_items_ok": 0,
        }
        partial_body = make_context_body([
            make_error_item(0, "file", code="batch_deadline_exceeded", retryable=True, limit=limit),
            make_error_item(1, "refs", code="batch_deadline_exceeded", retryable=True, limit=limit),
        ], complete=False, partial_reason="context batch deadline exceeded", limit_status={"hit": True, **limit}, work=partial_work, pin=pin)
        for mode in T.MODES:
            proj = T.project_context_body(mode, partial_body, pin)
            self.assertIs(proj["complete"], False)
            self.assertEqual(proj["partial_reason"], partial_body["partial_reason"])
            self.assertEqual(proj["limit_status"], {"hit": True, **limit})
            self.assertEqual(proj["work"], partial_work)
            self.assertEqual(proj["items"], partial_body["items"])
            self.assertTrue(T.safe_reconstruction_equal(mode, partial_body, proj, pin))

        # Ambiguous xref + multi-origin refs: never drop evidence/identity/confidence/origins/cursor.
        def loc(path, line, sc, ec, sb, eb, role="definition"):
            return {"confidence": "heuristic", "confidence_scope": "current", "end_byte": eb,
                    "end_character": ec, "end_line": line, "origins": ["l1", "scip"], "path": path,
                    "role": role, "start_byte": sb, "start_character": sc, "start_line": line}

        t1 = loc("a.c", 10, 0, 4, 100, 104)
        t2 = loc("b.c", 20, 1, 5, 200, 204)
        amb_xref = {
            "candidate_count": 2, "candidate_count_raw": 2, "candidates_truncated": False,
            "primary_symbol_id": None, "refs_endpoint": "/api/v1/refs", "refs_for": None,
            "snapshot_id": pin, "status": "ambiguous", "via_reference": False,
            "targets": [
                {"confidence": "heuristic", "confidence_scope": "current", "definition": t1,
                 "definitions": [t1], "kind": "function", "location": {k: t1[k] for k in ("path", "start_line", "end_line", "start_character", "end_character", "start_byte", "end_byte")},
                 "locations": [t1], "name": "same", "origins": ["l1", "scip"], "rank": 0,
                 "raw_symbol": "c|a.c||function|same", "role": "definition", "scheme": "l1", "symbol_id": 11, "via": None},
                {"confidence": "heuristic", "confidence_scope": "current", "definition": t2,
                 "definitions": [t2, t1], "kind": "function", "location": {k: t2[k] for k in ("path", "start_line", "end_line", "start_character", "end_character", "start_byte", "end_byte")},
                 "locations": [t2, t1], "name": "same", "origins": ["l1"], "rank": 1,
                 "raw_symbol": "c|b.c||function|same", "role": "definition", "scheme": "l1", "symbol_id": 22, "via": None},
            ],
        }
        cursor = "refs1:" + json.dumps({"v": 2, "snapshot_id": pin, "symbol_id": 7, "origin": None, "path": "a.c", "exact_path": "a.c", "start_byte": 100, "end_byte": 104}, separators=(",", ":")).encode().hex()
        ev_single = {"confidence": "heuristic", "confidence_scope": "current", "origin": "l1", "rank": 0,
                     "raw_target_symbol_id": 7, "relation": "primary", "status": "resolved",
                     "target_symbol_id": 7, "via_alias": False}
        ev_multi_a = {"confidence": "heuristic", "confidence_scope": "current", "origin": "l1", "rank": 0,
                      "raw_target_symbol_id": 7, "relation": "primary", "status": "resolved",
                      "target_symbol_id": 7, "via_alias": False}
        ev_multi_b = {"confidence": "exact", "confidence_scope": "current", "origin": "scip", "rank": 1,
                      "raw_target_symbol_id": 70, "relation": "candidate", "status": "resolved",
                      "target_symbol_id": 70, "via_alias": False}
        ref_single = {
            "candidates_truncated": False, "confidence": "heuristic", "confidence_scope": "current",
            "end_byte": 104, "end_character": 4, "end_line": 10, "evidence": [ev_single],
            "evidence_partial": False, "kind": "call", "origins": ["l1"], "partial_reason": None,
            "path": "a.c", "primary_conflict": False, "primary_is_final": True, "relation": "primary",
            "start_byte": 100, "start_character": 0, "start_line": 10, "status": "resolved",
            "target_rank": 0, "target_symbol_id": 7, "untargeted_origins": [],
        }
        ref_multi = {
            "candidates_truncated": False, "confidence": "heuristic", "confidence_scope": "current",
            "end_byte": 104, "end_character": 4, "end_line": 10, "evidence": [ev_multi_a, ev_multi_b],
            "evidence_partial": False, "kind": "call", "origins": ["l1", "scip"], "partial_reason": None,
            "path": "a.c", "primary_conflict": True, "primary_is_final": True, "relation": "mixed",
            "start_byte": 100, "start_character": 0, "start_line": 10, "status": "resolved",
            "target_rank": 0, "target_symbol_id": 7, "untargeted_origins": [],
        }
        refs_data = {
            "complete": False, "evidence_budget_reached": False, "evidence_complete": True,
            "exact_path": "a.c", "limit": 2, "next_cursor": cursor, "origin": None,
            "partial_reason": None, "references": [ref_single, ref_multi],
            "requested_symbol_id": 7, "response_bytes": 1, "snapshot_id": pin, "terminal": False,
            "work": {"posting_rows": 2, "ref_rows": 2, "target_rows": 2, "evidence_rows": 3, "sqlite_vm_steps": 10},
        }
        edge_body = make_context_body([
            {"index": 0, "kind": "xref", "ok": True, "data": amb_xref},
            {"index": 1, "kind": "refs", "ok": True, "data": refs_data},
        ], pin=pin)
        for mode in T.MODES:
            proj = T.project_context_body(mode, edge_body, pin)
            xo = proj["items"][0]["data"]
            self.assertEqual(xo["status"], "ambiguous")
            self.assertIsNone(xo["primary_symbol_id"])
            self.assertEqual(len(xo["targets"]), 2)
            self.assertNotIn("definitions", xo["targets"][0])
            self.assertIn("definitions", xo["targets"][1], "multi-entry definitions must not be trimmed")
            self.assertEqual(xo["targets"][1]["definitions"], [t2, t1])
            ro = proj["items"][1]["data"]
            self.assertEqual(ro["next_cursor"], cursor)
            self.assertEqual(ro["references"][0]["evidence"], [ev_single])
            self.assertEqual(ro["references"][1]["evidence"], [ev_multi_a, ev_multi_b])
            self.assertEqual(ro["references"][1]["origins"], ["l1", "scip"])
            if mode == "compact_evidence_v1":
                self.assertNotIn("status", ro["references"][0])
                self.assertIn("status", ro["references"][1], "multi-origin summary must not be dropped")
                self.assertIn("confidence", ro["references"][1])
                self.assertEqual(ro["references"][1]["confidence_scope"], "current")
            self.assertEqual(proj["work"], edge_body["work"])
            self.assertTrue(T.safe_reconstruction_equal(mode, edge_body, proj, pin))

    def test_decompose_real_context_responses_and_work_removal(self):
        for sha, entry in self.raw.items():
            body = json.loads(entry["body"])
            if "items" not in body or "schema_version" not in body:
                continue
            d = T.decompose_context_response(body)
            self.assertEqual(d["response_body_bytes"], len(entry["body"].encode("utf-8")))
            self.assertEqual(d["data_bytes"] + d["item_wrapper_and_framing_bytes"] +
                             d["work_serialized_bytes"] + d["envelope_other_bytes"],
                             d["response_body_bytes"])
            self.assertGreater(d["work_serialized_bytes"], 0)
            self.assertGreater(d["work_removal_delta_bytes"], 0)
            self.assertEqual(d["hypothetical_without_work_response_bytes"],
                             d["response_body_bytes"] - d["work_removal_delta_bytes"])


class FeasibilityToolTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.source = json.loads(SOURCE_REPORT_PATH.read_text(encoding="utf-8"))
        cls.source_raw = json.loads(SOURCE_REPORT_PATH.read_text(encoding="utf-8"))
        cls.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        cls.corpus = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))
        cls.report = T.build_report(cls.source, cls.tasks, cls.corpus)

    def test_equivalence_bytes_and_get_vs_context_decomposition(self):
        r = self.report
        self.assertEqual(r["schema"], T.REPORT_SCHEMA)
        self.assertEqual(r["source"]["workflow_report_schema"], "openxref-agent-workflow-ab-benchmark-v2")
        self.assertEqual(r["source"]["raw_response_bodies_count"], 12)
        self.assertTrue(r["source"]["raw_source_report_unmodified_by_tool"])
        self.assertTrue(r["equivalence"]["all_equal"])
        self.assertEqual(r["equivalence"]["checked_unique_pairs"], 6)
        for pair in r["equivalence"]["context_item_data_vs_get"]:
            self.assertTrue(pair["equal_bytes"])
            self.assertTrue(pair["equal_sha256"])
            self.assertEqual(pair["item_data_bytes"], pair["get_body_bytes"])
            self.assertEqual(pair["item_data_sha256"], pair["get_body_sha256"])
        by_task = r["byte_decomposition"]["tasks"]
        t1 = by_task["search_select_file_xref"]["workflow"]
        self.assertEqual(t1["plain_get"], {"request_body_bytes": 0, "response_body_bytes": 3925, "total_body_bytes": 3925})
        self.assertEqual(t1["existing_context"]["request_body_bytes"], 196)
        self.assertEqual(t1["existing_context"]["response_body_bytes"], 4578)
        self.assertEqual(t1["existing_context"]["total_body_bytes"], 4774)
        self.assertEqual(t1["existing_context"]["data_bytes_total"], 1942)
        self.assertEqual(t1["existing_context"]["item_wrapper_and_framing_bytes_total"], 97)
        self.assertEqual(t1["existing_context"]["work_serialized_bytes_total"], 374)
        self.assertEqual(t1["existing_context"]["envelope_other_bytes_total"], 182)
        self.assertEqual(t1["existing_context"]["work_removal_delta_bytes_total"], 375)
        self.assertEqual(t1["existing_context"]["response_bytes_delta_vs_get"], 653)
        self.assertEqual(t1["existing_context"]["total_body_bytes_delta_vs_get"], 849)
        self.assertEqual(t1["existing_context"]["response_bytes_delta_after_work_removal_vs_get"], 278)
        self.assertEqual(t1["existing_context"]["total_body_bytes_delta_after_work_removal_vs_get"], 474)
        self.assertFalse(t1["existing_context"]["work_removal_alone_offsets_response_delta"])
        self.assertFalse(t1["existing_context"]["work_removal_alone_offsets_total_body_delta"])
        t2 = by_task["prefix_location_file_refs_exact_pages"]["workflow"]
        self.assertEqual(t2["plain_get"]["response_body_bytes"], 3599)
        self.assertEqual(t2["existing_context"]["request_body_bytes"], 865)
        self.assertEqual(t2["existing_context"]["response_body_bytes"], 5477)
        self.assertEqual(t2["existing_context"]["total_body_bytes"], 6342)
        self.assertEqual(t2["existing_context"]["work_removal_delta_bytes_total"], 1122)
        self.assertEqual(t2["existing_context"]["response_bytes_delta_vs_get"], 1878)
        self.assertEqual(t2["existing_context"]["total_body_bytes_delta_vs_get"], 2743)
        self.assertEqual(t2["existing_context"]["response_bytes_delta_after_work_removal_vs_get"], 756)
        self.assertEqual(t2["existing_context"]["total_body_bytes_delta_after_work_removal_vs_get"], 1621)
        self.assertFalse(t2["existing_context"]["work_removal_alone_offsets_response_delta"])
        self.assertFalse(t2["existing_context"]["work_removal_alone_offsets_total_body_delta"])

    def test_candidate_three_arm_bytes_request_counting_and_evidence_checks(self):
        r = self.report
        by_task = r["byte_decomposition"]["tasks"]
        for task_id in ("search_select_file_xref", "prefix_location_file_refs_exact_pages"):
            wf = by_task[task_id]["workflow"]
            for mode in T.MODES:
                cand = by_task[task_id]["candidates"][mode]
                self.assertGreater(cand["request_body_bytes"], wf["existing_context"]["request_body_bytes"],
                                   "projection request field bytes must be counted")
                self.assertEqual(cand["total_body_bytes"], cand["request_body_bytes"] + cand["response_body_bytes"])
                self.assertEqual(cand["response_body_bytes_delta_vs_get"],
                                 cand["response_body_bytes"] - wf["plain_get"]["response_body_bytes"])
                self.assertEqual(cand["total_body_bytes_delta_vs_get"],
                                 cand["total_body_bytes"] - wf["plain_get"]["total_body_bytes"])
                self.assertEqual(cand["total_body_bytes_delta_vs_context"],
                                 cand["total_body_bytes"] - wf["existing_context"]["total_body_bytes"])
                for batch in cand["context_batches"]:
                    self.assertEqual(batch["projected_request_bytes"] - batch["original_request_bytes"],
                                     len(("," + json.dumps("projection") + ":" + json.dumps(mode)).encode("utf-8")))
                    self.assertNotEqual(batch["projected_response_sha256"], batch["original_response_sha256"])
                    original_body = json.loads(self.source_raw["raw_response_bodies"][batch["original_response_sha256"]]["body"])
                    projected_body = T.project_context_body(mode, original_body, r["source"]["pin_a"])
                    self.assertEqual(batch["projected_response_bytes"], len(T.canonical_json_bytes(projected_body)))
                ev = cand["evidence_equivalence"]
                for key in ("safe_reconstruction_equal", "envelope_work_and_limits_preserved",
                            "items_wrappers_and_errors_preserved", "provenance_confidence_origins_preserved",
                            "refs_cursor_and_continuation_preserved", "task_oracle_evidence_preserved",
                            "candidate_derivation_without_oracle", "all_checks_passed"):
                    self.assertIs(ev[key], True, (task_id, mode, key))
        # Conclusion is honest: no claim of token/latency savings; recommendation derived from totals.
        c = r["conclusion"]
        self.assertIs(c["tokenization_measured"], False)
        self.assertIs(c["latency_measured"], False)
        self.assertIs(c["bytes_are_proxy_only"], True)
        self.assertIs(c["no_token_savings_claim"], True)
        self.assertIs(c["no_latency_claim"], True)
        self.assertIn(c["recommendation"], {"do_not_implement", "propose_minimal_slice"})
        expected_any_get = any(cands[mode]["total_body_bytes"] < by_task[tid]["workflow"]["plain_get"]["total_body_bytes"]
                               for tid in by_task for mode in T.MODES
                               for cands in [by_task[tid]["candidates"]])
        expected_any_ctx = any(by_task[tid]["candidates"][mode]["total_body_bytes"] <
                               by_task[tid]["workflow"]["existing_context"]["total_body_bytes"]
                               for tid in by_task for mode in T.MODES)
        self.assertIs(c["any_candidate_beats_plain_get_total_body_bytes"], expected_any_get)
        self.assertIs(c["any_candidate_beats_existing_context_total_body_bytes"], expected_any_ctx)
        self.assertIn("proxy", c["basis"].lower())

    def test_source_report_content_is_not_modified_and_cli_writes_new_report(self):
        before = SOURCE_REPORT_PATH.read_bytes()
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "projection.json"
            result = subprocess.run([sys.executable, str(TOOL_PATH), "--source-report", str(SOURCE_REPORT_PATH),
                                     "--tasks", str(TASKS_PATH), "--corpus-manifest", str(CORPUS_MANIFEST_PATH),
                                     "--out", str(out)], capture_output=True, text=True, timeout=120)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertTrue(out.is_file())
            payload = json.loads(out.read_text(encoding="utf-8"))
            self.assertTrue(payload["ok"])
            self.assertEqual(payload["schema"], T.REPORT_SCHEMA)
            self.assertEqual(SOURCE_REPORT_PATH.read_bytes(), before)
            # Existing output refused without overwrite.
            first = out.read_text(encoding="utf-8")
            again = subprocess.run([sys.executable, str(TOOL_PATH), "--source-report", str(SOURCE_REPORT_PATH),
                                    "--tasks", str(TASKS_PATH), "--corpus-manifest", str(CORPUS_MANIFEST_PATH),
                                    "--out", str(out)], capture_output=True, text=True, timeout=60)
            self.assertNotEqual(again.returncode, 0)
            self.assertEqual(out.read_text(encoding="utf-8"), first)


class ProjectionReportVerifierPositiveTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report = json.loads(REPORT_PATH.read_text(encoding="utf-8"))
        cls.source = json.loads(SOURCE_REPORT_PATH.read_text(encoding="utf-8"))
        cls.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        cls.corpus = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))

    def test_real_report_passes_verifier_and_keeps_276_compat(self):
        result = V.verify_report(self.report, self.source, self.tasks, self.corpus)
        self.assertEqual(result["schema"], V.VERIFY_SCHEMA)
        self.assertTrue(result["ok"])
        self.assertEqual(result["status"], "success")
        self.assertEqual(result["projection_mode_count"], 2)
        self.assertEqual(result["raw_response_bodies_count"], 12)
        self.assertTrue(result["source_report_verified"])
        # Existing #276 v2 verifier still accepts its unchanged source report; historical #160 still works.
        s276 = V276.verify_report(self.source, self.tasks, self.corpus)
        self.assertTrue(s276["ok"])
        self.assertEqual(s276["checked_repeats"], 80)
        legacy_report = json.loads(LEGACY_REPORT_PATH.read_text(encoding="utf-8"))
        legacy_tasks = json.loads(LEGACY_TASKS_PATH.read_text(encoding="utf-8"))
        self.assertTrue(V160.verify_report(legacy_report, legacy_tasks, self.corpus)["ok"])
        self.assertTrue(V.verify_report(self.report, self.source, self.tasks, self.corpus)["ok"])

    def test_report_has_no_private_paths_or_token_claims(self):
        text = json.dumps(self.report, ensure_ascii=False)
        forbidden_patterns = [
            "C:" + "\\" + "Us" + "ers",
            "/ho" + "me/" + "run" + "ner",
            "/mnt/" + "c/Us" + "ers",
            "App" + "Data" + "\\" + "Lo" + "cal",
        ]
        for pattern in forbidden_patterns:
            self.assertNotIn(pattern, text)
        self.assertIs(self.report["conclusion"]["tokenization_measured"], False)
        self.assertTrue(self.report["limitations"])

    def test_verifier_cli_real_report_and_errors(self):
        ok = subprocess.run([sys.executable, str(VERIFIER_PATH), "--report", str(REPORT_PATH)],
                            capture_output=True, text=True, timeout=120)
        self.assertEqual(ok.returncode, 0, ok.stderr)
        payload = json.loads(ok.stdout)
        self.assertTrue(payload["ok"])
        with tempfile.TemporaryDirectory() as tmp:
            missing = subprocess.run([sys.executable, str(VERIFIER_PATH), "--report", str(Path(tmp) / "absent.json")],
                                     capture_output=True, text=True, timeout=60)
            self.assertNotEqual(missing.returncode, 0)
            self.assertEqual(json.loads(missing.stdout)["error"]["code"], "input_error")


class ProjectionReportVerifierNegativeControlTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.report = json.loads(REPORT_PATH.read_text(encoding="utf-8"))
        cls.source = json.loads(SOURCE_REPORT_PATH.read_text(encoding="utf-8"))
        cls.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        cls.corpus = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))

    def mutate_and_expect(self, mutate, expected_code=None):
        report = copy.deepcopy(self.report)
        mutate(report)
        with self.assertRaises(V.VerifyError) as ctx:
            V.verify_report(report, self.source, self.tasks, self.corpus)
        if expected_code is not None:
            self.assertEqual(ctx.exception.code, expected_code, ctx.exception.message)
        return ctx.exception

    def test_wrong_source_hash_raw_body_hash_and_pin_rejected(self):
        self.mutate_and_expect(lambda r: r["source"].__setitem__("workflow_report_canonical_sha256", "0" * 64), "source_hash_mismatch")
        self.mutate_and_expect(lambda r: r["source"].__setitem__("raw_response_body_hashes", {}), "raw_body_hash_mismatch")
        sha = next(iter(self.source["raw_response_bodies"]))
        self.mutate_and_expect(lambda r: r["source"]["raw_response_body_hashes"].__setitem__(sha, "0" * 64), "raw_body_hash_mismatch")
        self.mutate_and_expect(lambda r: r["source"].__setitem__("pin_a", "gen-wrong-pin"), "pin_mismatch")

        # Tamper raw body content in a cloned source report while updating report canonical hash but keeping old key.
        tampered_source = copy.deepcopy(self.source)
        raw_entry = tampered_source["raw_response_bodies"][sha]
        raw_entry["body"] = raw_entry["body"].replace("{", "{ ", 1)
        report = copy.deepcopy(self.report)
        report["source"]["workflow_report_canonical_sha256"] = T.sha256_json(tampered_source)
        with self.assertRaises(V.VerifyError) as ctx:
            V.verify_report(report, tampered_source, self.tasks, self.corpus)
        self.assertEqual(ctx.exception.code, "raw_body_hash_mismatch")

        # Mutated source workflow report rejected by source validation/hash.
        altered_source = copy.deepcopy(self.source)
        altered_source["tasks"].pop()
        with self.assertRaises(V.VerifyError):
            V.verify_report(copy.deepcopy(self.report), altered_source, self.tasks, self.corpus)

    def test_wrong_projection_hash_inequivalent_trim_and_missing_continuation_rejected(self):
        tid = "prefix_location_file_refs_exact_pages"

        def projected_hash_forged(r):
            r["byte_decomposition"]["tasks"][tid]["candidates"]["compact_evidence_v1"]["context_batches"][0]["projected_response_sha256"] = "0" * 64
        self.mutate_and_expect(projected_hash_forged)

        def trim_refs_cursor_body(r):
            batch = r["byte_decomposition"]["tasks"][tid]["candidates"]["compact_evidence_v1"]["context_batches"][1]
            orig_sha = batch["original_response_sha256"]
            body = json.loads(self.source["raw_response_bodies"][orig_sha]["body"])
            body["items"][1]["data"]["next_cursor"] = None
            raw = T.canonical_json_bytes(body)
            batch["projected_response_sha256"] = T.sha256_bytes(raw)
            batch["projected_response_bytes"] = len(raw)
            batch["response_delta_vs_original_context"] = len(raw) - batch["original_response_bytes"]
        self.mutate_and_expect(trim_refs_cursor_body, "projection_mismatch")

        def trim_required_evidence(r):
            tid1 = "search_select_file_xref"
            batch = r["byte_decomposition"]["tasks"][tid1]["candidates"]["fields_v1"]["context_batches"][0]
            body = json.loads(self.source["raw_response_bodies"][batch["original_response_sha256"]]["body"])
            body["items"][0]["data"]["lines"] = body["items"][0]["data"]["lines"][:1]
            raw = T.canonical_json_bytes(body)
            batch["projected_response_sha256"] = T.sha256_bytes(raw)
            batch["projected_response_bytes"] = len(raw)
        self.mutate_and_expect(trim_required_evidence, "projection_mismatch")

        def mark_evidence_check_false(r):
            c = r["byte_decomposition"]["tasks"][tid]["candidates"]["fields_v1"]
            c["evidence_equivalence"]["refs_cursor_and_continuation_preserved"] = False
        self.mutate_and_expect(mark_evidence_check_false)

        def mark_provenance_false(r):
            c = r["byte_decomposition"]["tasks"][tid]["candidates"]["compact_evidence_v1"]
            c["evidence_equivalence"]["provenance_confidence_origins_preserved"] = False
        self.mutate_and_expect(mark_provenance_false)

        def mark_partial_budget_false(r):
            c = r["byte_decomposition"]["tasks"][tid]["candidates"]["fields_v1"]
            c["evidence_equivalence"]["envelope_work_and_limits_preserved"] = False
        self.mutate_and_expect(mark_partial_budget_false)

        def remove_continuation_check_field(r):
            c = r["byte_decomposition"]["tasks"][tid]["candidates"]["fields_v1"]
            c["evidence_equivalence"].pop("refs_cursor_and_continuation_preserved", None)
        self.mutate_and_expect(remove_continuation_check_field, "evidence_mismatch")

    def test_fabricated_token_savings_and_private_path_rejected(self):
        def token_field(r):
            r["conclusion"]["token_savings_pct"] = 80.0
        self.mutate_and_expect(token_field, "token_claim_rejected")

        def token_flag_true(r):
            r["conclusion"]["tokenization_measured"] = True
        self.mutate_and_expect(token_flag_true, "token_claim_rejected")

        def token_limitation(r):
            r["limitations"].append("Projection proves 60% LLM token savings.")
        self.mutate_and_expect(token_limitation, "token_claim_rejected")

        def proxy_false(r):
            r["conclusion"]["bytes_are_proxy_only"] = False
        self.mutate_and_expect(proxy_false, "token_claim_rejected")

        def host_path(r):
            leak = "ran from " + "C:" + "\\" + "Us" + "ers" + "\\" + "alice" + "\\" + "App" + "Data" + "\\" + "Lo" + "cal" + "\\" + "Te" + "mp" + "\\x"
            r["limitations"].append(leak)
        self.mutate_and_expect(host_path, "host_path_rejected")

        def limitation_required_removed(r):
            r["limitations"] = [x.replace("not a token count", "token metric") for x in r["limitations"]]
        self.mutate_and_expect(limitation_required_removed, "schema_error")

    def test_hiding_work_masquerading_and_bad_byte_accounting_rejected(self):
        tid = "search_select_file_xref"

        def work_flag_flipped(r):
            r["byte_decomposition"]["tasks"][tid]["workflow"]["existing_context"]["work_removal_alone_offsets_response_delta"] = True
        self.mutate_and_expect(work_flag_flipped)

        def work_delta_zeroed(r):
            r["byte_decomposition"]["tasks"][tid]["workflow"]["existing_context"]["work_removal_delta_bytes_total"] = 0
        self.mutate_and_expect(work_delta_zeroed)

        def work_removed_projection(r):
            c = r["byte_decomposition"]["tasks"][tid]["candidates"]["fields_v1"]
            batch = c["context_batches"][0]
            body = json.loads(self.source["raw_response_bodies"][batch["original_response_sha256"]]["body"])
            body = {k: v for k, v in body.items() if k != "work"}
            raw = T.canonical_json_bytes(body)
            batch["projected_response_sha256"] = T.sha256_bytes(raw)
            batch["projected_response_bytes"] = len(raw)
        self.mutate_and_expect(work_removed_projection, "projection_mismatch")

        def request_param_not_counted(r):
            c = r["byte_decomposition"]["tasks"][tid]["candidates"]["fields_v1"]
            c["request_body_bytes"] = r["byte_decomposition"]["tasks"][tid]["workflow"]["existing_context"]["request_body_bytes"]
            c["total_body_bytes"] = c["request_body_bytes"] + c["response_body_bytes"]
        self.mutate_and_expect(request_param_not_counted, "request_param_not_counted")

        def total_bytes_forged(r):
            r["byte_decomposition"]["tasks"][tid]["candidates"]["compact_evidence_v1"]["response_body_bytes"] -= 10
        self.mutate_and_expect(total_bytes_forged)

        def aggregate_sum_bad(r):
            r["equivalence"]["context_item_data_vs_get"][0]["item_data_bytes"] += 1
        self.mutate_and_expect(aggregate_sum_bad)

    def test_unauthorized_conclusion_claims_and_nested_unknown_fields_rejected(self):
        def latency_claim(r):
            r["conclusion"]["latency_improvement_pct"] = 99
        self.mutate_and_expect(latency_claim, "unauthorized_claim_rejected")

        def performance_claim(r):
            r["conclusion"]["performance"] = "LLM requires 99% fewer tokens."
        self.mutate_and_expect(performance_claim, "unauthorized_claim_rejected")

        def unknown_nested_batch_field(r):
            tid = "search_select_file_xref"
            r["byte_decomposition"]["tasks"][tid]["candidates"]["fields_v1"]["context_batches"][0]["unknown_nested_claim"] = "unverified"
        self.mutate_and_expect(unknown_nested_batch_field, "report_structure_mismatch")

        def unknown_nested_source_field(r):
            r["source"]["raw_response_body_hashes"]["extra_claim"] = "x"
        self.mutate_and_expect(unknown_nested_source_field)

        def wrong_conclusion_extra_nested(r):
            r["conclusion"]["extra_nested"] = {"claim": True}
        self.mutate_and_expect(wrong_conclusion_extra_nested, "unauthorized_claim_rejected")

    def test_oracle_injection_contract_tamper_and_work_omission_contract_rejected(self):
        tid = "search_select_file_xref"

        def candidate_request_oracle_injected(r):
            c = r["byte_decomposition"]["tasks"][tid]["candidates"]["fields_v1"]
            batch = c["context_batches"][0]
            original_req = None
            for task in self.source["tasks"]:
                if task["id"] == tid:
                    for ex in task["repeats"][0]["arms"]["context"]["exchanges"]:
                        if ex["method"] == "POST":
                            original_req = copy.deepcopy(ex["params"])
            assert original_req is not None
            original_req["items"][0]["start_line"] = 1
            raw = T.canonical_json_bytes(original_req)
            batch["projected_request_sha256"] = T.sha256_bytes(raw)
            batch["projected_request_bytes"] = len(raw)
        self.mutate_and_expect(candidate_request_oracle_injected, "oracle_injection_rejected")

        def contract_omission_tamper(r):
            r["contracts"]["fields_v1"]["explicit_omissions"].append({"path": "work", "reason": "hide diagnostics"})
        self.mutate_and_expect(contract_omission_tamper, "contract_mismatch")

        def contract_line_trim(r):
            r["contracts"]["fields_v1"]["explicit_omissions"].append({"path": "file.lines", "reason": "trim evidence"})
        self.mutate_and_expect(contract_line_trim, "contract_mismatch")

        def conclusion_recommendation_forged(r):
            r["conclusion"]["recommendation"] = "propose_minimal_slice"
            r["conclusion"]["any_candidate_beats_plain_get_total_body_bytes"] = True
        self.mutate_and_expect(conclusion_recommendation_forged)


if __name__ == "__main__":
    unittest.main(verbosity=2)
