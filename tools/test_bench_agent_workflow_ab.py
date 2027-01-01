#!/usr/bin/env python3
"""Unit, synthetic smoke, verifier positive/negative-control tests for #276 agent workflow A/B."""

from __future__ import annotations

import copy
import hashlib
import http.server
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import urllib.parse
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
TASKS_PATH = TOOLS / "agent-workflow-ab.tasks.json"
CORPUS_MANIFEST_PATH = ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"
REPORT_PATH = ROOT / "docs" / "data" / "agent-workflow-ab-linux-v6.12-06ac8ac.results.json"
VERIFIER_PATH = TOOLS / "verify_agent_workflow_ab_report.py"
BENCH_PATH = TOOLS / "bench-agent-workflow-ab.py"
OLD_REPORT_PATH = ROOT / "docs" / "data" / "mcp-real-project-linux-v6.12-8dfdec5.results.json"
OLD_TASKS_PATH = TOOLS / "real-project-mcp-workflow.tasks.json"
OLD_VERIFIER_PATH = TOOLS / "verify_mcp_real_project_report.py"


def _load(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


V = _load("verify_agent_workflow_ab_report", VERIFIER_PATH)
B = _load("bench_agent_workflow_ab", BENCH_PATH)
V_OLD = _load("verify_mcp_real_project_report", OLD_VERIFIER_PATH)


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def encode_exact_cursor(payload: dict) -> str:
    return "refs1:" + json.dumps(payload, ensure_ascii=False, separators=(",", ":"), sort_keys=True).encode("utf-8").hex()


TIMING_EXCLUSION_POLICY = "none; all measured samples are retained and included in task_ms/p50/p95; noisy_scheduling is a comparability flag only"


def recompute_report_derived(report: dict) -> None:
    """Recompute timing/byte/category aggregates after a controlled synthetic report mutation."""
    threshold = report["benchmark"]["timing_policy"]["threshold_ms"]
    overall_noisy = 0
    req_totals = {"http": 0, "context": 0}
    reqb_totals = {"http": 0, "context": 0}
    respb_totals = {"http": 0, "context": 0}
    per_task_arm = {}
    overall_cats = {k: 0 for k in ("correct", "partial", "missing", "extra", "unknown", "failed")}
    overall_ev_total = 0
    overall_ev_matched = 0
    overall_returned = 0
    overall_correct = 0
    for task in report["tasks"]:
        arms_agg = task["aggregate"]["arms"]
        for arm_id in ("http", "context"):
            arm_results = [rep["arms"][arm_id] for rep in task["repeats"]]
            for arm in arm_results:
                noise = round(sum(p["completion_latency_ms"] for p in arm["phases"]) + arm["workflow_overhead_ms"], 3)
                arm["timing_quality"] = {
                    "scheduling_noise_ms": noise,
                    "threshold_ms": threshold,
                    "classification": "noisy_scheduling" if noise > threshold else "normal",
                    "included_in_samples": True,
                    "exclusion_policy": TIMING_EXCLUSION_POLICY,
                }
            samples = [round(float(a["task_ms"]), 3) for a in arm_results]
            tm = arms_agg[arm_id]["task_ms"]
            tm["samples"] = samples
            tm["p50_ms"] = V.p50_value(samples)
            tm["p95_ms"] = V.p95_value(samples)
            tm["min_ms"] = min(samples)
            tm["max_ms"] = max(samples)
            req_b = [a["request_body_bytes"] for a in arm_results]
            resp_b = [a["response_body_bytes"] for a in arm_results]
            arms_agg[arm_id]["request_count_observed_per_workflow"] = [a["request_count"] for a in arm_results]
            arms_agg[arm_id]["request_body_bytes_per_workflow"] = req_b[0] if len(set(req_b)) == 1 else None
            arms_agg[arm_id]["response_body_bytes_per_workflow"] = resp_b[0] if len(set(resp_b)) == 1 else None
            arms_agg[arm_id]["over_repeats"] = {
                "request_count": sum(a["request_count"] for a in arm_results),
                "request_body_bytes": sum(req_b),
                "response_body_bytes": sum(resp_b),
            }
            noisy_repeats = [i for i, a in enumerate(arm_results) if a["timing_quality"]["classification"] == "noisy_scheduling"]
            normal_samples = len(arm_results) - len(noisy_repeats)
            arms_agg[arm_id]["timing_quality"] = {
                "threshold_ms": threshold,
                "samples_total": len(arm_results),
                "normal_samples": normal_samples,
                "noisy_samples": len(noisy_repeats),
                "noisy_repeats": noisy_repeats,
                "included_in_primary_latency": True,
                "exclusion_policy": TIMING_EXCLUSION_POLICY,
            }
            cats = {k: 0 for k in ("correct", "partial", "missing", "extra", "unknown", "failed")}
            for a in arm_results:
                cats[a["result_category"]] = cats.get(a["result_category"], 0) + 1
                overall_cats[a["result_category"]] += 1
            arms_agg[arm_id]["result_category_counts"] = cats
            ev_t = sum(a.get("evidence_checks_total", 0) for a in arm_results)
            ev_m = sum(a.get("evidence_checks_matched", 0) for a in arm_results)
            ret = sum(a.get("returned_reference_citations", 0) for a in arm_results)
            cor = sum(a.get("correct_reference_citations", 0) for a in arm_results)
            arms_agg[arm_id]["evidence_checks_total"] = ev_t
            arms_agg[arm_id]["evidence_checks_matched"] = ev_m
            arms_agg[arm_id]["returned_reference_citations"] = ret
            arms_agg[arm_id]["correct_reference_citations"] = cor
            overall_ev_total += ev_t
            overall_ev_matched += ev_m
            overall_returned += ret
            overall_correct += cor
            overall_noisy += len(noisy_repeats)
            req_totals[arm_id] += arms_agg[arm_id]["over_repeats"]["request_count"]
            reqb_totals[arm_id] += arms_agg[arm_id]["over_repeats"]["request_body_bytes"]
            respb_totals[arm_id] += arms_agg[arm_id]["over_repeats"]["response_body_bytes"]
        h, c = arms_agg["http"], arms_agg["context"]
        hr, cr = h["response_body_bytes_per_workflow"], c["response_body_bytes_per_workflow"]
        hq, cq = h["request_body_bytes_per_workflow"], c["request_body_bytes_per_workflow"]
        comp = task["aggregate"]["comparison"]
        comp["request_count_delta_context_minus_http"] = c["request_count_per_workflow"] - h["request_count_per_workflow"]
        comp["dependent_phases_equal"] = h["dependent_phases"] == c["dependent_phases"]
        comp["request_body_bytes_delta_context_minus_http"] = (cq - hq) if (cq is not None and hq is not None) else None
        comp["response_body_bytes_delta_context_minus_http"] = (cr - hr) if (cr is not None and hr is not None) else None
        comp["context_returns_fewer_response_bytes"] = (cr < hr) if (cr is not None and hr is not None) else None
        comp["p50_ms_delta_context_minus_http"] = round(c["task_ms"]["p50_ms"] - h["task_ms"]["p50_ms"], 3)
        comp["p95_ms_delta_context_minus_http"] = round(c["task_ms"]["p95_ms"] - h["task_ms"]["p95_ms"], 3)
        comp["context_faster_p50"] = c["task_ms"]["p50_ms"] < h["task_ms"]["p50_ms"]
        comp["context_faster_p95"] = c["task_ms"]["p95_ms"] < h["task_ms"]["p95_ms"]
        per_task_arm[task["id"]] = {
            arm_id: {"p50_ms": arms_agg[arm_id]["task_ms"]["p50_ms"], "p95_ms": arms_agg[arm_id]["task_ms"]["p95_ms"]}
            for arm_id in ("http", "context")
        }
    overall = report["aggregate"]["overall"]
    overall["workflow_request_count_total"] = req_totals
    overall["workflow_request_body_bytes_total"] = reqb_totals
    overall["workflow_response_body_bytes_total"] = respb_totals
    overall["per_task_arm"] = per_task_arm
    overall["result_category_counts"] = overall_cats
    overall["evidence_checks_total"] = overall_ev_total
    overall["evidence_checks_matched"] = overall_ev_matched
    overall["correct_evidence_rate"] = round(overall_ev_matched / overall_ev_total, 6) if overall_ev_total else 0.0
    overall["returned_reference_citations_total"] = overall_returned
    overall["correct_reference_citations_total"] = overall_correct
    overall["correct_reference_citation_rate"] = round(overall_correct / overall_returned, 6) if overall_returned else 0.0
    overall["timing_quality"] = {
        "threshold_ms": threshold,
        "noisy_scheduling_workflows": overall_noisy,
        "included_in_primary_latency": True,
        "exclusion_policy": TIMING_EXCLUSION_POLICY,
    }
    summary = report.get("summary")
    if isinstance(summary, dict):
        summary["result_category_counts"] = dict(overall_cats)
        summary["correct_evidence_rate"] = overall["correct_evidence_rate"]
        summary["correct_reference_citation_rate"] = overall["correct_reference_citation_rate"]


def canonical_json_bytes(payload: dict) -> bytes:
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def finalize_context_body(payload: dict) -> bytes:
    for _ in range(8):
        raw = canonical_json_bytes(payload)
        if payload.get("response_bytes") == len(raw):
            return raw
        payload["response_bytes"] = len(raw)
    return canonical_json_bytes(payload)


def replace_raw_body_everywhere(report: dict, old_sha: str, new_raw: bytes) -> str:
    new_sha = hashlib.sha256(new_raw).hexdigest()
    report["raw_response_bodies"][new_sha] = {"bytes": len(new_raw), "encoding": "utf-8", "body": new_raw.decode("utf-8")}
    for task in report["tasks"]:
        for rep in task["repeats"]:
            for arm in rep["arms"].values():
                replaced = False
                for ex in arm.get("exchanges", []):
                    if ex.get("response_body_sha256") == old_sha:
                        ex["response_body_sha256"] = new_sha
                        ex["response_body_bytes"] = len(new_raw)
                        replaced = True
                if replaced:
                    arm["response_body_bytes"] = sum(x["response_body_bytes"] for x in arm["exchanges"])
    for step in report.get("validation", {}).get("steps", []):
        if step.get("response_body_sha256") == old_sha:
            step["response_body_sha256"] = new_sha
            step["response_body_bytes"] = len(new_raw)
    val = report.get("validation")
    if isinstance(val, dict) and isinstance(val.get("steps"), list):
        val["response_body_bytes"] = sum(s.get("response_body_bytes", 0) for s in val["steps"])
    report["raw_response_bodies"].pop(old_sha, None)
    recompute_report_derived(report)
    return new_sha


def make_legal_partial_context_body(original_body: str) -> bytes:
    payload = json.loads(original_body)
    partial_reason = "context batch limit reached: deadline (used 1, limit 5000)"
    limit = {"kind": "deadline", "limit": 5000, "used": 1}
    error = {"error": "context batch deadline reached before item was processed",
             "code": "batch_deadline_exceeded", "retryable": True, "limit": dict(limit)}
    items = []
    for idx, item in enumerate(payload["items"]):
        items.append({"index": idx, "kind": item["kind"], "ok": False, "error": dict(error)})
    payload["complete"] = False
    payload["partial_reason"] = partial_reason
    payload["limit_status"] = {"hit": True, **limit}
    payload["items"] = items
    work = payload["work"]
    work.update({
        "items_requested": len(items), "items_processed": 0, "successful_items": 0,
        "failed_items": 0, "skipped_items": len(items), "file_items_ok": 0,
        "xref_items_ok": 0, "refs_items_ok": 0, "relationships_items_ok": 0,
        "search_items_ok": 0, "symbol_location_items_ok": 0, "file_bytes_read": 0,
    })
    payload["response_bytes"] = 0
    return finalize_context_body(payload)


class FakeWorkflowServer:
    """Loopback HTTP fake for synthetic adaptive workflow smoke tests (no xref binary)."""

    def __init__(self, pin: str):
        self.pin = pin
        self.requests = []
        self.lock = threading.Lock()
        self.context_batch_override = None
        parent = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt, *args):
                pass

            def _reply(self, status: int, payload: dict):
                body = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)
                self.close_connection = True

            def _record(self, method: str, body: bytes):
                with parent.lock:
                    parent.requests.append({"method": method, "path": self.path, "body": body})

            def do_GET(self):  # noqa: N802
                self._record("GET", b"")
                parsed = urllib.parse.urlsplit(self.path)
                query = {k: v[0] for k, v in urllib.parse.parse_qs(parsed.query, keep_blank_values=True).items()}
                try:
                    status, payload = parent.handle_get(parsed.path, query)
                except Exception as exc:  # pragma: no cover - failure diagnostic
                    status, payload = 500, {"error": str(exc)}
                self._reply(status, payload)

            def do_POST(self):  # noqa: N802
                length = int(self.headers.get("Content-Length", "0") or "0")
                raw = self.rfile.read(length) if length else b""
                self._record("POST", raw)
                try:
                    status, payload = parent.handle_post(self.path, json.loads(raw.decode("utf-8")))
                except Exception as exc:  # pragma: no cover
                    status, payload = 500, {"error": str(exc)}
                self._reply(status, payload)

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.httpd.daemon_threads = True
        self.port = int(self.httpd.server_address[1])
        self.url = f"http://127.0.0.1:{self.port}"
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()

    def stop(self):
        try:
            self.httpd.shutdown()
        finally:
            self.httpd.server_close()
            self.thread.join(timeout=5)

    # ---- synthetic response builders -------------------------------------------------
    def search_body(self):
        return {
            "snapshot_id": self.pin,
            "candidate_files": 2,
            "scanned_files": 2,
            "full_scan": True,
            "truncated": False,
            "complete": True,
            "next_offset": None,
            "hits": [
                {
                    "path": "synthetic/tree.c",
                    "kind": "match",
                    "text": " * detach_tasks() helper comment",
                    "start_line": 90,
                    "end_line": 90,
                    "start_character": 3,
                    "end_character": 15,
                    "start_byte": 900,
                    "end_byte": 912,
                    "highlight_start": 3,
                    "highlight_end": 15,
                },
                {
                    "path": "synthetic/tree.c",
                    "kind": "match",
                    "text": "static int detach_tasks(struct lb_env *env)",
                    "start_line": 100,
                    "end_line": 100,
                    "start_character": 11,
                    "end_character": 23,
                    "start_byte": 1000,
                    "end_byte": 1012,
                    "highlight_start": 11,
                    "highlight_end": 23,
                },
            ],
        }

    def file_body(self, query):
        start = int(query.get("start_line", 0))
        end = int(query.get("end_line", start + 8))
        return {
            "snapshot_id": self.pin,
            "path": query["path"],
            "start_line": start,
            "end_line": end,
            "total_lines": 500,
            "lang": "c",
            "encoding": "utf-8-lossy",
            "lines": [f"synthetic line {i}" for i in range(start, end)],
        }

    def xref_body(self, query):
        path = query["path"]
        line = int(query["line"])
        return {
            "snapshot_id": self.pin,
            "status": "resolved",
            "via_reference": False,
            "candidates_truncated": False,
            "candidate_count": 1,
            "primary_symbol_id": 5,
            "refs_endpoint": "/api/v1/refs",
            "refs_for": 5,
            "targets": [
                {
                    "symbol_id": 5,
                    "name": "detach_tasks",
                    "kind": "function",
                    "scheme": "l1",
                    "role": "definition",
                    "origins": ["l1"],
                    "confidence": "heuristic",
                    "confidence_scope": "current",
                    "via": None,
                    "rank": 0,
                    "definition": {
                        "path": path,
                        "start_line": line,
                        "end_line": line,
                        "start_character": 11,
                        "end_character": 23,
                        "start_byte": 1000,
                        "end_byte": 1012,
                        "role": "definition",
                        "origins": ["l1"],
                        "confidence": "heuristic",
                        "confidence_scope": "current",
                    },
                }
            ],
        }

    def prefix_body(self):
        return {
            "snapshot_id": self.pin,
            "prefix": "sugov_update_single_freq",
            "limit": 20,
            "truncated": False,
            "entries": [
                {
                    "symbol_id": 77,
                    "name": "sugov_update_single_freq",
                    "scheme": "l1",
                    "kind": "function",
                    "lang": "c",
                    "container": None,
                }
            ],
        }

    def location_body(self):
        return {
            "snapshot_id": self.pin,
            "symbol_id": 77,
            "name": "sugov_update_single_freq",
            "scheme": "l1",
            "kind": "function",
            "lang": "c",
            "container": None,
            "status": "located",
            "location": {
                "path": "synthetic/loc.c",
                "line": 7,
                "col": 3,
                "end_line": 7,
                "end_col": 32,
                "start_byte": 40,
                "end_byte": 57,
                "role": "definition",
                "location_id": 9,
            },
        }

    def cursor(self):
        return encode_exact_cursor(
            {
                "v": 2,
                "snapshot_id": self.pin,
                "symbol_id": 77,
                "origin": None,
                "path": "synthetic/loc.c",
                "start_byte": 100,
                "end_byte": 108,
                "exact_path": "synthetic/loc.c",
            }
        )

    def ref_body(self, query):
        is_page2 = "cursor" in query
        if is_page2 and query["cursor"] != self.cursor():
            return 400, {"error": "invalid cursor"}
        refs = [
            {
                "path": "synthetic/loc.c",
                "start_line": 30 if is_page2 else 20,
                "end_line": 30 if is_page2 else 20,
                "start_character": 2,
                "end_character": 12,
                "start_byte": 200 if is_page2 else 100,
                "end_byte": 210 if is_page2 else 108,
                "kind": "reference" if is_page2 else "call",
                "origins": ["l1"],
                "status": "resolved",
            }
        ]
        body = {
            "snapshot_id": self.pin,
            "requested_symbol_id": 77,
            "exact_path": query["exact_path"],
            "origin": None,
            "limit": int(query.get("limit", 100)),
            "evidence_budget_reached": False,
            "evidence_complete": True,
            "partial_reason": None,
            "complete": bool(is_page2),
            "terminal": bool(is_page2),
            "next_cursor": None if is_page2 else self.cursor(),
            "response_bytes": 500,
            "work": {"posting_rows": 1, "ref_rows": 1, "target_rows": 1, "evidence_rows": 1, "sqlite_vm_steps": 1},
            "references": refs,
        }
        return 200, body

    def context_body(self, body):
        items = body["items"]
        out_items = []
        for idx, item in enumerate(items):
            kind = item["kind"]
            if kind == "file":
                data = self.file_body({k: str(item[k]) for k in ("path", "start_line", "end_line")})
            elif kind == "xref":
                data = self.xref_body({"path": item["path"], "line": str(item["line"])})
            elif kind == "symbol_location":
                data = self.location_body()
            elif kind == "refs":
                query = {
                    "exact_path": item["exact_path"],
                    "symbol_id": str(item["symbol_id"]),
                    "limit": str(item["limit"]),
                }
                if "cursor" in item:
                    query["cursor"] = item["cursor"]
                status, data = self.ref_body(query)
                if status != 200:
                    out_items.append({"index": idx, "kind": kind, "ok": False, "error": data})
                    continue
            else:
                raise AssertionError(f"unexpected context kind {kind}")
            out_items.append({"index": idx, "kind": kind, "ok": True, "data": data})
        payload = {
            "schema_version": 1,
            "snapshot_id": self.pin,
            "complete": True,
            "limit_status": {"hit": False, "kind": None, "limit": None, "used": None},
            "partial_reason": None,
            "response_bytes": 0,
            "items": out_items,
            "work": {
                "budget": {"deadline_ms": 5000, "items": 16, "request_bytes": 262144, "response_bytes": 2097152, "work_file_bytes": 8388608},
                "failed_items": 0,
                "file_bytes_read": 0,
                "file_items_ok": sum(1 for x in items if x["kind"] == "file"),
                "items_processed": len(items),
                "items_requested": len(items),
                "refs_items_ok": sum(1 for x in items if x["kind"] == "refs"),
                "relationships_items_ok": 0,
                "search_items_ok": 0,
                "skipped_items": 0,
                "successful_items": len(items),
                "symbol_location_items_ok": sum(1 for x in items if x["kind"] == "symbol_location"),
                "xref_items_ok": sum(1 for x in items if x["kind"] == "xref"),
            },
        }
        if self.context_batch_override == "partial_deadline":
            limit = {"kind": "deadline", "limit": 5000, "used": 1}
            err = {"error": "context batch deadline reached before item was processed",
                   "code": "batch_deadline_exceeded", "retryable": True, "limit": dict(limit)}
            payload["complete"] = False
            payload["partial_reason"] = "context batch limit reached: deadline (used 1, limit 5000)"
            payload["limit_status"] = {"hit": True, **limit}
            payload["items"] = [{"index": i, "kind": it["kind"], "ok": False, "error": dict(err)}
                                for i, it in enumerate(payload["items"])]
            payload["work"].update({
                "items_processed": 0, "successful_items": 0, "failed_items": 0,
                "skipped_items": len(payload["items"]), "file_items_ok": 0, "xref_items_ok": 0,
                "refs_items_ok": 0, "relationships_items_ok": 0, "search_items_ok": 0,
                "symbol_location_items_ok": 0, "file_bytes_read": 0,
            })
        elif self.context_batch_override == "invalid_complete_hit":
            payload["limit_status"] = {"hit": True, "kind": "deadline", "limit": 5000, "used": 1}
        elif self.context_batch_override == "invalid_index":
            payload["items"][0]["index"] = 1
        return json.loads(finalize_context_body(payload).decode("utf-8"))

    def handle_get(self, path, query):
        if query.get("snapshot_id") != self.pin:
            return 409, {"error": "snapshot mismatch", "code": "snapshot_mismatch", "retryable": False}
        if path == "/api/v1/search":
            return 200, self.search_body()
        if path == "/api/v1/file":
            return 200, self.file_body(query)
        if path == "/api/v1/xref":
            import time as _time

            _time.sleep(0.06)
            return 200, self.xref_body(query)
        if path == "/api/v1/symbols/name-prefix":
            return 200, self.prefix_body()
        if path == "/api/v1/symbols/location":
            return 200, self.location_body()
        if path == "/api/v1/refs":
            return self.ref_body(query)
        return 404, {"error": "not found", "code": "not_found", "retryable": False}

    def handle_post(self, path, body):
        if path != "/api/v1/context":
            return 404, {"error": "not found", "code": "not_found", "retryable": False}
        if body.get("snapshot_id") != self.pin:
            return 409, {"error": "snapshot mismatch", "code": "snapshot_mismatch", "retryable": False}
        return 200, self.context_body(body)


class TaskManifestTest(unittest.TestCase):
    def setUp(self):
        self.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        self.corpus = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))

    def test_manifest_matches_pinned_public_corpus(self):
        V.validate_manifest(self.tasks, self.corpus)
        self.assertEqual(self.tasks["schema"], "openxref-agent-workflow-ab-tasks-v1")
        self.assertEqual([t["id"] for t in self.tasks["tasks"]], V.TASK_IDS)
        self.assertEqual(self.tasks["corpus"]["commit"], "adc218676eef25575469234709c2d87185ca223a")
        self.assertEqual(self.tasks["corpus"]["slice_paths"], [e["path"] for e in self.corpus["corpus"]["files"]])
        self.assertEqual(self.tasks["corpus"]["digest_sha256"], self.corpus["corpus"]["digest_sha256"])
        self.assertEqual(self.tasks["corpus"]["generation_b_extra_file"]["path"], "kernel/sched/rt.c")

    def test_frozen_workflow_equivalence_and_counts(self):
        by_id = {t["id"]: t for t in self.tasks["tasks"]}
        t1 = by_id["search_select_file_xref"]["workflow"]
        self.assertEqual(t1["params"]["query"], {"q": "detach_tasks", "limit": 100})
        self.assertEqual({k: t1["params"]["window_policy"][k] for k in ("start_offset", "end_offset")}, {"start_offset": -4, "end_offset": 8})
        arms1 = t1["arms"]
        self.assertEqual(set(arms1), {"http", "context"})
        self.assertEqual((arms1["http"]["requests"], arms1["http"]["dependent_phases"]), (3, 2))
        self.assertEqual((arms1["context"]["requests"], arms1["context"]["dependent_phases"]), (2, 2))
        self.assertTrue(arms1["http"]["phases"][1]["parallel"])
        self.assertEqual([r["step"] for r in arms1["http"]["phases"][1]["requests"]], ["file", "xref"])
        self.assertEqual(len(arms1["context"]["phases"][1]["requests"]), 1)
        self.assertEqual(arms1["context"]["phases"][1]["requests"][0]["method"], "POST")
        self.assertEqual(arms1["context"]["phases"][1]["requests"][0]["route"], "/api/v1/context")

        t2 = by_id["prefix_location_file_refs_exact_pages"]["workflow"]
        self.assertEqual(t2["params"]["prefix"], {"prefix": "sugov_update_single_freq", "limit": 20})
        self.assertEqual({k: t2["params"]["window_policy"][k] for k in ("start_offset", "end_offset")}, {"start_offset": -2, "end_offset": 6})
        self.assertEqual(t2["params"]["refs"]["limit"], 1)
        self.assertEqual(t2["params"]["refs"]["pages"], 2)
        self.assertEqual(t2["params"]["refs"]["exact_path_from"], "location.path")
        self.assertNotIn("exact_path", t2["params"]["refs"], "workflow config must not carry oracle coordinates/path")
        arms2 = t2["arms"]
        self.assertEqual((arms2["http"]["requests"], arms2["http"]["dependent_phases"]), (5, 4))
        self.assertEqual((arms2["context"]["requests"], arms2["context"]["dependent_phases"]), (4, 4))
        http_steps = [(p["phase"], [r["step"] for r in p["requests"]]) for p in arms2["http"]["phases"]]
        ctx_steps = [(p["phase"], [r["step"] for r in p["requests"]]) for p in arms2["context"]["phases"]]
        self.assertEqual(http_steps, [(1, ["prefix"]), (2, ["location"]), (3, ["file", "refs_page1"]), (4, ["refs_page2"])])
        self.assertEqual(ctx_steps, [(1, ["prefix"]), (2, ["context_symbol_location"]), (3, ["context_file_refs_page1"]), (4, ["context_refs_page2"])])

    def test_oracle_is_raw_blob_and_manifest_golden_independent(self):
        by_id = {t["id"]: t for t in self.tasks["tasks"]}
        t1 = by_id["search_select_file_xref"]["oracle"]
        golden = {g["id"]: g for g in self.corpus["golden"]}
        g = golden["migration.detach_tasks.def"]
        sel = t1["selected_candidate"]
        self.assertEqual((sel["path"], sel["line0"], sel["start_character"], sel["end_character"], sel["start_byte"], sel["end_byte"]),
                         (g["path"], g["line0"], g["start_character"], g["end_character"], g["start_byte"], g["end_byte"]))
        self.assertEqual(t1["selected_candidate"]["text"][sel["start_character"]:sel["end_character"]], "detach_tasks")
        self.assertEqual(sha256_text(t1["selected_candidate"]["text"]), t1["selected_candidate"]["line_sha256"])
        self.assertEqual(hashlib.sha256(json.dumps(t1["search"]["hits"], ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode()).hexdigest(), t1["search"]["hits_sha256"])
        self.assertEqual(t1["file_window"]["lines"][sel["line0"] - t1["file_window"]["requested_start_line"]], sel["line_text"])

        t2 = by_id["prefix_location_file_refs_exact_pages"]["oracle"]
        gl = golden["schedutil.sugov_update_single_freq.def"]
        loc = t2["location"]
        u = loc["utf16"]
        self.assertEqual((loc["path"], u["line0"], u["line1"], u["start_character"], u["end_character"], loc["start_byte"], loc["end_byte"]),
                         (gl["path"], gl["line0"], gl["line0"] + 1, gl["start_character"], gl["end_character"], gl["start_byte"], gl["end_byte"]))
        self.assertEqual(t2["file_window"]["lines"][u["line0"] - t2["file_window"]["requested_start_line"]], u["line_text"])
        self.assertEqual(len(t2["refs"]["references"]), 2)
        for ref, gid in zip(t2["refs"]["references"], ["schedutil.sugov_update_single_freq.direct_call", "schedutil.sugov_update_single_freq.function_pointer_assignment"]):
            gg = golden[gid]
            self.assertEqual((ref["path"], ref["line0"], ref["line1"], ref["start_character"], ref["end_character"], ref["start_byte"], ref["end_byte"]),
                             (gg["path"], gg["line0"], gg["line0"] + 1, gg["start_character"], gg["end_character"], gg["start_byte"], gg["end_byte"]))
            self.assertEqual(sha256_text(ref["line_text"]), ref["line_sha256"])

    def test_manifest_tamper_rejected(self):
        trials = []
        x = copy.deepcopy(self.tasks)
        next(t for t in x["tasks"] if t["id"] == "search_select_file_xref")["oracle"]["search"]["hits"][0]["text"] = "fake"
        trials.append(("truth_mismatch", x))
        x = copy.deepcopy(self.tasks)
        next(t for t in x["tasks"] if t["id"] == "search_select_file_xref")["oracle"]["xref_point"]["expected_target"]["start_byte"] += 1
        trials.append(("truth_mismatch", x))
        x = copy.deepcopy(self.tasks)
        next(t for t in x["tasks"] if t["id"] == "prefix_location_file_refs_exact_pages")["oracle"]["location"]["utf16"]["line_text"] += "x"
        trials.append(("truth_mismatch", x))
        x = copy.deepcopy(self.tasks)
        next(t for t in x["tasks"] if t["id"] == "prefix_location_file_refs_exact_pages")["oracle"]["refs"]["references"][0]["start_byte"] += 1
        trials.append(("truth_mismatch", x))
        x = copy.deepcopy(self.tasks)
        x["corpus"]["digest_sha256"] = "0" * 64
        trials.append(("corpus_mismatch", x))
        for code, doc in trials:
            with self.assertRaises(V.VerifyError) as ctx:
                V.validate_manifest(doc, self.corpus)
            self.assertEqual(ctx.exception.code, code, ctx.exception.message)


class SelectionAndAccountingUnitTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        cls.by_id = {t["id"]: t for t in cls.tasks["tasks"]}

    def test_search_selection_rule_picks_unique_definition(self):
        spec = self.by_id["search_select_file_xref"]["workflow"]["params"]
        oracle = self.by_id["search_select_file_xref"]["oracle"]
        selected = B.select_search_candidate(oracle["search"], spec["selection_rule"])
        self.assertEqual(selected["path"], "kernel/sched/fair.c")
        self.assertEqual(selected["line0"], 9500)
        self.assertEqual(selected["character"], 11)
        self.assertEqual(selected["matched_hit_count"], 1)
        self.assertIn("without selecting from oracle", spec["selection_rule"]["rule_text"].lower())
        bad = copy.deepcopy(oracle["search"])
        bad["hits"] = []
        with self.assertRaises(B.BenchError) as ctx:
            B.select_search_candidate(bad, spec["selection_rule"])
        self.assertIn(ctx.exception.code, {"selection_no_match", "selection_ambiguous"})
        dup = copy.deepcopy(oracle["search"])
        dup["hits"].append(copy.deepcopy(dup["hits"][3]))
        with self.assertRaises(B.BenchError) as ctx2:
            B.select_search_candidate(dup, spec["selection_rule"])
        self.assertEqual(ctx2.exception.code, "selection_ambiguous")
        incomplete = copy.deepcopy(oracle["search"])
        incomplete["truncated"] = True
        with self.assertRaises(B.BenchError) as ctx3:
            B.select_search_candidate(incomplete, spec["selection_rule"])
        self.assertEqual(ctx3.exception.code, "selection_incomplete")

    def test_prefix_selection_requires_unique_exact_identity(self):
        spec = self.by_id["prefix_location_file_refs_exact_pages"]["workflow"]["params"]
        body = {
            "snapshot_id": "gen-x",
            "prefix": "sugov_update_single_freq",
            "limit": 20,
            "truncated": False,
            "entries": [
                {"symbol_id": 12, "name": "sugov_update_single_freq", "scheme": "l1", "kind": "function", "lang": "c", "container": None},
                {"symbol_id": 13, "name": "sugov_update_single_freq_other", "scheme": "l1", "kind": "function", "lang": "c", "container": None},
            ],
        }
        # Non-exact sibling entries are filtered by identity; exact-match uniqueness is what matters.
        selected = B.select_prefix_candidate(body, spec["selection_rule"])
        self.assertEqual(selected["symbol_id"], 12)
        self.assertFalse(selected["auto_selected"])
        dup = copy.deepcopy(body)
        dup["entries"].append(copy.deepcopy(body["entries"][0]))
        with self.assertRaises(B.BenchError) as ctx:
            B.select_prefix_candidate(dup, spec["selection_rule"])
        self.assertEqual(ctx.exception.code, "selection_ambiguous")

    def test_window_policy_half_open(self):
        self.assertEqual(B.derive_file_window(100, {"start_offset": -4, "end_offset": 8}), (96, 108))
        self.assertEqual(B.derive_file_window(390, {"start_offset": -2, "end_offset": 6}), (388, 396))
        self.assertEqual(B.derive_file_window(1, {"start_offset": -4, "end_offset": 8}), (0, 9))

    def test_exact_path_cursor_v2_decode_validation(self):
        payload = {"v": 2, "snapshot_id": "gen-a", "symbol_id": 7, "origin": None, "path": "a.c", "start_byte": 1, "end_byte": 2, "exact_path": "a.c"}
        token = encode_exact_cursor(payload)
        self.assertEqual(B.decode_exact_path_cursor(token, {"snapshot_id": "gen-a", "symbol_id": 7, "exact_path": "a.c"})["v"], 2)
        v1 = "refs1:" + json.dumps({"v": 1, "snapshot_id": "gen-a"}).encode().hex()
        with self.assertRaises(B.BenchError):
            B.decode_exact_path_cursor(v1)
        with self.assertRaises(B.BenchError):
            B.decode_exact_path_cursor(token, {"snapshot_id": "gen-b", "symbol_id": 7, "exact_path": "a.c"})
        with self.assertRaises(B.BenchError):
            B.decode_exact_path_cursor(token, {"snapshot_id": "gen-a", "symbol_id": 7, "exact_path": "b.c"})

    def test_producer_context_batch_validator_accepts_archived_real_complete_batches(self):
        report = json.loads(REPORT_PATH.read_text(encoding="utf-8"))
        pin = report["index"]["pin_a"]
        expected_for_step = {
            "context_file_xref": ["file", "xref"],
            "context_symbol_location": ["symbol_location"],
            "context_file_refs_page1": ["file", "refs"],
            "context_refs_page2": ["refs"],
        }
        checked = set()
        for task in report["tasks"]:
            for rep in task["repeats"]:
                for ex in rep["arms"]["context"]["exchanges"]:
                    step = ex["step"]
                    if step not in expected_for_step:
                        continue
                    sha = ex["response_body_sha256"]
                    if sha in checked:
                        continue
                    raw_entry = report["raw_response_bodies"][sha]
                    raw = raw_entry["body"].encode("utf-8")
                    env = B.validate_context_batch_envelope(json.loads(raw), expected_for_step[step], pin, len(raw))
                    self.assertIs(env["complete"], True)
                    self.assertIsNone(env["partial_reason"])
                    self.assertEqual(env["limit_status"], {"hit": False, "kind": None, "limit": None, "used": None})
                    checked.add(sha)
        self.assertGreaterEqual(len(checked), 4)


class SyntheticAdaptiveWorkflowSmokeTest(unittest.TestCase):
    PIN = "gen-synthetic-276"

    @classmethod
    def setUpClass(cls):
        cls.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        cls.by_id = {t["id"]: t for t in cls.tasks["tasks"]}

    def setUp(self):
        self.server = FakeWorkflowServer(self.PIN)

    def tearDown(self):
        self.server.stop()

    def test_task1_http_adapts_to_phase1_and_runs_phase2_parallel(self):
        spec = self.by_id["search_select_file_xref"]["workflow"]
        transport = B.LoopbackTransport(self.server.url, timeout=5.0)
        result = B.run_workflow("search_select_file_xref", "http", self.PIN, transport, spec)
        self.assertEqual(result["status"], "ok", result.get("error"))
        self.assertEqual(result["selection"]["path"], "synthetic/tree.c")
        self.assertEqual(result["selection"]["line0"], 100)
        self.assertEqual(result["selection"]["character"], 11)
        self.assertEqual(result["derived_requests"]["file"], {"path": "synthetic/tree.c", "start_line": 96, "end_line": 108})
        self.assertEqual(result["derived_requests"]["xref"], {"path": "synthetic/tree.c", "line": 100, "character": 11})
        self.assertEqual(result["request_count"], 3)
        self.assertEqual(len(result["phases"]), 2)
        self.assertEqual([ex["step"] for ex in result["exchanges"]], ["search", "file", "xref"])
        self.assertEqual(result["exchanges"][0]["phase"], 1)
        self.assertEqual(result["exchanges"][1]["phase"], 2)
        self.assertEqual(result["exchanges"][2]["phase"], 2)
        self.assertEqual(result["exchanges"][1]["depends_on"], ["search"])
        self.assertEqual(result["exchanges"][2]["depends_on"], ["search"])
        phase2 = result["phases"][1]
        self.assertTrue(phase2["parallel"])
        self.assertEqual(phase2["request_count"], 2)
        ex_file, ex_xref = result["exchanges"][1], result["exchanges"][2]
        self.assertGreater(min(ex_file["ended_ms"], ex_xref["ended_ms"]), max(ex_file["started_ms"], ex_xref["started_ms"]),
                           "phase-2 GETs must overlap (parallel), not serialized")
        self.assertEqual(result["observed"]["file"]["path"], "synthetic/tree.c")
        self.assertEqual(result["observed"]["file"]["lines"], [f"synthetic line {i}" for i in range(96, 108)])
        self.assertEqual(result["observed"]["xref"]["targets"][0]["definition"]["start_line"], 100)
        # Requests really used the adaptive synthetic coordinates, not Linux oracle values.
        file_query = urllib.parse.parse_qs(urllib.parse.urlsplit(result["exchanges"][1]["path"]).query)
        self.assertEqual(file_query["path"], ["synthetic/tree.c"])
        self.assertEqual(file_query["start_line"], ["96"])
        self.assertEqual(file_query["end_line"], ["108"])

    def test_task1_context_adapts_and_merges_into_one_post(self):
        spec = self.by_id["search_select_file_xref"]["workflow"]
        transport = B.LoopbackTransport(self.server.url, timeout=5.0)
        result = B.run_workflow("search_select_file_xref", "context", self.PIN, transport, spec)
        self.assertEqual(result["status"], "ok", result.get("error"))
        self.assertEqual(result["request_count"], 2)
        self.assertEqual(len(result["phases"]), 2)
        self.assertEqual([(ex["phase"], ex["step"], ex["method"]) for ex in result["exchanges"]],
                         [(1, "search", "GET"), (2, "context_file_xref", "POST")])
        post_eq = result["exchanges"][1]
        self.assertEqual(post_eq["path"], "/api/v1/context")
        body = post_eq["params"]
        self.assertEqual(body["snapshot_id"], self.PIN)
        self.assertEqual(body["items"], [
            {"kind": "file", "path": "synthetic/tree.c", "start_line": 96, "end_line": 108},
            {"kind": "xref", "path": "synthetic/tree.c", "line": 100, "character": 11},
        ])
        self.assertGreater(post_eq["request_body_bytes"], 0)
        self.assertEqual(result["observed"]["file"]["path"], "synthetic/tree.c")
        self.assertEqual(result["observed"]["xref"]["status"], "resolved")

    def test_task2_both_arms_adapt_location_and_count_two_exact_cursor_pages(self):
        spec = self.by_id["prefix_location_file_refs_exact_pages"]["workflow"]
        transport = B.LoopbackTransport(self.server.url, timeout=5.0)
        http = B.run_workflow("prefix_location_file_refs_exact_pages", "http", self.PIN, transport, spec)
        self.assertEqual(http["status"], "ok", http.get("error"))
        self.assertEqual(http["request_count"], 5)
        self.assertEqual(len(http["phases"]), 4)
        self.assertEqual(http["selection"]["symbol_id"], 77)
        self.assertEqual(http["observed"]["location"]["location"]["path"], "synthetic/loc.c")

        self.assertEqual([(ex["phase"], ex["step"], ex["method"]) for ex in http["exchanges"]], [
            (1, "prefix", "GET"), (2, "location", "GET"), (3, "file", "GET"), (3, "refs_page1", "GET"), (4, "refs_page2", "GET")
        ])
        self.assertEqual(http["derived_requests"]["file"], {"path": "synthetic/loc.c", "start_line": 4, "end_line": 12})
        pages = http["observed"]["refs"]["pages"]
        self.assertEqual(len(pages), 2)
        self.assertTrue(pages[0]["next_cursor"].startswith("refs1:"))
        self.assertEqual(pages[0]["next_cursor_version"], 2)
        self.assertEqual(pages[0]["next_cursor_payload"]["exact_path"], "synthetic/loc.c")
        self.assertIsNone(pages[1]["next_cursor"])
        page2_query = urllib.parse.parse_qs(urllib.parse.urlsplit(http["exchanges"][4]["path"]).query)
        self.assertEqual(page2_query["cursor"], [pages[0]["next_cursor"]])
        self.assertEqual(page2_query["exact_path"], ["synthetic/loc.c"])
        self.assertEqual(len(http["observed"]["refs"]["pages"][0]["references"]), 1)
        self.assertEqual(len(http["observed"]["refs"]["pages"][1]["references"]), 1)
        self.assertNotEqual(http["observed"]["refs"]["pages"][0]["references"], http["observed"]["refs"]["pages"][1]["references"])

        context = B.run_workflow("prefix_location_file_refs_exact_pages", "context", self.PIN, transport, spec)
        self.assertEqual(context["status"], "ok", context.get("error"))
        self.assertEqual(context["request_count"], 4)
        self.assertEqual(len(context["phases"]), 4)
        self.assertEqual([(ex["phase"], ex["step"], ex["method"]) for ex in context["exchanges"]], [
            (1, "prefix", "GET"),
            (2, "context_symbol_location", "POST"),
            (3, "context_file_refs_page1", "POST"),
            (4, "context_refs_page2", "POST"),
        ])
        body3 = context["exchanges"][2]["params"]
        self.assertEqual(body3["items"], [
            {"kind": "file", "path": "synthetic/loc.c", "start_line": 4, "end_line": 12},
            {"kind": "refs", "symbol_id": 77, "limit": 1, "exact_path": "synthetic/loc.c"},
        ])
        body4 = context["exchanges"][3]["params"]
        ctx_pages = context["observed"]["refs"]["pages"]
        self.assertEqual(body4["items"], [
            {"kind": "refs", "symbol_id": 77, "limit": 1, "exact_path": "synthetic/loc.c", "cursor": ctx_pages[0]["next_cursor"]}
        ])
        self.assertEqual(len(ctx_pages), 2)
        self.assertEqual(ctx_pages[0]["references"], pages[0]["references"])
        self.assertEqual(ctx_pages[1]["references"], pages[1]["references"])
        # Both arms counted exactly the same two pages; no extra hidden requests.
        self.assertEqual(sum(1 for ex in http["exchanges"] if ex["step"].startswith("refs_page")), 2)
        self.assertEqual(sum(1 for ex in context["exchanges"] if ex["step"] in {"context_file_refs_page1", "context_refs_page2"}), 2)

    def test_delayed_phase_thread_completion_is_recorded_as_honest_scheduling_noise(self):
        class DelayedCompletionTransport(B.LoopbackTransport):
            def __init__(self, url, timeout, delay_s):
                super().__init__(url, timeout)
                self.delay_s = delay_s
                self.pre_delay_by_step = {}

            def _snapshot_exchanges(self, result_items):
                for ex in result_items:
                    self.pre_delay_by_step[ex["step"]] = copy.deepcopy(ex)

            def request(self, base, job):
                result = super().request(base, job)
                self._snapshot_exchanges([result[0]])
                time.sleep(self.delay_s)
                return result

            def parallel(self, base, jobs):
                result = super().parallel(base, jobs)
                self._snapshot_exchanges([item[0] for item in result])
                time.sleep(self.delay_s)
                return result

        def expected_timing_quality(arm):
            noise = round(sum(p["completion_latency_ms"] for p in arm["phases"]) + arm["workflow_overhead_ms"], 3)
            threshold = arm["timing_quality"]["threshold_ms"]
            return {
                "scheduling_noise_ms": noise,
                "threshold_ms": threshold,
                "classification": "noisy_scheduling" if noise > threshold else "normal",
                "included_in_samples": True,
                "exclusion_policy": B.TIMING_EXCLUSION_POLICY,
            }

        spec = self.by_id["search_select_file_xref"]["workflow"]
        normal = B.run_workflow("search_select_file_xref", "http", self.PIN,
                                B.LoopbackTransport(self.server.url, timeout=5.0), spec)
        self.assertEqual(normal["status"], "ok")
        # Classification is derived from the observed boundaries, never hard-coded to "normal":
        # a genuinely noisy host may classify the unstressed run noisy_scheduling too.
        self.assertEqual(normal["timing_quality"], expected_timing_quality(normal))
        self.assertTrue(normal["timing_quality"]["included_in_samples"])
        self.assertEqual(normal["workflow_started_ms"], 0.0)
        self.assertEqual(normal["workflow_ended_ms"], normal["task_ms"])
        self.assertEqual(normal["last_phase_completed_ms"], normal["phases"][-1]["completed_ms"])
        self.assertAlmostEqual(normal["task_ms"], normal["last_phase_completed_ms"] + normal["workflow_overhead_ms"], delta=0.02)
        self.assertGreaterEqual(normal["phases"][0]["completed_ms"], normal["phases"][0]["ended_ms"] - 0.002)

        delayed_transport = DelayedCompletionTransport(self.server.url, 5.0, 0.03)
        delayed = B.run_workflow("search_select_file_xref", "http", self.PIN, delayed_transport, spec)
        self.assertEqual(delayed["status"], "ok")
        # The same exchange records are unchanged by the post-response delay: exact pre-delay snapshots
        # (including started_ms/ended_ms/duration_ms) equal the final workflow exchange reports.
        delayed_by_step = {ex["step"]: ex for ex in delayed["exchanges"]}
        self.assertEqual(set(delayed_transport.pre_delay_by_step), set(delayed_by_step))
        for step, snapshot in delayed_transport.pre_delay_by_step.items():
            self.assertEqual(delayed_by_step[step], snapshot, step)
        # Both phases each incur the 30 ms post-response delay in phase completion_latency_ms.
        self.assertEqual(len(delayed["phases"]), 2)
        for phase in delayed["phases"]:
            self.assertGreaterEqual(phase["completion_latency_ms"], 25.0)
            self.assertAlmostEqual(phase["completion_latency_ms"], max(0.0, phase["completed_ms"] - phase["ended_ms"]), delta=0.02)
        # Classification follows the actual completion_latency + overhead boundaries and threshold.
        delayed_expected = expected_timing_quality(delayed)
        self.assertEqual(delayed["timing_quality"], delayed_expected)
        self.assertEqual(delayed_expected["classification"], "noisy_scheduling")
        self.assertGreaterEqual(delayed_expected["scheduling_noise_ms"], 50.0)
        self.assertTrue(delayed["timing_quality"]["included_in_samples"])
        self.assertAlmostEqual(delayed["task_ms"], delayed["last_phase_completed_ms"] + delayed["workflow_overhead_ms"], delta=0.02)

    def test_context_batch_partial_producer_preserves_raw_body_and_classifies_partial(self):
        spec = self.by_id["search_select_file_xref"]["workflow"]
        oracle = self.by_id["search_select_file_xref"]["oracle"]
        transport = B.LoopbackTransport(self.server.url, timeout=5.0)
        self.server.context_batch_override = "partial_deadline"
        result = B.run_workflow("search_select_file_xref", "context", self.PIN, transport, spec)
        self.assertEqual(result["status"], "partial")
        self.assertEqual(result["error"]["code"], "context_batch_partial")
        self.assertEqual(len(result["exchanges"]), 2)
        ex = result["exchanges"][1]
        raw_entry = transport.response_bodies[ex["response_body_sha256"]]
        raw = json.loads(raw_entry["body"])
        self.assertIs(raw["complete"], False)
        self.assertTrue(raw["partial_reason"])
        self.assertEqual(raw["limit_status"]["hit"], True)
        self.assertEqual(raw["limit_status"]["kind"], "deadline")
        self.assertEqual(result["derived_requests"]["file"]["path"], "synthetic/tree.c")
        ev = B.evaluate_arm("search_select_file_xref", result, oracle, self.PIN, spec)
        self.assertEqual(ev["result_category"], "partial")
        self.assertEqual(ev["evidence_checks"], [])
        self.assertEqual(ev["evidence_checks_total"], 0)
        self.assertEqual(ev["correct_reference_citations"], 0)

    def test_context_batch_invalid_envelope_producer_preserves_failure_not_correct(self):
        spec = self.by_id["search_select_file_xref"]["workflow"]
        oracle = self.by_id["search_select_file_xref"]["oracle"]
        for override in ("invalid_complete_hit", "invalid_index"):
            self.server.context_batch_override = override
            transport = B.LoopbackTransport(self.server.url, timeout=5.0)
            result = B.run_workflow("search_select_file_xref", "context", self.PIN, transport, spec)
            self.assertEqual(result["status"], "failed", override)
            self.assertEqual(result["error"]["code"], "context_batch_invalid", override)
            self.assertEqual(len(result["exchanges"]), 2)
            ex = result["exchanges"][1]
            self.assertIn(ex["response_body_sha256"], transport.response_bodies)
            ev = B.evaluate_arm("search_select_file_xref", result, oracle, self.PIN, spec)
            self.assertEqual(ev["result_category"], "failed")
            self.assertNotEqual(ev["result_category"], "correct")


class ContextWorkflowContractTest(unittest.TestCase):
    """#307 additive symbol_details_items_ok and symbol_details kind compatibility."""

    def _payload(self, *, work_extra: dict | None = None, item: dict | None = None,
                 kind: str = "symbol_details") -> tuple[dict, int]:
        work = {
            "budget": {"deadline_ms": 5000, "items": 16, "request_bytes": 262144,
                       "response_bytes": 2097152, "work_file_bytes": 8388608},
            "failed_items": 0,
            "file_bytes_read": 0,
            "file_items_ok": 0,
            "items_processed": 1,
            "items_requested": 1,
            "refs_items_ok": 0,
            "relationships_items_ok": 0,
            "relationship_neighborhood_items_ok": 0,
            "search_items_ok": 0,
            "skipped_items": 0,
            "successful_items": 1,
            "symbol_details_items_ok": 1 if kind == "symbol_details" else 0,
            "symbol_location_items_ok": 0,
            "xref_items_ok": 0,
        }
        if work_extra:
            work.update(work_extra)
        payload = {
            "schema_version": 1,
            "snapshot_id": "pin-307",
            "complete": True,
            "partial_reason": None,
            "limit_status": {"hit": False, "kind": None, "limit": None, "used": None},
            "response_bytes": 0,
            "items": [item if item is not None else
                      {"index": 0, "kind": kind, "ok": True, "data": {"snapshot_id": "pin-307"}}],
            "work": work,
        }
        for _ in range(4):
            raw = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
            if payload["response_bytes"] == len(raw):
                return payload, len(raw)
            payload["response_bytes"] = len(raw)
        raise AssertionError("response_bytes did not converge")

    def test_producer_and_verifier_accept_additive_symbol_details_work_and_kind(self):
        payload, raw_len = self._payload()
        producer = B.validate_context_batch_envelope(payload, ["symbol_details"], "pin-307", raw_len)
        self.assertEqual(producer["work"]["symbol_details_items_ok"], 1)
        verifier = V._validate_context_batch_envelope(payload, ["symbol_details"], "pin-307", raw_len)
        self.assertEqual(verifier["work"]["symbol_details_items_ok"], 1)

    def test_legacy_neighborhood_and_pre_304_work_shapes_remain_accepted(self):
        # #304 shape (no symbol_details_items_ok) and pre-#304 legacy shape.
        payload, raw_len = self._payload(work_extra={"symbol_details_items_ok": 0}, kind="file",
                                         item={"index": 0, "kind": "file", "ok": True, "data": {}})
        payload["work"]["symbol_details_items_ok"] = 0
        # The #307 shape above already validates; build explicit legacy shapes.
        base = copy.deepcopy(payload)
        base["work"].pop("symbol_details_items_ok")
        base["work"].pop("relationship_neighborhood_items_ok")
        base["work"]["file_items_ok"] = 1
        for module, fn, extra in (
            (B, B.validate_context_batch_envelope, None),
            (V, V._validate_context_batch_envelope, None),
        ):
            measured = len(json.dumps(base, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))
            base["response_bytes"] = measured
            # Recompute until length stabilizes, then call the selected validator.
            for _ in range(4):
                raw = json.dumps(base, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
                if base["response_bytes"] == len(raw):
                    break
                base["response_bytes"] = len(raw)
            out = fn(copy.deepcopy(base), ["file"], "pin-307", len(raw))
            self.assertEqual(out["work"]["file_items_ok"], 1)
        base304 = copy.deepcopy(base)
        base304["work"]["relationship_neighborhood_items_ok"] = 0
        for _ in range(4):
            raw = json.dumps(base304, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
            if base304["response_bytes"] == len(raw):
                break
            base304["response_bytes"] = len(raw)
        B.validate_context_batch_envelope(base304, ["file"], "pin-307", len(raw))
        V._validate_context_batch_envelope(base304, ["file"], "pin-307", len(raw))

    def test_symbol_details_work_count_and_new_error_code_are_enforced(self):
        bad, raw_len = self._payload(work_extra={"symbol_details_items_ok": 0})
        with self.assertRaises(B.BenchError) as producer_ctx:
            B.validate_context_batch_envelope(bad, ["symbol_details"], "pin-307", raw_len)
        self.assertEqual(producer_ctx.exception.code, "context_batch_invalid")
        with self.assertRaises(V.VerifyError) as verifier_ctx:
            V._validate_context_batch_envelope(bad, ["symbol_details"], "pin-307", raw_len)
        self.assertEqual(verifier_ctx.exception.code, "context_batch_invalid")

        err = {"error": "symbol details metadata exceeds output budget",
               "code": "symbol_details_output_byte_budget_too_small", "retryable": False}
        err_payload, err_len = self._payload(
            kind="file",
            item={"index": 0, "kind": "file", "ok": False, "error": err},
            work_extra={"items_processed": 1, "successful_items": 0, "failed_items": 1,
                        "symbol_details_items_ok": 0},
        )
        B.validate_context_batch_envelope(err_payload, ["file"], "pin-307", err_len)
        V._validate_context_batch_envelope(err_payload, ["file"], "pin-307", err_len)


class ReportVerifierPositiveTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        cls.corpus = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))
        cls.report = json.loads(REPORT_PATH.read_text(encoding="utf-8"))

    def test_real_evidence_report_passes_verification(self):
        result = V.verify_report(self.report, self.tasks, self.corpus)
        self.assertEqual(result["schema"], V.VERIFY_SCHEMA)
        self.assertTrue(result["ok"])
        self.assertEqual(result["status"], "success")
        self.assertEqual(result["mode"], "agent_workflow_ab")
        self.assertEqual(result["task_count"], 2)
        self.assertEqual(result["arm_count"], 2)
        self.assertEqual(result["checked_repeats"], self.report["benchmark"]["repeats"] * 4)
        self.assertFalse(result["binary_dirty"])
        self.assertEqual(result["corpus_commit"], "adc218676eef25575469234709c2d87185ca223a")
        self.assertNotEqual(result["pin_a"], result["pin_b"])
        self.assertEqual([t["id"] for t in result["tasks"]], V.TASK_IDS)
        self.assertEqual(self.report["benchmark"]["transport"].lower().find("mcp"), -1)
        self.assertFalse(self.report["benchmark"]["tokenization"]["measured"])
        self.assertTrue(self.report["benchmark"]["tokenization"]["bytes_are_proxy_only"])
        self.assertEqual(self.report["corpus"]["files"], self.corpus["corpus"]["files"])
        self.assertEqual(self.report["schema"], V.REPORT_SCHEMA)
        self.assertEqual(V.REPORT_SCHEMA, "openxref-agent-workflow-ab-benchmark-v2")
        self.assertIsInstance(self.report["raw_response_bodies"], dict)
        self.assertGreater(len(self.report["raw_response_bodies"]), 0)
        self.assertFalse(self.report["benchmark"]["timing_policy"]["hard_rejection"])
        self.assertEqual(self.report["benchmark"]["timing_policy"]["threshold_ms"], 10.0)
        self.assertIn("all measured samples are retained", self.report["benchmark"]["timing_policy"]["exclusion_policy"])

    def test_report_records_required_per_request_fields_and_separate_phases(self):
        for task in self.report["tasks"]:
            for rep in task["repeats"]:
                for arm_id, arm in rep["arms"].items():
                    self.assertEqual(arm["status"], "ok")
                    self.assertEqual(arm["result_category"], "correct")
                    self.assertEqual(arm["request_count"], len(arm["exchanges"]))
                    self.assertEqual(arm["task_ms"], round(arm["task_ms"], 3))
                    for key in ("workflow_started_ms", "workflow_ended_ms", "last_phase_ended_ms",
                                "last_phase_completed_ms", "workflow_overhead_ms", "timing_quality"):
                        self.assertIn(key, arm, (task["id"], arm_id, key))
                    self.assertEqual(arm["workflow_ended_ms"], arm["task_ms"])
                    for phase in arm["phases"]:
                        for key in ("completed_ms", "completion_latency_ms"):
                            self.assertIn(key, phase, (task["id"], arm_id, key))
                        self.assertGreaterEqual(phase["completed_ms"], phase["ended_ms"] - 0.002)
                    for ex in arm["exchanges"]:
                        for key in ("phase", "step", "method", "path", "params", "depends_on", "status",
                                    "request_body_bytes", "response_body_bytes", "started_ms", "ended_ms", "duration_ms",
                                    "request_body_sha256", "response_body_sha256"):
                            self.assertIn(key, ex, (task["id"], arm_id, key))
                        self.assertEqual(ex["status"], 200)
                        self.assertEqual(ex["params"]["snapshot_id"], self.report["index"]["pin_a"])
                        body_entry = self.report["raw_response_bodies"][ex["response_body_sha256"]]
                        raw = body_entry["body"].encode("utf-8") if body_entry["encoding"] == "utf-8" else __import__("base64").b64decode(body_entry["body"])
                        self.assertEqual(len(raw), ex["response_body_bytes"])
                        self.assertEqual(hashlib.sha256(raw).hexdigest(), ex["response_body_sha256"])
        for step in self.report["validation"]["steps"]:
            for key in ("request_body_sha256", "response_body_sha256"):
                self.assertIn(key, step)
            self.assertIn(step["response_body_sha256"], self.report["raw_response_bodies"])
        self.assertIn("setup", self.report)
        self.assertTrue(self.report["setup"]["excluded_from_task_ms"])
        self.assertTrue(self.report["warmup"]["excluded_from_task_metrics"])
        self.assertTrue(self.report["validation"]["excluded_from_task_metrics"])
        self.assertTrue(self.report["validation"]["all_parity_ok"])
        self.assertEqual(self.report["validation"]["requests"], 8)
        self.assertGreater(self.report["validation"]["response_body_bytes"], 0)

    def test_report_honest_byte_and_latency_aggregates(self):
        agg = self.report["aggregate"]["overall"]
        self.assertEqual(agg["correct_evidence_rate"], 1.0)
        self.assertEqual(agg["correct_reference_citation_rate"], 1.0)
        for task in self.report["tasks"]:
            for arm_id in ("http", "context"):
                arm_agg = task["aggregate"]["arms"][arm_id]
                self.assertEqual(len(arm_agg["task_ms"]["samples"]), self.report["benchmark"]["repeats"])
                self.assertGreaterEqual(arm_agg["task_ms"]["p50_ms"], arm_agg["task_ms"]["min_ms"])
                self.assertGreaterEqual(arm_agg["task_ms"]["p95_ms"], arm_agg["task_ms"]["p50_ms"])
            comp = task["aggregate"]["comparison"]
            self.assertTrue(comp["dependent_phases_equal"])
            self.assertIn("proxy", comp["bytes_proxy_note"].lower())
            self.assertIn("no guarantee", comp["bytes_proxy_note"].lower())

    def test_historical_160_report_remains_compatible(self):
        old_report = json.loads(OLD_REPORT_PATH.read_text(encoding="utf-8"))
        old_tasks = json.loads(OLD_TASKS_PATH.read_text(encoding="utf-8"))
        old_result = V_OLD.verify_report(old_report, old_tasks, self.corpus)
        self.assertTrue(old_result["ok"])
        compat = V.verify_report(old_report, old_tasks, self.corpus)
        self.assertTrue(compat["ok"])
        self.assertEqual(compat["mode"], "historical_160_compat")
        self.assertEqual(compat["task_count"], 7)
        self.assertFalse(compat["evidence_binding"]["raw_response_bodies_embedded"])
        self.assertIn("not independently raw-body bound", compat["evidence_binding"]["raw_body_verification_scope"])
        # Compatibility also works when callers pass the new tasks manifest (CLI/auto-detect loads frozen #160 tasks).
        compat2 = V.verify_report(old_report, self.tasks, self.corpus)
        self.assertTrue(compat2["ok"])
        self.assertEqual(compat2["mode"], "historical_160_compat")
        bad = copy.deepcopy(old_report)
        bad["tasks"].pop()
        with self.assertRaises(V.VerifyError):
            V.verify_report(bad, old_tasks, self.corpus)

    def test_noisy_scheduling_sample_is_honestly_accepted(self):
        report = copy.deepcopy(self.report)
        arm = report["tasks"][0]["repeats"][0]["arms"]["http"]
        delay = 68.583
        arm["workflow_overhead_ms"] = round(arm["workflow_overhead_ms"] + delay, 3)
        arm["task_ms"] = round(arm["task_ms"] + delay, 3)
        arm["workflow_ended_ms"] = arm["task_ms"]
        recompute_report_derived(report)
        noisy = report["tasks"][0]["repeats"][0]["arms"]["http"]["timing_quality"]
        self.assertEqual(noisy["classification"], "noisy_scheduling")
        self.assertGreater(noisy["scheduling_noise_ms"], 68.0)
        self.assertEqual(report["tasks"][0]["aggregate"]["arms"]["http"]["timing_quality"]["noisy_samples"], 1)
        self.assertGreaterEqual(report["aggregate"]["overall"]["timing_quality"]["noisy_scheduling_workflows"], 1)
        result = V.verify_report(report, self.tasks, self.corpus)
        self.assertTrue(result["ok"])
        self.assertEqual(result["timing_quality"]["noisy_scheduling_workflows"],
                         report["aggregate"]["overall"]["timing_quality"]["noisy_scheduling_workflows"])

    def test_honest_legal_context_batch_partial_report_is_accepted_not_correct(self):
        report = copy.deepcopy(self.report)
        task = next(t for t in report["tasks"] if t["id"] == "search_select_file_xref")
        ctx0 = task["repeats"][0]["arms"]["context"]
        old_sha = ctx0["exchanges"][1]["response_body_sha256"]
        old_body = report["raw_response_bodies"][old_sha]["body"]
        partial_raw = make_legal_partial_context_body(old_body)
        # Replace all deterministic context_file_xref responses with the same legal partial body.
        replace_raw_body_everywhere(report, old_sha, partial_raw)
        for rep in task["repeats"]:
            arm = rep["arms"]["context"]
            arm["status"] = "partial"
            arm["error"] = {"code": "context_batch_partial", "message": "context batch reported budget/deadline partial",
                            "details": {"complete": False}}
            arm["result_category"] = "partial"
            arm["observed"] = None
            arm["evidence_checks"] = []
            arm["evidence_checks_total"] = 0
            arm["evidence_checks_matched"] = 0
            arm["returned_reference_citations"] = 0
            arm["correct_reference_citations"] = 0
            eq = V._arm_equivalence("search_select_file_xref", rep["arms"]["http"], rep["arms"]["context"])
            rep["equivalence"] = {"task": "search_select_file_xref", **eq}
        mismatched = [rep["repeat"] for rep in task["repeats"]]
        task["aggregate"]["equivalence"] = {"all_repeats_equivalent": False, "mismatched_repeats": mismatched}
        # Validation parity against the failed context arm honestly marks the three task1 steps as context-mismatch.
        for i in range(3):
            report["validation"]["steps"][i]["equal_to_context_arm"] = False
        report["validation"]["parity_checks_failed"] = 3
        report["validation"]["all_parity_ok"] = False
        recompute_report_derived(report)
        report["ok"] = False
        report["status"] = "failed"
        result = V.verify_report(report, self.tasks, self.corpus)
        self.assertTrue(result["ok"])
        self.assertEqual(result["status"], "success")
        self.assertEqual(result.get("benchmark_status"), "failed")
        self.assertFalse(result.get("benchmark_ok"))
        ctx_summary = next(t for t in result["tasks"] if t["id"] == "search_select_file_xref")["arms"]["context"]
        self.assertEqual(ctx_summary["result_category_counts"]["partial"], report["benchmark"]["repeats"])
        self.assertEqual(ctx_summary["result_category_counts"]["correct"], 0)

    def test_refs_inner_partial_page_remains_valid_inside_complete_context_batch(self):
        report = self.report
        tid = "prefix_location_file_refs_exact_pages"
        task = next(t for t in report["tasks"] if t["id"] == tid)
        arm = task["repeats"][0]["arms"]["context"]
        ex = arm["exchanges"][2]
        body = json.loads(report["raw_response_bodies"][ex["response_body_sha256"]]["body"])
        self.assertIs(body["complete"], True)
        self.assertEqual(body["items"][1]["kind"], "refs")
        self.assertIs(body["items"][1]["data"]["complete"], False)
        self.assertTrue(body["items"][1]["data"]["next_cursor"])
        self.assertTrue(V.verify_report(report, self.tasks, self.corpus)["ok"])


class ReportVerifierNegativeControlTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        cls.corpus = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))
        cls.report = json.loads(REPORT_PATH.read_text(encoding="utf-8"))

    def mutate_and_expect(self, mutate, expected_code=None):
        report = copy.deepcopy(self.report)
        mutate(report)
        with self.assertRaises(V.VerifyError) as ctx:
            V.verify_report(report, self.tasks, self.corpus)
        if expected_code is not None:
            self.assertEqual(ctx.exception.code, expected_code, ctx.exception.message)
        return ctx.exception

    def tap(self, report, tid="search_select_file_xref", rep=0, arm="http"):
        task = next(t for t in report["tasks"] if t["id"] == tid)
        return task["repeats"][rep]["arms"][arm]

    # --- pins / schema / task set ------------------------------------------------
    def test_wrong_pin_rejected(self):
        def search_param(r):
            self.tap(r)["exchanges"][0]["params"]["snapshot_id"] = "gen-wrong-pin"
            self.tap(r)["exchanges"][0]["path"] = self.tap(r)["exchanges"][0]["path"].replace(r["index"]["pin_a"], "gen-wrong-pin")
        self.mutate_and_expect(search_param, "pin_mismatch")

        def context_pin(r):
            self.tap(r, arm="context")["exchanges"][1]["params"]["snapshot_id"] = "gen-wrong-pin"
        self.mutate_and_expect(context_pin, "pin_mismatch")

        def page2_pin(r):
            arm = self.tap(r, "prefix_location_file_refs_exact_pages", 0, "http")
            arm["exchanges"][4]["params"]["snapshot_id"] = "gen-wrong-pin"
        self.mutate_and_expect(page2_pin, "pin_mismatch")

        def observed_pin(r):
            self.tap(r)["observed"]["phase1"]["snapshot_id"] = "gen-wrong-pin"
        self.mutate_and_expect(observed_pin, "pin_mismatch")

        def equal_pins(r):
            r["index"]["pin_b"] = r["index"]["pin_a"]
        self.mutate_and_expect(equal_pins, "pin_mismatch")

    def test_missing_extra_duplicate_task_or_arm_rejected(self):
        self.mutate_and_expect(lambda r: r["tasks"].pop(), "task_set_mismatch")
        self.mutate_and_expect(lambda r: r["tasks"].append(copy.deepcopy(r["tasks"][0])), "task_set_mismatch")
        self.mutate_and_expect(lambda r: self.tap(r, arm="context")["exchanges"].pop(0), "http_count_mismatch")
        self.mutate_and_expect(lambda r: r["tasks"][0]["repeats"].pop(), "aggregate_mismatch")
        self.mutate_and_expect(lambda r: r["tasks"][0]["repeats"][0]["arms"].pop("context"), "schema_error")

    def test_schema_binary_corpus_tamper_rejected(self):
        self.mutate_and_expect(lambda r: r.__setitem__("schema", "wrong"), "schema_error")
        self.mutate_and_expect(lambda r: r["binary"]["build_info"].__setitem__("dirty", True), "binary_invalid")
        self.mutate_and_expect(lambda r: r["binary"]["build_info"].__setitem__("dirty_label", "true"), "binary_invalid")
        self.mutate_and_expect(lambda r: r["corpus"].__setitem__("digest_sha256", "0" * 64), "corpus_mismatch")
        self.mutate_and_expect(lambda r: r["corpus"]["files"][0].__setitem__("sha256", "0" * 64), "corpus_mismatch")
        self.mutate_and_expect(lambda r: r["corpus"]["capture"]["generation_a"].__setitem__("upstream_blobs_unchanged", False), "corpus_mismatch")
        self.mutate_and_expect(lambda r: r["index"].__setitem__("pin_a", ""), "pin_mismatch")

    # --- task2 refs exact_path pagination ----------------------------------------
    def test_missing_or_duplicate_refs_page_rejected(self):
        tid = "prefix_location_file_refs_exact_pages"
        # Missing page 2 exchange.
        def drop_page2_exchange(r):
            arm = self.tap(r, tid, 0, "http")
            arm["exchanges"] = [ex for ex in arm["exchanges"] if ex["step"] != "refs_page2"]
            arm["phases"] = arm["phases"][:3]
            arm["request_count"] = len(arm["exchanges"])
        self.mutate_and_expect(drop_page2_exchange)

        # Only one observed page (漏页).
        def one_page(r):
            self.tap(r, tid, 0, "context")["observed"]["refs"]["pages"] = self.tap(r, tid, 0, "context")["observed"]["refs"]["pages"][:1]
        self.mutate_and_expect(one_page, "evidence_mismatch")

        # Repeated backfill of page1 data into page2 (重复回填).
        def duplicate_backfill(r):
            arm = self.tap(r, tid, 0, "context")
            p1 = arm["observed"]["refs"]["pages"][0]
            arm["observed"]["refs"]["pages"][1]["references"] = copy.deepcopy(p1["references"])
        self.mutate_and_expect(duplicate_backfill, "evidence_mismatch")

        def duplicate_backfill_http(r):
            arm = self.tap(r, tid, 0, "http")
            p1 = arm["observed"]["refs"]["pages"][0]
            arm["observed"]["refs"]["pages"][1]["references"] = copy.deepcopy(p1["references"])
        self.mutate_and_expect(duplicate_backfill_http, "evidence_mismatch")

        # Explicit cursor page 2 must echo the real page-1 v2 cursor.
        def wrong_cursor(r):
            arm = self.tap(r, tid, 0, "http")
            arm["exchanges"][4]["params"]["cursor"] = "refs1:deadbeef"
        self.mutate_and_expect(wrong_cursor, "evidence_mismatch")

        def v1_cursor_claim(r):
            arm = self.tap(r, tid, 0, "context")
            arm["observed"]["refs"]["pages"][0]["next_cursor_payload"]["v"] = 1
        self.mutate_and_expect(v1_cursor_claim, "evidence_mismatch")

        def wrong_exact_path(r):
            arm = self.tap(r, tid, 0, "context")
            arm["observed"]["refs"]["pages"][0]["next_cursor_payload"]["exact_path"] = "kernel/sched/other.c"
        self.mutate_and_expect(wrong_exact_path, "evidence_mismatch")

    # --- adaptive selection / oracle ---------------------------------------------
    def test_wrong_stage2_derived_params_or_oracle_rejected(self):
        def file_path_oracle_injection(r):
            self.tap(r)["derived_requests"]["file"]["path"] = "kernel/sched/other.c"
        self.mutate_and_expect(file_path_oracle_injection, "evidence_mismatch")

        def xref_char_wrong(r):
            arm = self.tap(r, arm="context")
            ex = arm["exchanges"][1]
            ex["params"]["items"][1]["character"] = 12
            raw = json.dumps(ex["params"], ensure_ascii=False, separators=(",", ":")).encode("utf-8")
            ex["request_body_bytes"] = len(raw)
            ex["request_body_sha256"] = hashlib.sha256(raw).hexdigest()
            arm["request_body_bytes"] = sum(x["request_body_bytes"] for x in arm["exchanges"])
        self.mutate_and_expect(xref_char_wrong, "evidence_mismatch")

        def context_file_window_mismatch(r):
            self.tap(r, arm="http")["exchanges"][1]["params"]["start_line"] = 9495
        self.mutate_and_expect(context_file_window_mismatch, "evidence_mismatch")

        def different_oracle_report(r):
            next(t for t in r["tasks"] if t["id"] == "search_select_file_xref")["oracle"]["selected_candidate"]["line0"] = 9499
        self.mutate_and_expect(different_oracle_report, "task_truth_mismatch")

        def different_oracle_tasks():
            tasks = copy.deepcopy(self.tasks)
            next(t for t in tasks["tasks"] if t["id"] == "search_select_file_xref")["oracle"]["selected_candidate"]["line0"] = 9499
            with self.assertRaises(V.VerifyError) as ctx:
                V.verify_report(copy.deepcopy(self.report), tasks, self.corpus)
            self.assertEqual(ctx.exception.code, "truth_mismatch")
        different_oracle_tasks()

        def search_hit_forged(r):
            self.tap(r)["observed"]["phase1"]["hits"][3]["text"] = "static int detach_task(struct task_struct *p)"
        self.mutate_and_expect(search_hit_forged, "evidence_mismatch")

        def selection_claim_forged(r):
            self.tap(r)["selection"]["path"] = "kernel/sched/other.c"
        self.mutate_and_expect(selection_claim_forged, "evidence_mismatch")

    # --- baseline serialization / inflated requests ------------------------------
    def test_baseline_serialized_or_inflated_requests_rejected(self):
        def serial_http_stages(r):
            arm = self.tap(r)
            arm["exchanges"][1]["phase"] = 2
            arm["exchanges"][2]["phase"] = 3
            arm["exchanges"][2]["depends_on"] = ["file"]
            arm["phases"][1]["request_count"] = 1
            arm["phases"][1]["step_ids"] = ["file"]
            arm["phases"].append({
                "phase": 3, "parallel": False, "request_count": 1, "step_ids": ["xref"],
                "started_ms": arm["exchanges"][2]["started_ms"], "ended_ms": arm["exchanges"][2]["ended_ms"],
                "duration_ms": arm["exchanges"][2]["duration_ms"],
            })
        self.mutate_and_expect(serial_http_stages, "http_count_mismatch")

        def non_overlapping_parallel_phase(r):
            arm = self.tap(r)
            ex_file, ex_xref = arm["exchanges"][1], arm["exchanges"][2]
            # Make xref start after file finished while phase still claims parallel.
            delta = (ex_file["ended_ms"] - ex_xref["started_ms"]) + 2.0
            ex_xref["started_ms"] = round(ex_xref["started_ms"] + delta, 3)
            ex_xref["ended_ms"] = round(ex_xref["ended_ms"] + delta, 3)
            arm["phases"][1]["started_ms"] = min(ex["started_ms"] for ex in arm["exchanges"][1:])
            arm["phases"][1]["ended_ms"] = max(ex["ended_ms"] for ex in arm["exchanges"][1:])
            arm["phases"][1]["duration_ms"] = round(arm["phases"][1]["ended_ms"] - arm["phases"][1]["started_ms"], 3)
            arm["task_ms"] = round(arm["task_ms"] + delta, 3)
            arm["workflow_overhead_ms"] = round(arm["task_ms"] - arm["phases"][1]["ended_ms"], 3)
        self.mutate_and_expect(non_overlapping_parallel_phase, "baseline_serial_rejected")

        def inflated_requests(r):
            arm = self.tap(r)
            arm["exchanges"].append(copy.deepcopy(arm["exchanges"][0]))
            arm["request_count"] = len(arm["exchanges"])
        self.mutate_and_expect(inflated_requests, "http_count_mismatch")

        def extra_duplicate_context_post(r):
            arm = self.tap(r, arm="context")
            arm["exchanges"].append(copy.deepcopy(arm["exchanges"][1]))
            arm["request_count"] = len(arm["exchanges"])
        self.mutate_and_expect(extra_duplicate_context_post, "http_count_mismatch")

        def wrong_phase_count(r):
            self.tap(r)["phases"].pop()
        self.mutate_and_expect(wrong_phase_count, "http_count_mismatch")

    # --- bytes / time / accounting ------------------------------------------------
    def test_wrong_byte_and_validation_accounting_rejected(self):
        def exchange_resp_bytes(r):
            self.tap(r)["exchanges"][0]["response_body_bytes"] += 1
        self.mutate_and_expect(exchange_resp_bytes, "bytes_mismatch")

        def arm_sum_resp_bytes(r):
            self.tap(r)["response_body_bytes"] += 1
        self.mutate_and_expect(arm_sum_resp_bytes, "bytes_mismatch")

        def request_body_on_get(r):
            self.tap(r)["exchanges"][0]["request_body_bytes"] = 10
        self.mutate_and_expect(request_body_on_get, "bytes_mismatch")

        def aggregate_bytes(r):
            r["tasks"][0]["aggregate"]["arms"]["http"]["over_repeats"]["response_body_bytes"] += 5
        self.mutate_and_expect(aggregate_bytes, "aggregate_mismatch")

        def comparison_claim(r):
            comp = r["tasks"][0]["aggregate"]["comparison"]
            comp["context_returns_fewer_response_bytes"] = not comp["context_returns_fewer_response_bytes"]
        self.mutate_and_expect(comparison_claim, "aggregate_mismatch")

        def validation_bytes(r):
            r["validation"]["response_body_bytes"] += 1
        self.mutate_and_expect(validation_bytes, "bytes_mismatch")

        def validation_not_excluded(r):
            r["validation"]["excluded_from_task_metrics"] = False
        self.mutate_and_expect(validation_not_excluded, "validation_accounting_mismatch")

        def setup_not_excluded(r):
            r["setup"]["excluded_from_task_ms"] = False
        self.mutate_and_expect(setup_not_excluded, "timing_mismatch")

        def warmup_wrong(r):
            r["warmup"]["requests"] += 1
        self.mutate_and_expect(warmup_wrong, "validation_accounting_mismatch")

        def add_validation_to_task_totals(r):
            r["aggregate"]["overall"]["workflow_response_body_bytes_total"]["http"] += r["validation"]["response_body_bytes"]
        self.mutate_and_expect(add_validation_to_task_totals, "aggregate_mismatch")

    def test_wrong_time_p50_p95_and_samples_rejected(self):
        def task_ms_forged(r):
            self.tap(r)["task_ms"] += 1000.0
        self.mutate_and_expect(task_ms_forged, "timing_mismatch")

        def duration_forged(r):
            self.tap(r)["exchanges"][0]["duration_ms"] += 5.0
        self.mutate_and_expect(duration_forged, "timing_mismatch")

        def phase_overlap_sequential(r):
            arm = self.tap(r)
            arm["phases"][1]["started_ms"] = round(arm["phases"][0]["ended_ms"] - 0.5, 3)
        self.mutate_and_expect(phase_overlap_sequential, "timing_mismatch")

        def overhead_forged(r):
            self.tap(r)["workflow_overhead_ms"] = 999.0
            self.tap(r)["task_ms"] = round(self.tap(r)["phases"][-1]["ended_ms"] + 999.0, 3)
        self.mutate_and_expect(overhead_forged, "timing_mismatch")

        def p50_forged(r):
            r["tasks"][0]["aggregate"]["arms"]["http"]["task_ms"]["p50_ms"] += 10.0
        self.mutate_and_expect(p50_forged, "aggregate_mismatch")

        def p95_forged(r):
            r["tasks"][0]["aggregate"]["arms"]["context"]["task_ms"]["p95_ms"] += 10.0
        self.mutate_and_expect(p95_forged, "aggregate_mismatch")

        def sample_forged(r):
            r["tasks"][0]["aggregate"]["arms"]["http"]["task_ms"]["samples"][0] += 1.0
        self.mutate_and_expect(sample_forged, "aggregate_mismatch")

        def overall_p50_forged(r):
            r["aggregate"]["overall"]["per_task_arm"]["search_select_file_xref"]["http"]["p50_ms"] += 1.0
        self.mutate_and_expect(overall_p50_forged, "aggregate_mismatch")

    def test_overstated_token_savings_and_proxy_disclaimer_rejected(self):
        def measured_true(r):
            r["benchmark"]["tokenization"]["measured"] = True
        self.mutate_and_expect(measured_true, "token_claim_rejected")

        def token_field_added(r):
            r["aggregate"]["overall"]["token_savings_pct"] = 95.0
        self.mutate_and_expect(token_field_added, "token_claim_rejected")

        def token_statement_removed(r):
            r["benchmark"]["tokenization"]["statement"] = "context saves many tokens"
        self.mutate_and_expect(token_statement_removed, "token_claim_rejected")

        def proxy_flag_false(r):
            r["benchmark"]["tokenization"]["bytes_are_proxy_only"] = False
        self.mutate_and_expect(proxy_flag_false, "token_claim_rejected")

        def limitation_removed(r):
            r["limitations"] = [x.replace("not a token count", "token metric") for x in r["limitations"]]
        self.mutate_and_expect(limitation_removed, "schema_error")

        def limitation_claim(r):
            r["limitations"].append("This benchmark proves 50% LLM token savings.")
        self.mutate_and_expect(limitation_claim, "token_claim_rejected")

    # --- evidence equivalence / forged success ------------------------------------
    def test_forged_success_evidence_and_equivalence_rejected(self):
        def file_line_forged(r):
            self.tap(r, arm="context")["observed"]["file"]["lines"][0] += " tampered"
        self.mutate_and_expect(file_line_forged, "evidence_mismatch")

        def xref_target_role_forged(r):
            self.tap(r)["observed"]["xref"]["targets"][0]["definition"]["role"] = "declaration"
        self.mutate_and_expect(xref_target_role_forged, "evidence_mismatch")

        def loc_line_forged(r):
            self.tap(r, "prefix_location_file_refs_exact_pages", 0, "context")["observed"]["location"]["location"]["line"] = 8
        self.mutate_and_expect(loc_line_forged, "evidence_mismatch")

        def ref_kind_forged(r):
            self.tap(r, "prefix_location_file_refs_exact_pages", 0, "http")["observed"]["refs"]["pages"][0]["references"][0]["kind"] = "reference"
        self.mutate_and_expect(ref_kind_forged, "evidence_mismatch")

        def category_forged(r):
            self.tap(r)["result_category"] = "correct"
            self.tap(r)["observed"]["xref"]["status"] = "unresolved"
        self.mutate_and_expect(category_forged, "evidence_mismatch")

        def checks_forged(r):
            self.tap(r)["evidence_checks"][0]["matched"] = False
        self.mutate_and_expect(checks_forged, "evidence_mismatch")

        def equivalence_forged(r):
            rep = r["tasks"][0]["repeats"][0]
            rep["arms"]["context"]["observed"]["file"]["lines"][0] += "x"
            # Keep equivalence claim true; verifier must recompute and reject.
            rep["equivalence"]["file_equal"] = True
        self.mutate_and_expect(equivalence_forged, "evidence_mismatch")

        def extra_search_hit(r):
            self.tap(r)["observed"]["phase1"]["hits"].append({
                "path": "kernel/sched/fair.c", "kind": "match", "text": "extra detach_tasks",
                "start_line": 1, "end_line": 1, "start_character": 0, "end_character": 5,
                "start_byte": 0, "end_byte": 5, "highlight_start": 0, "highlight_end": 5,
            })
        self.mutate_and_expect(extra_search_hit, "evidence_mismatch")

    # --- P2 context batch envelope completeness --------------------------------
    def _mutate_task1_context_payload(self, report, mutate, finalize=True):
        task = next(t for t in report["tasks"] if t["id"] == "search_select_file_xref")
        old_sha = task["repeats"][0]["arms"]["context"]["exchanges"][1]["response_body_sha256"]
        old_body = report["raw_response_bodies"][old_sha]["body"]
        payload = json.loads(old_body)
        mutate(payload)
        raw = finalize_context_body(payload) if finalize else canonical_json_bytes(payload)
        return replace_raw_body_everywhere(report, old_sha, raw)

    def test_equal_length_context_batch_complete_hit_tamper_rejected(self):
        report = copy.deepcopy(self.report)
        task = next(t for t in report["tasks"] if t["id"] == "search_select_file_xref")
        old_sha = task["repeats"][0]["arms"]["context"]["exchanges"][1]["response_body_sha256"]
        old_body = report["raw_response_bodies"][old_sha]["body"]
        self.assertIn('"complete":true', old_body)
        self.assertIn('"limit_status":{"hit":false', old_body)
        tampered = old_body.replace('"complete":true', '"complete":false', 1).replace(
            '"limit_status":{"hit":false', '"limit_status":{"hit":true', 1)
        self.assertEqual(len(tampered.encode("utf-8")), len(old_body.encode("utf-8")))
        replace_raw_body_everywhere(report, old_sha, tampered.encode("utf-8"))
        with self.assertRaises(V.VerifyError) as ctx:
            V.verify_report(report, self.tasks, self.corpus)
        self.assertEqual(ctx.exception.code, "context_batch_invalid", ctx.exception.message)

    def test_context_batch_envelope_contradictions_and_bad_items_rejected(self):
        def apply(mutate, finalize=True):
            r = copy.deepcopy(self.report)
            self._mutate_task1_context_payload(r, mutate, finalize=finalize)
            with self.assertRaises(V.VerifyError) as ctx:
                V.verify_report(r, self.tasks, self.corpus)
            return ctx.exception

        cases = []

        def partial_null_reason(p):
            p["complete"] = False
            p["partial_reason"] = None
            p["limit_status"] = {"hit": True, "kind": "deadline", "limit": 5000, "used": 1}
            p["work"]["items_processed"] = 0
            p["work"]["successful_items"] = 0
            p["work"]["skipped_items"] = 2
        cases.append(("complete=false partial_reason null", partial_null_reason))

        def complete_hit_true(p):
            p["complete"] = True
            p["partial_reason"] = None
            p["limit_status"] = {"hit": True, "kind": "deadline", "limit": 5000, "used": 1}
        cases.append(("complete=true limit_status.hit=true", complete_hit_true))

        def wrong_item_index(p):
            p["items"][0]["index"] = 1
        cases.append(("wrong item index", wrong_item_index))

        def dropped_item(p):
            p["items"] = p["items"][:1]
            p["items"][0]["index"] = 0
            p["work"]["items_requested"] = 1
            p["work"]["items_processed"] = 1
            p["work"]["successful_items"] = 1
            p["work"]["xref_items_ok"] = 0
        cases.append(("wrong item count/kind", dropped_item))

        def swapped_kind(p):
            p["items"][0]["kind"], p["items"][1]["kind"] = p["items"][1]["kind"], p["items"][0]["kind"]
        cases.append(("wrong item kind order", swapped_kind))

        def wrong_processed(p):
            p["work"]["items_processed"] = 1
        cases.append(("work partition items_processed", wrong_processed))

        def wrong_kind_count(p):
            p["work"]["file_items_ok"] = 0
            p["work"]["symbol_location_items_ok"] = 1
        cases.append(("work per-kind count", wrong_kind_count))

        def wrong_budget(p):
            p["work"]["budget"]["items"] = 15
        cases.append(("work budget constant", wrong_budget))

        def wrong_file_bytes(p):
            p["work"]["file_bytes_read"] = 8388609
        cases.append(("work file_bytes_read range", wrong_file_bytes))

        def wrong_response_bytes_field(p):
            p["response_bytes"] = max(1, int(p["response_bytes"]) - 1)
        cases.append(("response_bytes field mismatch", wrong_response_bytes_field))

        def bad_limit_kind(p):
            p["complete"] = False
            p["partial_reason"] = "budget"
            p["limit_status"] = {"hit": True, "kind": "request_work_bytes", "limit": 8388608, "used": 9000000}
            p["work"]["items_processed"] = 0
            p["work"]["successful_items"] = 0
            p["work"]["skipped_items"] = 2
            p["items"] = [{"index": i, "kind": it["kind"], "ok": False,
                           "error": {"error": "deadline", "code": "batch_limit_exceeded", "retryable": False,
                                     "limit": {"kind": "request_work_bytes", "limit": 8388608, "used": 9000000}}}
                          for i, it in enumerate(p["items"])]
        cases.append(("limit_status used over limit", bad_limit_kind))

        def bad_error_item(p):
            p["complete"] = False
            p["partial_reason"] = "budget"
            p["limit_status"] = {"hit": True, "kind": "response_bytes", "limit": 2097152, "used": 10}
            p["work"]["items_processed"] = 0
            p["work"]["successful_items"] = 0
            p["work"]["skipped_items"] = 2
            p["items"] = [{"index": i, "kind": it["kind"], "ok": False,
                           "error": {"error": "limit", "code": "batch_limit_exceeded", "retryable": True}}
                          for i, it in enumerate(p["items"])]
        cases.append(("invalid error item", bad_error_item))

        failures = []
        for name, fn in cases:
            finalize = name != "response_bytes field mismatch"
            exc = apply(fn, finalize=finalize)
            if exc.code != "context_batch_invalid":
                failures.append((name, exc.code, exc.message))
        self.assertEqual(failures, [])

    def test_legal_partial_context_batch_cannot_be_classified_correct(self):
        report = copy.deepcopy(self.report)
        task = next(t for t in report["tasks"] if t["id"] == "search_select_file_xref")
        old_sha = task["repeats"][0]["arms"]["context"]["exchanges"][1]["response_body_sha256"]
        old_body = report["raw_response_bodies"][old_sha]["body"]
        partial_raw = make_legal_partial_context_body(old_body)
        replace_raw_body_everywhere(report, old_sha, partial_raw)
        with self.assertRaises(V.VerifyError) as ctx:
            V.verify_report(report, self.tasks, self.corpus)
        self.assertIn(ctx.exception.code, {"evidence_mismatch", "context_batch_invalid"})

    # --- P1 raw response body binding / coordinated byte tamper -------------------
    def test_coordinated_byte_tamper_flipping_bytes_conclusion_rejected(self):
        def tamper(r):
            tid = "search_select_file_xref"
            task = next(t for t in r["tasks"] if t["id"] == tid)
            for rep in task["repeats"]:
                arm = rep["arms"]["http"]
                ex = arm["exchanges"][0]
                ex["response_body_bytes"] += 1000
                arm["response_body_bytes"] += 1000
                arm["request_body_bytes"] = sum(x["request_body_bytes"] for x in arm["exchanges"])
        # Update every derived byte aggregate/comparison/overall total so only raw-body binding can catch it.
        def tamper_with_accounting(r):
            tamper(r)
            recompute_report_derived(r)
        exc = self.mutate_and_expect(tamper_with_accounting)
        self.assertIn(exc.code, {"bytes_mismatch", "deterministic_response_mismatch", "evidence_mismatch"})
        # Also verify the tampered aggregate would flip the reported byte benefit.
        report = copy.deepcopy(self.report)
        tamper_with_accounting(report)
        comp = next(t for t in report["tasks"] if t["id"] == "search_select_file_xref")["aggregate"]["comparison"]
        self.assertTrue(comp["context_returns_fewer_response_bytes"])

    def test_raw_response_body_integrity_and_determinism_rejected(self):
        # Same SHA with different declared lengths across exchanges.
        def same_sha_diff_length(r):
            tid = "search_select_file_xref"
            task = next(t for t in r["tasks"] if t["id"] == tid)
            arm0 = task["repeats"][0]["arms"]["http"]
            arm1 = task["repeats"][1]["arms"]["http"]
            self.assertEqual(arm0["exchanges"][0]["response_body_sha256"], arm1["exchanges"][0]["response_body_sha256"])
            arm1["exchanges"][0]["response_body_bytes"] += 7
            arm1["response_body_bytes"] += 7
            recompute_report_derived(r)
        self.mutate_and_expect(same_sha_diff_length, "bytes_mismatch")

        # Same SHA key but body content changed (hash forgery / content inconsistency).
        def body_content_changed_same_sha(r):
            sha = self.tap(r)["exchanges"][0]["response_body_sha256"]
            entry = r["raw_response_bodies"][sha]
            if entry["encoding"] == "utf-8":
                entry["body"] = entry["body"].replace("{", "{ ", 1)
                raw = entry["body"].encode("utf-8")
                entry["bytes"] = len(raw)
            else:
                raise AssertionError("expected utf-8 response body")
            # sha key left unchanged: content/hash inconsistency must be rejected.
        self.mutate_and_expect(body_content_changed_same_sha, "bytes_mismatch")

        # Truncated / incomplete raw body.
        def body_truncated(r):
            sha = r["tasks"][0]["repeats"][0]["arms"]["http"]["exchanges"][0]["response_body_sha256"]
            entry = r["raw_response_bodies"][sha]
            entry["body"] = entry["body"][: max(1, len(entry["body"]) // 2)]
        self.mutate_and_expect(body_truncated, "bytes_mismatch")

        # Missing raw body.
        def body_missing(r):
            r["raw_response_bodies"].pop(r["tasks"][0]["repeats"][0]["arms"]["http"]["exchanges"][0]["response_body_sha256"])
        self.mutate_and_expect(body_missing)

        # Forged exchange response hash not in raw bodies.
        def hash_forged(r):
            self.tap(r)["exchanges"][0]["response_body_sha256"] = "0" * 64
        self.mutate_and_expect(hash_forged)

        # Raw body parsed fields must bind to structured observed evidence.
        def raw_body_observed_mismatch(r):
            arm = self.tap(r, arm="context")
            ex = arm["exchanges"][1]
            sha = ex["response_body_sha256"]
            entry = r["raw_response_bodies"][sha]
            parsed = json.loads(entry["body"])
            parsed["items"][0]["data"]["lines"][0] += " raw-tamper"
            raw = json.dumps(parsed, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
            new_sha = hashlib.sha256(raw).hexdigest()
            r["raw_response_bodies"][new_sha] = {"bytes": len(raw), "encoding": "utf-8", "body": raw.decode("utf-8")}
            ex["response_body_sha256"] = new_sha
            ex["response_body_bytes"] = len(raw)
            arm["response_body_bytes"] = sum(x["response_body_bytes"] for x in arm["exchanges"])
        self.mutate_and_expect(raw_body_observed_mismatch)

        # Deterministic same-pin same-request responses must not contradict each other.
        def deterministic_contradiction(r):
            http_search = self.tap(r)["exchanges"][0]
            ctx_search = self.tap(r, arm="context")["exchanges"][0]
            # Point the context search at a different existing raw body while keeping byte sums honest.
            other_sha = self.tap(r, arm="context")["exchanges"][1]["response_body_sha256"]
            other_len = self.tap(r, arm="context")["exchanges"][1]["response_body_bytes"]
            ctx_search["response_body_sha256"] = other_sha
            ctx_search["response_body_bytes"] = other_len
            arm = self.tap(r, arm="context")
            arm["response_body_bytes"] = sum(x["response_body_bytes"] for x in arm["exchanges"])
        self.mutate_and_expect(deterministic_contradiction, "deterministic_response_mismatch")

        # Non-canonical/whitespace-altered raw body is rejected even with matching self-consistent length/SHA-256.
        noncanonical = b'{"a": 1}'
        synth = {"raw_response_bodies": {hashlib.sha256(noncanonical).hexdigest(): {
            "bytes": len(noncanonical), "encoding": "utf-8", "body": noncanonical.decode("utf-8")}}}
        with self.assertRaises(V.VerifyError) as ctx:
            V._load_raw_response_bodies(synth)
        self.assertEqual(ctx.exception.code, "bytes_mismatch")

        # Legacy unbound #276 v1 schema must not be silently accepted as v2-bound.
        def legacy_v1_schema(r):
            r["schema"] = "openxref-agent-workflow-ab-benchmark-v1"
            r["raw_response_bodies"] = {}
        self.mutate_and_expect(legacy_v1_schema, "schema_error")

        # Private/host absolute paths in report/body leakage rejected.
        def host_path_leak(r):
            leak = ("ran from " + "C:" + "\\" + "Us" + "ers" + "\\" + "alice" + "\\" +
                    "App" + "Data" + "\\" + "Lo" + "cal" + "\\" + "Te" + "mp" + "\\secret")
            r["limitations"].append(leak)
        self.mutate_and_expect(host_path_leak, "host_path_rejected")

    # --- P2 timing contract / scheduling noise ---------------------------------
    def test_scheduling_noise_is_classified_and_forged_time_rejected(self):
        def incoherent_overhead_only(r):
            arm = self.tap(r)
            arm["workflow_overhead_ms"] = round(arm["workflow_overhead_ms"] + 50.0, 3)
        self.mutate_and_expect(incoherent_overhead_only, "timing_mismatch")

        def fake_extra_time_hidden_in_request(r):
            arm = self.tap(r)
            ex = arm["exchanges"][2]
            ex["ended_ms"] = round(ex["ended_ms"] + 50.0, 3)
            ex["duration_ms"] = round(ex["duration_ms"] + 50.0, 3)
            arm["phases"][1]["ended_ms"] = max(e["ended_ms"] for e in arm["exchanges"][1:])
            arm["phases"][1]["duration_ms"] = round(arm["phases"][1]["ended_ms"] - arm["phases"][1]["started_ms"], 3)
        self.mutate_and_expect(fake_extra_time_hidden_in_request, "timing_mismatch")

        def phase_completed_before_ended(r):
            arm = self.tap(r)
            arm["phases"][-1]["completed_ms"] = round(arm["phases"][-1]["ended_ms"] - 1.0, 3)
        self.mutate_and_expect(phase_completed_before_ended, "timing_mismatch")

        def phase_completion_latency_forged(r):
            arm = self.tap(r)
            arm["phases"][-1]["completion_latency_ms"] += 5.0
        self.mutate_and_expect(phase_completion_latency_forged, "timing_mismatch")

        def workflow_end_forged(r):
            arm = self.tap(r)
            arm["workflow_ended_ms"] = round(arm["task_ms"] + 1.0, 3)
        self.mutate_and_expect(workflow_end_forged, "timing_mismatch")

        def timing_quality_classification_forged(r):
            arm = self.tap(r)
            if arm["timing_quality"]["classification"] == "normal":
                arm["timing_quality"]["classification"] = "noisy_scheduling"
            else:
                arm["timing_quality"]["classification"] = "normal"
        self.mutate_and_expect(timing_quality_classification_forged, "timing_mismatch")

        def aggregate_timing_quality_forged(r):
            arm = self.tap(r)
            arm["timing_quality"]["classification"] = ("noisy_scheduling" if arm["timing_quality"]["classification"] == "normal" else "normal")
        self.mutate_and_expect(aggregate_timing_quality_forged, "timing_mismatch")

        def noisy_with_forged_sample(r):
            arm = self.tap(r)
            arm["workflow_overhead_ms"] = round(arm["workflow_overhead_ms"] + 68.583, 3)
            arm["task_ms"] = round(arm["task_ms"] + 68.583, 3)
            arm["workflow_ended_ms"] = arm["task_ms"]
            recompute_report_derived(r)
            # Now tamper the aggregate noisy count/flag while arm result remains honest.
            r["tasks"][0]["aggregate"]["arms"]["http"]["timing_quality"]["noisy_samples"] = 0
        self.mutate_and_expect(noisy_with_forged_sample, "aggregate_mismatch")


class CliBoundaryTest(unittest.TestCase):
    def _dummy_binary(self, tmp: str) -> Path:
        dummy = Path(tmp) / "dummy-xref.bin"
        dummy.write_bytes(b"not executed by CLI boundary checks\n")
        return dummy

    def test_verifier_cli_real_report_and_legacy_160(self):
        ok = subprocess.run([sys.executable, str(VERIFIER_PATH), "--report", str(REPORT_PATH)],
                            capture_output=True, text=True, timeout=60)
        self.assertEqual(ok.returncode, 0, ok.stderr)
        payload = json.loads(ok.stdout)
        self.assertTrue(payload["ok"])
        self.assertEqual(payload["mode"], "agent_workflow_ab")
        legacy = subprocess.run([sys.executable, str(VERIFIER_PATH), "--report", str(OLD_REPORT_PATH)],
                                capture_output=True, text=True, timeout=60)
        self.assertEqual(legacy.returncode, 0, legacy.stderr)
        legacy_payload = json.loads(legacy.stdout)
        self.assertTrue(legacy_payload["ok"])
        self.assertEqual(legacy_payload["mode"], "historical_160_compat")
        with tempfile.TemporaryDirectory() as tmp:
            bad = json.loads(REPORT_PATH.read_text(encoding="utf-8"))
            bad["tasks"].pop()
            bad_path = Path(tmp) / "bad.json"
            bad_path.write_text(json.dumps(bad), encoding="utf-8")
            failed = subprocess.run([sys.executable, str(VERIFIER_PATH), "--report", str(bad_path)],
                                    capture_output=True, text=True, timeout=60)
            self.assertNotEqual(failed.returncode, 0)
            self.assertFalse(json.loads(failed.stdout)["ok"])
            tampered = json.loads(REPORT_PATH.read_text(encoding="utf-8"))
            task = next(t for t in tampered["tasks"] if t["id"] == "search_select_file_xref")
            old_sha = task["repeats"][0]["arms"]["context"]["exchanges"][1]["response_body_sha256"]
            old_body = tampered["raw_response_bodies"][old_sha]["body"]
            tampered_body = old_body.replace('"complete":true', '"complete":false', 1).replace(
                '"limit_status":{"hit":false', '"limit_status":{"hit":true', 1)
            self.assertEqual(len(tampered_body.encode("utf-8")), len(old_body.encode("utf-8")))
            replace_raw_body_everywhere(tampered, old_sha, tampered_body.encode("utf-8"))
            tampered_path = Path(tmp) / "context-envelope-tampered.json"
            tampered_path.write_text(json.dumps(tampered), encoding="utf-8")
            envelope_failed = subprocess.run([sys.executable, str(VERIFIER_PATH), "--report", str(tampered_path)],
                                             capture_output=True, text=True, timeout=60)
            self.assertNotEqual(envelope_failed.returncode, 0)
            envelope_payload = json.loads(envelope_failed.stdout)
            self.assertFalse(envelope_payload["ok"])
            self.assertEqual(envelope_payload["error"]["code"], "context_batch_invalid")
            missing = subprocess.run([sys.executable, str(VERIFIER_PATH), "--report", str(Path(tmp) / "absent.json")],
                                     capture_output=True, text=True, timeout=60)
            self.assertNotEqual(missing.returncode, 0)
            self.assertEqual(json.loads(missing.stdout)["error"]["code"], "input_error")

    def test_bench_cli_refuses_existing_output_and_dangling_symlink(self):
        with tempfile.TemporaryDirectory() as tmp:
            dummy = self._dummy_binary(tmp)
            existing = Path(tmp) / "existing.json"
            existing.write_text("keep-me\n", encoding="utf-8")
            result = subprocess.run([sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--corpus", tmp, "--out", str(existing)],
                                    capture_output=True, text=True, timeout=60)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep-me\n")
            payload = json.loads(result.stdout)
            self.assertEqual(payload["error"]["code"], "output_exists")

            missing_target = Path(tmp) / "missing-target.json"
            dangling = Path(tmp) / "dangling.json"
            try:
                dangling.symlink_to(missing_target.name)
            except (OSError, NotImplementedError) as exc:
                self.skipTest(f"symlink creation unavailable: {exc}")
            second = subprocess.run([sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--corpus", tmp, "--out", str(dangling)],
                                    capture_output=True, text=True, timeout=60)
            self.assertNotEqual(second.returncode, 0)
            self.assertEqual(json.loads(second.stdout)["error"]["code"], "output_symlink")
            self.assertFalse(missing_target.exists())

    def test_bench_cli_rejects_invalid_repeats_missing_corpus_and_parent(self):
        with tempfile.TemporaryDirectory() as tmp:
            dummy = self._dummy_binary(tmp)
            bad_repeats = subprocess.run([sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--fetch", "--repeats", "2"],
                                         capture_output=True, text=True, timeout=60)
            self.assertNotEqual(bad_repeats.returncode, 0)
            self.assertEqual(json.loads(bad_repeats.stdout)["error"]["code"], "invalid_argument")
            missing_corpus = subprocess.run([sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--out", str(Path(tmp) / "new.json")],
                                            capture_output=True, text=True, timeout=60)
            self.assertNotEqual(missing_corpus.returncode, 0)
            self.assertEqual(json.loads(missing_corpus.stdout)["error"]["code"], "corpus_required")
            missing_parent = subprocess.run([sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--corpus", tmp,
                                             "--out", str(Path(tmp) / "absent" / "new.json")],
                                            capture_output=True, text=True, timeout=60)
            self.assertNotEqual(missing_parent.returncode, 0)
            self.assertEqual(json.loads(missing_parent.stdout)["error"]["code"], "output_parent_missing")
            missing_binary = subprocess.run([sys.executable, str(BENCH_PATH), "--binary", str(Path(tmp) / "no-such.exe"),
                                             "--corpus", tmp, "--out", str(Path(tmp) / "new2.json")],
                                            capture_output=True, text=True, timeout=60)
            self.assertNotEqual(missing_binary.returncode, 0)
            self.assertEqual(json.loads(missing_binary.stdout)["error"]["code"], "binary_not_found")


if __name__ == "__main__":
    unittest.main(verbosity=2)
