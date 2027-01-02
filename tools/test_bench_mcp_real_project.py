#!/usr/bin/env python3
"""Unit, CLI boundary and verifier negative-control tests for #160 MCP real-project benchmark."""

from __future__ import annotations

import copy
import http.client
import http.server
import importlib.util
import json
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
TASKS_PATH = TOOLS / "real-project-mcp-workflow.tasks.json"
CORPUS_MANIFEST_PATH = ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"
ARTIFACT_PATH = ROOT / "docs" / "data" / "mcp-real-project-linux-v6.12-8dfdec5.results.json"
VERIFIER_PATH = TOOLS / "verify_mcp_real_project_report.py"
BENCH_PATH = TOOLS / "bench-mcp-real-project.py"

spec = importlib.util.spec_from_file_location("verify_mcp_real_project_report", VERIFIER_PATH)
assert spec is not None and spec.loader is not None
V = importlib.util.module_from_spec(spec)
spec.loader.exec_module(V)

bench_spec = importlib.util.spec_from_file_location("bench_mcp_real_project", BENCH_PATH)
assert bench_spec is not None and bench_spec.loader is not None
B = importlib.util.module_from_spec(bench_spec)
bench_spec.loader.exec_module(B)


class TaskManifestTest(unittest.TestCase):
    def setUp(self):
        self.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        self.corpus = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))

    def test_manifest_matches_pinned_real_public_corpus(self):
        V.validate_manifest(self.tasks, self.corpus)
        self.assertEqual(len(self.tasks["tasks"]), 7)
        self.assertEqual([t["id"] for t in self.tasks["tasks"]], V.EXPECTED_TASK_IDS)
        self.assertEqual(self.tasks["corpus"]["repository"], "torvalds/linux")
        self.assertEqual(self.tasks["corpus"]["commit"], "adc218676eef25575469234709c2d87185ca223a")
        self.assertEqual(self.tasks["corpus"]["tag"], "v6.12")
        self.assertEqual(self.tasks["corpus"]["file_count"], 7)
        self.assertEqual(self.tasks["corpus"]["total_bytes"], 801013)
        self.assertEqual(self.tasks["corpus"]["digest_sha256"], "fdcaa89fe26e298babbce094a596b5930b7d0e2f63c63848bfab6e87cc974d06")
        extra = self.tasks["corpus"]["generation_b_extra_file"]
        self.assertEqual(extra["path"], "kernel/sched/rt.c")
        self.assertEqual(extra["bytes"], 71618)
        self.assertEqual(extra["sha256"], "7ce06c71ee32631462e305b2055db6add0d31bc278a50f0ab05fa77ed2d1fcb1")
        self.assertIn("C source", self.tasks["corpus"]["language_coverage"])
        self.assertIn("L1", self.tasks["corpus"]["language_coverage"])

    def test_frozen_truth_is_independent_and_internally_consistent(self):
        by_id = {t["id"]: t for t in self.tasks["tasks"]}
        w1 = by_id["prefix_location_file_refs_chain"]["truth"]
        u = w1["location"]["utf16"]
        self.assertEqual(u["line_text"][u["start_character"]:u["end_character"]], "sugov_update_single_freq")
        self.assertEqual(V.sha256_text(u["line_text"]), u["line_sha256"])
        self.assertEqual(u["line0"] + 1, u["line1"])
        self.assertEqual([r["line1"] for r in w1["refs"]["refs"]], [445, 853])
        self.assertEqual(w1["refs"]["page1"]["next_offset"], 1)
        self.assertIsNone(w1["refs"]["page2"]["next_cursor"])
        cb = w1["context_batch"]
        self.assertEqual(cb["items"][1], {"kind": "refs", "symbol_id_selector": "selected_symbol_id", "limit": 20})
        self.assertEqual(cb["limits"], {"complete": True, "successful_items": 2, "failed_items": 0, "items_requested": 2, "items_processed": 2, "skipped_items": 0})
        self.assertIn("unsupported", cb["note"].lower())

        w2 = by_id["ambiguous_conditional_definitions"]
        self.assertEqual(w2["expected_status"], "partial")
        self.assertEqual(w2["expected_classification"], "partial_ambiguous_l1")
        self.assertEqual(w2["truth"]["expected_candidate_count"], 2)
        self.assertEqual(sorted(loc["raw_line1"] for loc in w2["truth"]["locations"]), [4824, 5235])
        for loc in w2["truth"]["locations"]:
            u2 = loc["utf16"]
            self.assertEqual(u2["line_text"][u2["start_character"]:u2["end_character"]], "update_load_avg")
            self.assertEqual(V.sha256_text(u2["line_text"]), u2["line_sha256"])
        self.assertEqual(w2["truth"]["xref_call"]["status"], "ambiguous")

        w3 = by_id["full_text_search_and_context_batch"]["truth"]
        self.assertEqual(w3["search"]["q"], "detach_tasks")
        self.assertEqual(len(w3["search"]["hits"]), 7)
        self.assertEqual(V.sha256_json(w3["search"]["hits"]), w3["search"]["hits_sha256"])
        self.assertEqual(w3["context"]["supported_context_items_exercised"], ["file", "xref"])
        self.assertIn("does not merge unsupported tools", w3["context"]["note"])

        w4 = by_id["stored_relationships_l1_absence"]["truth"]
        self.assertEqual(w4["edges"], [])
        self.assertIsNone(w4["coverage"]["active_origin"])
        self.assertEqual(w4["coverage"]["by_origin"], [])
        self.assertEqual(w4["coverage"]["uncovered_snapshot_files"], 7)

        w5 = by_id["no_hit_unresolved_and_prefix_empty"]["truth"]
        self.assertEqual(w5["search"]["hits"], [])
        self.assertEqual(w5["prefix"]["entries"], [])
        self.assertEqual(w5["xref_unresolved"]["status"], "unresolved")

        w6 = by_id["declaration_definition_l1_gap"]
        self.assertEqual(w6["expected_status"], "partial")
        self.assertEqual(w6["expected_classification"], "partial_declaration_definition_l1_gap")
        self.assertEqual(w6["truth"]["refs_by_role"]["definition"]["references"], [])
        self.assertEqual(len(w6["truth"]["refs_by_role"]["declaration"]["references"]), 1)
        self.assertTrue(w6["truth"]["xref_call"]["definition_is_null"])

        w7 = by_id["wrong_pin_dirty_and_generation_isolation"]["truth"]
        self.assertEqual(w7["wrong_pin_error"]["code"], "snapshot_mismatch")
        self.assertFalse(w7["wrong_pin_error"]["retryable"])
        self.assertEqual(w7["dirty_file"]["code"], "not_found")
        self.assertEqual(w7["dirty_file"]["http_status"], 404)
        gb = w7["generation_b"]
        self.assertEqual([h["start_line"] for h in gb["search"]["hits"]], [1705, 1729])
        self.assertEqual(gb["a_search_rt_symbol_hits"], 0)
        self.assertTrue(gb["a_server_rt_file_404"])
        self.assertTrue(gb["a_server_b_pin_mismatch"])
        self.assertTrue(gb["expected_b_has_a_pin_mismatch"])

    def test_manifest_truth_hashes_catch_tampering(self):
        tampered = copy.deepcopy(self.tasks)
        next(t for t in tampered["tasks"] if t["id"] == "prefix_location_file_refs_chain")["truth"]["context_batch"]["refs_limit"] = 10
        with self.assertRaises(V.VerifyError) as ctx:
            V.validate_manifest(tampered, self.corpus)
        self.assertEqual(ctx.exception.code, "truth_mismatch")

        tampered = copy.deepcopy(self.tasks)
        next(t for t in tampered["tasks"] if t["id"] == "prefix_location_file_refs_chain")["truth"]["location"]["utf16"]["line_text"] += " tampered"
        with self.assertRaises(V.VerifyError) as ctx2:
            V.validate_manifest(tampered, self.corpus)
        self.assertEqual(ctx2.exception.code, "truth_mismatch")

        tampered = copy.deepcopy(self.tasks)
        next(t for t in tampered["tasks"] if t["id"] == "full_text_search_and_context_batch")["truth"]["search"]["hits"][0]["text"] = "fake"
        with self.assertRaises(V.VerifyError) as ctx3:
            V.validate_manifest(tampered, self.corpus)
        self.assertEqual(ctx3.exception.code, "truth_mismatch")

        tampered = copy.deepcopy(self.tasks)
        tampered["corpus"]["digest_sha256"] = "0" * 64
        with self.assertRaises(V.VerifyError) as ctx4:
            V.validate_manifest(tampered, self.corpus)
        self.assertEqual(ctx4.exception.code, "corpus_mismatch")


class RecordingProxyAccountingTest(unittest.TestCase):
    RESPONSE_BODY = b'{"ok":true,"marker":"recording-proxy-atomic-commit"}'
    RESPONSE_CONTENT_TYPE = "application/json; charset=utf-8"

    def _start_target(self, received):
        body = self.RESPONSE_BODY
        content_type = self.RESPONSE_CONTENT_TYPE

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt, *args):
                pass

            def do_POST(self):
                length = int(self.headers.get("Content-Length", "0") or "0")
                request_body = self.rfile.read(length) if length else b""
                received.append({
                    "method": self.command,
                    "path": self.path,
                    "content_type": self.headers.get("Content-Type"),
                    "accept": self.headers.get("Accept"),
                    "body": request_body,
                })
                self.send_response(200)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)
                self.close_connection = True

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        server.daemon_threads = True
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        return server, thread

    @staticmethod
    def _stop_target(server, thread):
        try:
            server.shutdown()
        finally:
            try:
                server.server_close()
            finally:
                thread.join(timeout=5)

    @staticmethod
    def _start_disconnecting_target():
        listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        listener.settimeout(0.2)
        port = listener.getsockname()[1]
        stop = threading.Event()

        def serve():
            while not stop.is_set():
                try:
                    conn, _ = listener.accept()
                except socket.timeout:
                    continue
                except OSError:
                    break
                try:
                    conn.close()
                except OSError:
                    pass

        thread = threading.Thread(target=serve, daemon=True)
        thread.start()

        def stop_target():
            stop.set()
            try:
                listener.close()
            except OSError:
                pass
            thread.join(timeout=5)

        return port, stop_target

    def _run_with_delayed_proxy_writer(self, proxy, predicate, request):
        body_written = threading.Event()
        release_writer = threading.Event()
        writer_returned = threading.Event()
        original_write = socketserver._SocketWriter.write

        def gated_write(writer, data):
            result = original_write(writer, data)
            try:
                local_port = writer._sock.getsockname()[1]
            except OSError:
                local_port = None
            if local_port == proxy.port and predicate(bytes(data)):
                body_written.set()
                release_writer.wait(timeout=5)
                writer_returned.set()
            return result

        conn = None
        socketserver._SocketWriter.write = gated_write
        try:
            conn = http.client.HTTPConnection("127.0.0.1", proxy.port, timeout=5)
            status, response_body = request(conn)
            # The real socket already delivered the complete response body, but
            # the handler's writer has not returned yet (release_writer is unset).
            self.assertTrue(body_written.wait(timeout=5), "proxy did not write a response body")
            self.assertFalse(release_writer.is_set())
            self.assertFalse(writer_returned.is_set())
            snapshot_before_release = proxy.snapshot()
            release_writer.set()
            self.assertTrue(writer_returned.wait(timeout=5), "delayed proxy writer did not return")
            snapshot_after_release = proxy.snapshot()
            return status, response_body, snapshot_before_release, snapshot_after_release
        finally:
            release_writer.set()
            if body_written.is_set():
                writer_returned.wait(timeout=5)
            if conn is not None:
                conn.close()
            socketserver._SocketWriter.write = original_write

    def test_recording_proxy_commits_finalized_record_before_writer_returns(self):
        received = []
        target, target_thread = self._start_target(received)
        target_port = target.server_address[1]
        proxy = None
        try:
            proxy = B.RecordingProxy(f"http://127.0.0.1:{target_port}", timeout=5)
            path = "/api/v1/context?probe=atomic-record"
            request_body = b'{"probe":"atomic-record"}'

            def request(conn):
                conn.request(
                    "POST",
                    path,
                    body=request_body,
                    headers={"Content-Type": "application/json", "Accept": "application/json"},
                )
                response = conn.getresponse()
                return response.status, response.read()

            status, response_body, before, after = self._run_with_delayed_proxy_writer(
                proxy,
                lambda data: data == self.RESPONSE_BODY,
                request,
            )
            self.assertEqual(status, 200)
            self.assertEqual(response_body, self.RESPONSE_BODY)
            expected_record = {
                "method": "POST",
                "path": path,
                "request_body_bytes": len(request_body),
                "status": 200,
                "response_body_bytes": len(self.RESPONSE_BODY),
                "content_type": self.RESPONSE_CONTENT_TYPE,
            }
            # Old code appended in finally after wfile.write() returned, so this
            # snapshot was [] while the delayed writer was still blocked.
            self.assertEqual(before, [expected_record])
            self.assertEqual(after, [expected_record])
            self.assertEqual(len(received), 1)
            self.assertEqual(received[0]["method"], "POST")
            self.assertEqual(received[0]["path"], path)
            self.assertEqual(received[0]["content_type"], "application/json")
            self.assertEqual(received[0]["accept"], "application/json")
            self.assertEqual(received[0]["body"], request_body)
        finally:
            if proxy is not None:
                proxy.stop()
            self._stop_target(target, target_thread)

    def test_recording_proxy_commits_typed_502_record_before_writer_returns(self):
        target_port, stop_target = self._start_disconnecting_target()
        proxy = None
        try:
            proxy = B.RecordingProxy(f"http://127.0.0.1:{target_port}", timeout=5)
            path = "/api/v1/workspace?snapshot_id=gen-proxy-502"

            def request(conn):
                conn.request("GET", path, headers={"Accept": "application/json"})
                response = conn.getresponse()
                return response.status, response.read()

            status, response_body, before, after = self._run_with_delayed_proxy_writer(
                proxy,
                lambda data: data.startswith(b'{"error": "proxy forwarding failed:'),
                request,
            )
            self.assertEqual(status, 502)
            payload = json.loads(response_body.decode("utf-8"))
            self.assertEqual(payload["code"], "internal")
            self.assertIs(payload["retryable"], False)
            self.assertIn("proxy forwarding failed", payload["error"])
            expected_record = {
                "method": "GET",
                "path": path,
                "request_body_bytes": 0,
                "status": 502,
                "response_body_bytes": len(response_body),
                "content_type": "application/json",
            }
            # Old code appended only after writing the typed 502 body returned.
            self.assertEqual(before, [expected_record])
            self.assertEqual(after, [expected_record])
        finally:
            if proxy is not None:
                proxy.stop()
            stop_target()


class ReportVerifierNegativeControlTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not ARTIFACT_PATH.exists():
            raise unittest.SkipTest(f"artifact missing: {ARTIFACT_PATH}")
        cls.tasks = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
        cls.corpus_manifest = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))
        cls.report = json.loads(ARTIFACT_PATH.read_text(encoding="utf-8"))

    def mutate_and_expect(self, mutate, expected_code):
        report = copy.deepcopy(self.report)
        mutate(report)
        with self.assertRaises(V.VerifyError) as ctx:
            V.verify_report(report, self.tasks, self.corpus_manifest)
        self.assertEqual(ctx.exception.code, expected_code, ctx.exception.message)

    def test_real_artifact_passes_verification(self):
        result = V.verify_report(self.report, self.tasks, self.corpus_manifest)
        self.assertTrue(result["ok"])
        self.assertEqual(result["status"], "success")
        self.assertEqual(result["task_count"], 7)
        self.assertEqual(result["success_tasks"], 5)
        self.assertEqual(result["partial_tasks"], 2)
        self.assertEqual(result["checked_repeats"], 21)
        self.assertFalse(result["binary_dirty"])
        self.assertEqual(result["sdk_version"], "1.27.0")
        self.assertEqual(result["corpus_commit"], "adc218676eef25575469234709c2d87185ca223a")
        self.assertNotEqual(result["pin_a"], result["pin_b"])
        self.assertEqual(self.report["sdk"]["session_setup"]["a"]["tools_listed"], 10)
        self.assertEqual(self.report["sdk"]["session_setup"]["b"]["tools_listed"], 10)
        self.assertEqual(self.report["context_merge_coverage"]["supported_item_kinds_exercised"], ["file", "refs", "xref", "relationships"])

    # --- task set / pins -------------------------------------------------
    def test_missing_task_rejected(self):
        def mutate(r):
            r["tasks"].pop()
        self.mutate_and_expect(mutate, "task_set_mismatch")

    def test_extra_or_duplicate_task_rejected(self):
        def mutate(r):
            r["tasks"].append(copy.deepcopy(r["tasks"][0]))
        self.mutate_and_expect(mutate, "task_set_mismatch")

    def test_wrong_observed_pin_rejected(self):
        def mutate(r):
            r["tasks"][0]["repeats"][0]["observed"]["pin"] = "gen-wrong-pin-negative-control"
        self.mutate_and_expect(mutate, "pin_mismatch")

    def test_wrong_index_pins_rejected(self):
        def equal(r):
            r["index"]["pin_b"] = r["index"]["pin_a"]
        self.mutate_and_expect(equal, "pin_mismatch")

        def tampered(r):
            r["index"]["pin_a"] = "gen-other-negative-control"
        self.mutate_and_expect(tampered, "pin_mismatch")

    def test_missing_explicit_snapshot_id_in_call_rejected(self):
        def mutate(r):
            del r["tasks"][0]["repeats"][0]["metrics"]["sdk_calls"][0]["arguments"]["snapshot_id"]
        self.mutate_and_expect(mutate, "pin_mismatch")

    def test_w7_wrong_pin_sdk_call_arguments_rejected(self):
        def mutate(r):
            r["tasks"][6]["repeats"][0]["metrics"]["sdk_calls"][0]["arguments"]["snapshot_id"] = r["index"]["pin_a"]
        self.mutate_and_expect(mutate, "evidence_mismatch")

    # --- per-task evidence ----------------------------------------------
    def test_w1_wrong_location_and_refs_evidence_rejected(self):
        def loc(r):
            r["tasks"][0]["repeats"][0]["observed"]["location"]["utf16"]["line_text"] += " tampered"
        self.mutate_and_expect(loc, "evidence_mismatch")

        def refs(r):
            r["tasks"][0]["repeats"][0]["observed"]["refs"]["references"][0]["start_byte"] += 1
        self.mutate_and_expect(refs, "evidence_mismatch")

        def page2_cursor(r):
            del r["tasks"][0]["repeats"][0]["metrics"]["sdk_calls"][4]["arguments"]["cursor"]
        self.mutate_and_expect(page2_cursor, "evidence_mismatch")

    def test_w1_context_batch_evidence_rejected(self):
        def file_lines(r):
            r["tasks"][0]["repeats"][0]["observed"]["context_batch"]["items_response"][0]["lines"][0] += "x"
        self.mutate_and_expect(file_lines, "evidence_mismatch")

        def refs_lines(r):
            r["tasks"][0]["repeats"][0]["observed"]["context_batch"]["items_response"][1]["references"][0]["line0"] += 1
        self.mutate_and_expect(refs_lines, "evidence_mismatch")

        def not_complete(r):
            r["tasks"][0]["repeats"][0]["observed"]["context_batch"]["complete"] = False
        self.mutate_and_expect(not_complete, "evidence_mismatch")

        def call_items(r):
            r["tasks"][0]["repeats"][0]["metrics"]["sdk_calls"][6]["arguments"]["items"][1]["limit"] = 5
        self.mutate_and_expect(call_items, "evidence_mismatch")

    def test_w1_call_sequence_rejected(self):
        def swap(r):
            calls = r["tasks"][0]["repeats"][0]["metrics"]["sdk_calls"]
            calls[2]["name"], calls[3]["name"] = calls[3]["name"], calls[2]["name"]
        self.mutate_and_expect(swap, "evidence_mismatch")

    def test_sdk_call_arguments_must_match_truth_and_observed_evidence(self):
        def prefix_arg(r):
            r["tasks"][0]["repeats"][0]["metrics"]["sdk_calls"][0]["arguments"]["prefix"] = "NO_SUCH_PREFIX"
        self.mutate_and_expect(prefix_arg, "evidence_mismatch")

        def file_path_arg(r):
            r["tasks"][0]["repeats"][0]["metrics"]["sdk_calls"][2]["arguments"]["path"] = "kernel/sched/nonexistent.c"
        self.mutate_and_expect(file_path_arg, "evidence_mismatch")

        def search_q_arg(r):
            r["tasks"][2]["repeats"][0]["metrics"]["sdk_calls"][0]["arguments"]["q"] = "wrong_query"
        self.mutate_and_expect(search_q_arg, "evidence_mismatch")

        def location_sid_arg(r):
            r["tasks"][1]["repeats"][0]["metrics"]["sdk_calls"][1]["arguments"]["symbol_id"] = 999999
        self.mutate_and_expect(location_sid_arg, "evidence_mismatch")

        def xref_point_arg(r):
            r["tasks"][5]["repeats"][0]["metrics"]["sdk_calls"][5]["arguments"]["line"] = 0
        self.mutate_and_expect(xref_point_arg, "evidence_mismatch")

        def dirty_path_arg(r):
            r["tasks"][6]["repeats"][0]["metrics"]["sdk_calls"][4]["arguments"]["path"] = "kernel/sched/other.c"
        self.mutate_and_expect(dirty_path_arg, "evidence_mismatch")

        def cursor_value(r):
            p1 = r["tasks"][0]["repeats"][0]["observed"]["refs"]["pages"][0]
            p1["next_cursor"] = "tampered-cursor"
        self.mutate_and_expect(cursor_value, "evidence_mismatch")

    def test_per_call_http_bytes_must_match_unique_exchange(self):
        def swap_response_bytes(r):
            calls = r["tasks"][0]["repeats"][0]["metrics"]["sdk_calls"]
            calls[0]["http_response_body_bytes"], calls[1]["http_response_body_bytes"] = calls[1]["http_response_body_bytes"], calls[0]["http_response_body_bytes"]
        self.mutate_and_expect(swap_response_bytes, "bytes_mismatch")

        def swap_request_bytes(r):
            calls = r["tasks"][0]["repeats"][0]["metrics"]["sdk_calls"]
            assert calls[0]["http_request_body_bytes"] != calls[6]["http_request_body_bytes"]
            calls[0]["http_request_body_bytes"], calls[6]["http_request_body_bytes"] = calls[6]["http_request_body_bytes"], calls[0]["http_request_body_bytes"]
        self.mutate_and_expect(swap_request_bytes, "bytes_mismatch")

        def effective_bytes(r):
            r["tasks"][0]["repeats"][0]["metrics"]["sdk_calls"][0]["effective_data_bytes"] += 1
        self.mutate_and_expect(effective_bytes, "bytes_mismatch")

    def test_recorded_exchange_query_and_direct_validation_bound_to_call(self):
        def sdk_query(r):
            ex = r["tasks"][0]["repeats"][0]["metrics"]["http"]["exchanges"][0]
            ex["path"] = ex["path"].replace("prefix=sugov_update_single_freq", "prefix=NO_SUCH_PREFIX")
        self.mutate_and_expect(sdk_query, "evidence_mismatch")

        def direct_cursor_query(r):
            ex = r["tasks"][0]["repeats"][0]["metrics"]["validation_http"]["a"]["exchanges"][4]
            self.assertNotEqual(ex["path"], "")
            ex["path"] = ex["path"].split("&cursor=")[0]
        self.mutate_and_expect(direct_cursor_query, "evidence_mismatch")

        def direct_bytes_swap(r):
            exs = r["tasks"][0]["repeats"][0]["metrics"]["validation_http"]["a"]["exchanges"]
            assert exs[0]["response_body_bytes"] != exs[1]["response_body_bytes"]
            exs[0]["response_body_bytes"], exs[1]["response_body_bytes"] = exs[1]["response_body_bytes"], exs[0]["response_body_bytes"]
        self.mutate_and_expect(direct_bytes_swap, "bytes_mismatch")

    def test_w2_partial_or_guessed_candidate_rejected(self):
        def forged_success(r):
            r["tasks"][1]["status"] = "success"
            r["tasks"][1]["classification"] = "success"
            for rep in r["tasks"][1]["repeats"]:
                rep["status"] = "success"
                rep["classification"] = "success"
        self.mutate_and_expect(forged_success, "task_status_mismatch")

        def auto_selected(r):
            r["tasks"][1]["repeats"][0]["observed"]["auto_selected"] = True
        self.mutate_and_expect(auto_selected, "evidence_mismatch")

        def guessed_primary(r):
            r["tasks"][1]["repeats"][0]["observed"]["xref_call"]["primary_symbol_id"] = 123
        self.mutate_and_expect(guessed_primary, "evidence_mismatch")

    def test_w3_search_or_context_evidence_rejected(self):
        def hits(r):
            r["tasks"][2]["repeats"][0]["observed"]["search"]["hits"][0]["text"] += "x"
        self.mutate_and_expect(hits, "evidence_mismatch")

        def context_definition(r):
            r["tasks"][2]["repeats"][0]["observed"]["context"]["items_response"][1]["data"]["targets"][0]["definition"]["start_byte"] += 1
        self.mutate_and_expect(context_definition, "evidence_mismatch")

    def test_w4_fabricated_relationship_or_unknown_scope_rejected(self):
        def edge(r):
            r["tasks"][3]["repeats"][0]["observed"]["edges"].append({"kind": "call"})
        self.mutate_and_expect(edge, "evidence_mismatch")

        def scope(r):
            r["tasks"][3]["repeats"][0]["observed"]["semantic_relationships_scope"] = "complete_semantic_graph"
        self.mutate_and_expect(scope, "evidence_mismatch")

    def test_w5_fabricated_hit_or_resolved_xref_rejected(self):
        def hit(r):
            r["tasks"][4]["repeats"][0]["observed"]["search"]["hits"].append({"path": "fake.c"})
        self.mutate_and_expect(hit, "evidence_mismatch")

        def resolved(r):
            r["tasks"][4]["repeats"][0]["observed"]["xref_unresolved"]["status"] = "resolved"
        self.mutate_and_expect(resolved, "evidence_mismatch")

    def test_w6_forged_definition_or_refs_rejected(self):
        def defn(r):
            r["tasks"][5]["repeats"][0]["observed"]["xref_call"]["definition_is_null"] = False
        self.mutate_and_expect(defn, "evidence_mismatch")

        def extra_ref(r):
            r["tasks"][5]["repeats"][0]["observed"]["refs_by_role"]["definition"]["references"].append({"path": "fake.c"})
        self.mutate_and_expect(extra_ref, "evidence_mismatch")

        def forged_success(r):
            r["tasks"][5]["status"] = "success"
            for rep in r["tasks"][5]["repeats"]:
                rep["status"] = "success"
        self.mutate_and_expect(forged_success, "task_status_mismatch")

    def test_w7_wrong_pin_dirty_and_generation_evidence_rejected(self):
        def wrong_pin_status(r):
            r["tasks"][6]["repeats"][0]["observed"]["wrong_pin_calls"][0]["http_status"] = 200
        self.mutate_and_expect(wrong_pin_status, "evidence_mismatch")

        def wrong_pin_code(r):
            r["tasks"][6]["repeats"][0]["observed"]["wrong_pin_calls"][0]["code"] = "internal"
        self.mutate_and_expect(wrong_pin_code, "evidence_mismatch")

        def dirty_leak(r):
            r["tasks"][6]["repeats"][0]["observed"]["dirty_fair_window"]["lines"][-1] += " DIRTY_LIVE_ONLY_MCP_BENCH_51d7"
        self.mutate_and_expect(dirty_leak, "evidence_mismatch")

        def dirty_flag(r):
            r["tasks"][6]["repeats"][0]["observed"]["dirty_fair_window"]["dirty_marker_absent"] = False
        self.mutate_and_expect(dirty_flag, "evidence_mismatch")

        def dirty_search(r):
            r["tasks"][6]["repeats"][0]["observed"]["dirty_search"]["hits"].append({"path": "kernel/sched/dirty_live_only_mcp_bench.c"})
        self.mutate_and_expect(dirty_search, "evidence_mismatch")

        def gen_b_hit(r):
            r["tasks"][6]["repeats"][0]["observed"]["generation_b"]["search"]["hits"][0]["text"] += "x"
        self.mutate_and_expect(gen_b_hit, "evidence_mismatch")

        def gen_leak(r):
            r["tasks"][6]["repeats"][0]["observed"]["generation_b"]["a_search_rt_hits"] = 1
        self.mutate_and_expect(gen_leak, "evidence_mismatch")

        def cross_pin(r):
            r["tasks"][6]["repeats"][0]["observed"]["generation_b"]["b_pin_on_a_code"] = "ok"
        self.mutate_and_expect(cross_pin, "evidence_mismatch")

        def sdk_error_flip(r):
            r["tasks"][6]["repeats"][0]["metrics"]["sdk_calls"][0]["is_error"] = False
        self.mutate_and_expect(sdk_error_flip, "evidence_mismatch")

        def sdk_error_code(r):
            r["tasks"][6]["repeats"][0]["metrics"]["sdk_calls"][0]["error_code"] = "internal"
        self.mutate_and_expect(sdk_error_code, "evidence_mismatch")

    # --- counts / bytes / routes ----------------------------------------
    def test_http_count_and_byte_mismatches_rejected(self):
        def count(r):
            r["tasks"][0]["repeats"][0]["metrics"]["http"]["requests"] += 1
        self.mutate_and_expect(count, "http_count_mismatch")

        def body_sum(r):
            r["tasks"][0]["repeats"][0]["metrics"]["http"]["exchanges"][1]["response_body_bytes"] += 7
        self.mutate_and_expect(body_sum, "http_count_mismatch")

        def call_http_requests(r):
            r["tasks"][0]["repeats"][0]["metrics"]["sdk_calls"][0]["http_requests"] = 2
        self.mutate_and_expect(call_http_requests, "count_mismatch")

        def call_http_bytes(r):
            r["tasks"][0]["repeats"][0]["metrics"]["sdk_calls"][1]["http_response_body_bytes"] += 1
        self.mutate_and_expect(call_http_bytes, "bytes_mismatch")

        def aggregate_http(r):
            r["tasks"][0]["aggregate"]["http_totals_over_repeats"]["requests"] += 1
        self.mutate_and_expect(aggregate_http, "http_count_mismatch")

        def validation_count(r):
            r["tasks"][2]["repeats"][0]["metrics"]["validation_http"]["a"]["requests"] += 1
        self.mutate_and_expect(validation_count, "http_count_mismatch")

    def test_protocol_and_effective_byte_mismatches_rejected(self):
        def proto_total(r):
            r["tasks"][0]["repeats"][0]["metrics"]["mcp_protocol_bytes"]["response_bytes"] += 3
        self.mutate_and_expect(proto_total, "bytes_mismatch")

        def proto_call(r):
            r["tasks"][0]["repeats"][0]["metrics"]["sdk_calls"][2]["protocol_request_bytes"] += 1
        self.mutate_and_expect(proto_call, "bytes_mismatch")

        def effective(r):
            r["tasks"][0]["repeats"][0]["metrics"]["effective_data_bytes"] += 1
        self.mutate_and_expect(effective, "bytes_mismatch")

        def aggregate_proto(r):
            r["tasks"][0]["aggregate"]["mcp_protocol_bytes_total_over_repeats"]["request_bytes"] += 1
        self.mutate_and_expect(aggregate_proto, "bytes_mismatch")

    def test_sdk_call_count_and_route_status_rejected(self):
        def call_count(r):
            r["tasks"][0]["repeats"][0]["metrics"]["sdk_call_count"] += 1
        self.mutate_and_expect(call_count, "count_mismatch")

        def sdk_route(r):
            r["tasks"][1]["repeats"][0]["metrics"]["http"]["exchanges"][2]["path"] = "/api/v1/file?x=1"
        self.mutate_and_expect(sdk_route, "http_route_mismatch")

        def sdk_status(r):
            r["tasks"][1]["repeats"][0]["metrics"]["http"]["exchanges"][0]["status"] = 500
        self.mutate_and_expect(sdk_status, "http_route_mismatch")

        def validation_route(r):
            r["tasks"][3]["repeats"][0]["metrics"]["validation_http"]["a"]["exchanges"][1]["path"] = "/api/v1/file?x=1"
        self.mutate_and_expect(validation_route, "http_route_mismatch")

        def validation_status(r):
            r["tasks"][3]["repeats"][0]["metrics"]["validation_http"]["a"]["exchanges"][0]["status"] = 500
        self.mutate_and_expect(validation_status, "http_route_mismatch")

        def call_meta_status(r):
            r["tasks"][2]["repeats"][0]["metrics"]["sdk_calls"][0]["http_status"] = 500
        self.mutate_and_expect(call_meta_status, "evidence_mismatch")

    # --- SDK / binary / corpus / schema ----------------------------------
    def test_sdk_session_setup_tamper_rejected(self):
        def tools_listed(r):
            r["sdk"]["session_setup"]["a"]["tools_listed"] = 9
        self.mutate_and_expect(tools_listed, "sdk_mismatch")

        def tool_names(r):
            r["sdk"]["session_setup"]["b"]["tool_names"].pop()
        self.mutate_and_expect(tool_names, "sdk_mismatch")

        def setup_http(r):
            r["sdk"]["session_setup"]["a"]["http_requests"] = 1
        self.mutate_and_expect(setup_http, "sdk_mismatch")

        def setup_bytes(r):
            r["sdk"]["session_setup"]["a"]["tools_list_protocol_response_bytes"] = 0
        self.mutate_and_expect(setup_bytes, "sdk_mismatch")

        def sdk_version(r):
            r["sdk"]["version"] = "1.26.0"
        self.mutate_and_expect(sdk_version, "sdk_mismatch")

    def test_inventory_profiles_bound_to_exact_commits_and_mixed_rejected(self):
        # Frozen #160/#161 baseline archive remains ten tools at exact 8dfdec5.
        base = V.verify_report(self.report, self.tasks, self.corpus_manifest)
        self.assertTrue(base["ok"])
        self.assertEqual(len(V.HISTORICAL_TOOL_NAMES), 10)
        self.assertEqual(len(V.ELEVEN_TOOL_NAMES), 11)
        self.assertEqual(len(V.TWELVE_TOOL_NAMES), 12)
        self.assertEqual(len(V.THIRTEEN_TOOL_NAMES), 13)
        self.assertEqual(len(V.FOURTEEN_TOOL_NAMES), 14)
        self.assertEqual(len(V.FIFTEEN_TOOL_NAMES), 15)
        self.assertEqual(len(V.SIXTEEN_TOOL_NAMES), 16)
        self.assertEqual(len(V.SEVENTEEN_TOOL_NAMES), 17)
        self.assertEqual(len(V.EIGHTEEN_TOOL_NAMES), 18)
        self.assertEqual(len(V.NINETEEN_TOOL_NAMES), 19)
        self.assertEqual(len(V.TWENTY_TOOL_NAMES), 20)
        self.assertEqual(len(V.TWENTY_ONE_TOOL_NAMES), 21)
        self.assertEqual(len(V.TWENTY_TWO_TOOL_NAMES), 22)
        self.assertEqual(len(V.TWENTY_THREE_TOOL_NAMES), 23)
        self.assertEqual(len(V.TWENTY_FOUR_TOOL_NAMES), 24)
        self.assertEqual(len(V.TWENTY_FIVE_TOOL_NAMES), 25)
        self.assertEqual(len(V.TWENTY_SIX_TOOL_NAMES), 26)
        self.assertEqual(len(V.TWENTY_SEVEN_TOOL_NAMES), 27)
        self.assertEqual(len(V.TWENTY_EIGHT_TOOL_NAMES), 28)
        self.assertEqual(len(V.CURRENT_TOOL_NAMES), 29)
        self.assertEqual(
            V.SIXTEEN_TOOL_BASELINE_COMMITS,
            {
                "333fcda7eead5586f4345c2d07ad1f51a3195ec6",
                "5773a8cc898a30f0da4e126aa50fa802099d367f",
            },
        )
        self.assertEqual(
            V.SEVENTEEN_TOOL_BASELINE_COMMITS,
            {"3a1bd3f6a79a9d7f44d85acaa893bb8e4f1a1718"},
        )
        self.assertEqual(
            V.EIGHTEEN_TOOL_BASELINE_COMMITS,
            {
                "0d87b5e0987ef5540408bc29cc31d6914113b2f9",
                "97e6166af45e6516814dd545889a6565a5220a7f",
                "5d042098edf84b2287391a4e50c03587598e8c00",
                "57087a63df8fa2c5530258aed62fdb73ceabcbce",
                "1675d6fbb981775fffdfbf8256bd97287a70131e",
                "c93ee3252492dab0472358b77e0d5761c5fb82a7",
            },
        )
        self.assertEqual(
            V.NINETEEN_TOOL_BASELINE_COMMITS,
            {
                "1357a561daa5fe07491127fe28580fd47964bc54",
                "f37cc1a2644d30f8197a71f09aa8f88b7434cd65",
                "b8a0a7d220cdd544816d5521159300852d499597",
                "1c1ce90f88a0c0bb0c9d86979277fdbc162286de",
            },
        )
        self.assertEqual(
            V.TWENTY_TOOL_BASELINE_COMMITS,
            {
                "c40f7b566b7cbc03b5f03f0030d39ba00caaf53f",
                "1cbfeaf879d814f22e6441bd03d3190d5b569bd4",
                "98ff8b08943d4cbd6a37587893f5394fc3fb68e9",
                "d3095d1854c1cd805b4bd14e6f77427666dea6e4",
                "4e9d4edc21157fcde66d1c813cb5e6e778ea652d",
                "b882a3fae89e368716a7eee1801850ad4e1542c5",
                "798d6308d0296eaad8b78afad1ecb995bf447ad0",
                "4397b69852dd45403a04c4e0a51171766580c3a6",
                "2bdabb777122f5aa8848dcb3cb41284aeb55d4c5",
            },
        )
        self.assertEqual(
            V.TWENTY_ONE_TOOL_BASELINE_COMMITS,
            {
                "b53e0c88124abe438e500e1e7d15054f577770e2",
                "00fce2ecd96cb35e52bfb2aa02220a589a5df052",
                "b6c4160b2cec993d7a757c13f447112946625c28",
                "39ea3349e92986a9625ed4c9910ade28d5b2f2eb",
                "c68ce9318a81e700f4efaef0e69009f30528853b",
            },
        )
        self.assertEqual(
            V.TWENTY_THREE_TOOL_BASELINE_COMMITS,
            {
                "02b1e7893be5b47616236156083645170d1dadc9",
                "1e691639fe379b780b882d5d4f8d4ce53e4bd0e8",
                "2a3b66fa22325e27d03de83a4fb150124ebe2d37",
                "30a11209fe60b2f93448473ec50feb1355315ceb",
                "3bf199649fbcfa8b32e50db5dbe639afd02bd863",
                "4492f64e423d557f11b305ce22a782da1b3ed0a3",
                "57fb823ee599d9393074108dc0fa2072caa3fe97",
                "65376d69cb8fbf43a16989373a0f136f2771845e",
                "6c7385b3b97755e5f7e01c1f997cb397d2ac886c",
                "71a088e14d2105a7a14376c9ffe462fccb61c1c8",
                "7c35f1fd951ae2be1551920ab54c1edc5e29d77e",
                "7d7b434cc7850e21815fea36f562582d832c5def",
                "8d57ac8870f6de9b09abd1dd1a8da92df77597c7",
                "afeba313f10182171d084047dc91f853ad7bf1c2",
                "bd3cd128b6aa5b3a301d053582733642ae92408b",
                "c6da53b1242d58a391e2a9c8d8b10cfc836204b2",
                "c7b2c8ead771ed4d0a0eea0dd6d305075cd2b0e0",
                "c9ccb2b826ccf620c361268f0342f8413224ebd5",
                "e3101614cf073feb070b425b65d960b01af02a5b",
                "e37e4135c5d5ac659ab46adcb86b9e52aa6426c9",
                "efa39793f8918a82bf2503b3dcbb54eccd5f1550",
            },
        )
        self.assertEqual(
            V.TWENTY_FOUR_TOOL_BASELINE_COMMITS,
            {
                "d95eb829bd19cdbd3b7857690b2724017ff72085",
                "5b73ce6bf4aab4b5b2a52273d4471f520d85b90a",
            },
        )
        self.assertEqual(
            V.TWENTY_FIVE_TOOL_BASELINE_COMMITS,
            {
                "b609effe012010c78f7108b9f504b02aa07bb22e",
                "34fa1652a9cdfdf84cbd4156ee203bf57b5ba4fb",
            },
        )
        self.assertEqual(
            V.TWENTY_SIX_TOOL_BASELINE_COMMITS,
            {
                "1a8b94cb9ed2e6c30225198280dee36df1ba4670",
                "63cf5f077356dc2273b801e57952c4d93cf1858d",
            },
        )
        self.assertEqual(
            V.TWENTY_SEVEN_TOOL_BASELINE_COMMITS,
            {
                "0f56d27784dc7cfe88c68e3a2d9328fdf5ee06d2",
                "dede117e29b8b0206fa1a09c2d33bb72d5bd5533",
                "eb55a3c0263bcb3bacb328d7d1683ff00a384f2e",
                "44c0b85d5debcedf2267602a436a0aa416a854e4",
                "e1e9c95f1095d5ee020ea6ae8891720f6dc0cde5",
                "9b24cd9ebc3a788f2adb3d3f1676bbb5929855c5",
                "ffa114bdcbfadc302b219aa93ceb9c4826c3002b",
                "033f2eb982ab38413e30d2a53807f25dad86ebfd",
                "0b39f6d8407ec462a8f5f1c8b7de18d6aed3b56a",
                "d40634b966eb7f6c31b95c9330383f96dd7c7f26",
                "f9882e1bff4df8e856381aa2f11dc26abefce6e2",
                "fb7aaefb2e70cc5943f3c4e322de408c0220e55c",
                "41fc1a81bcc994ec6ae430e0ce42c938708b55c3",
                "071fa033c5e5bcecdc5f5b4baa9466af7728d5b0",
                "a58ed84b93be934cd836138cf80c7190069da48d",
                "362a36d66496533db22f450ed66ce7b7eed7f2fa",
                "7c6e784c5dbe0b3464878fda20dfc6d8799860c4",
                "5b939d6375c8fda243692f364aacad1c7ac6d81e",
                "c314277f69e9de88e3189a04a754e884d724461c",
                "fff2380b713aa02f1fea8687b75537dd4b625101",
                "d28868593a733e8edce3c2a0451a0786ec780ecf",
                "bbe7b1eed5260ded81480b8b588fbbdd182a48a7",
                "245a21f1cc0b14ca96622a4c4c9dee7117838649",
                "3443b9d11fd0c80d2dc2435b83feedac4a4cbbc4",
            },
        )
        self.assertEqual(
            V.TWENTY_EIGHT_TOOL_BASELINE_COMMITS,
            {
                "683951e684f02c3dc3be772dfd882412a8c2d516",
                "40942a79664c9a4c5c728f0eea354f3381481b66",
                "7e707ef0e8ed13361b398f2cc03b1f8352083f5d",
                "4fcbb0e0cfb6fe722acf9e3749da660bbcfd6f30",
                "f061cf0cb0256a9be63f0d7b4678f6414350b767",
                "ca3b5241de13f2d6258707d564d91daa3cbd2212",
                "eb920465f44e9bcea92951241ff4b7ece271d820",
                "a6288dc13467dd943d52c2a109b76b4a908abbeb",
                "623075cc668c2ac1ca1d5c10d0e67bd8355e512d",
                "10f906a2cb208b3976d8e04b80cfdea2a7e14258",
                "b6c8ba29db41204d37b9e881bffffba4b0512b94",
            },
        )
        self.assertIn("openxref_file_diff", V.FOURTEEN_TOOL_NAMES)
        self.assertNotIn("openxref_directory_history", V.FOURTEEN_TOOL_NAMES)
        self.assertIn("openxref_directory_history", V.FIFTEEN_TOOL_NAMES)
        self.assertNotIn("openxref_file_history_pages", V.FIFTEEN_TOOL_NAMES)
        self.assertIn("openxref_file_history_pages", V.SIXTEEN_TOOL_NAMES)
        self.assertNotIn("openxref_directory_history_pages", V.SIXTEEN_TOOL_NAMES)
        self.assertIn("openxref_directory_history_pages", V.SEVENTEEN_TOOL_NAMES)
        self.assertNotIn("openxref_search_ast", V.SEVENTEEN_TOOL_NAMES)
        self.assertIn("openxref_search_ast", V.EIGHTEEN_TOOL_NAMES)
        self.assertNotIn("openxref_include", V.EIGHTEEN_TOOL_NAMES)
        self.assertIn("openxref_search_ast", V.NINETEEN_TOOL_NAMES)
        self.assertIn("openxref_include", V.NINETEEN_TOOL_NAMES)
        self.assertNotIn("openxref_file_symbols", V.NINETEEN_TOOL_NAMES)
        self.assertIn("openxref_search_ast", V.CURRENT_TOOL_NAMES)
        self.assertNotIn("openxref_include", V.SEVENTEEN_TOOL_NAMES)
        self.assertIn("openxref_include", V.CURRENT_TOOL_NAMES)
        self.assertIn("openxref_file_symbols", V.TWENTY_TOOL_NAMES)
        self.assertNotIn("openxref_symbols_substring", V.TWENTY_TOOL_NAMES)
        self.assertIn("openxref_symbols_substring", V.TWENTY_ONE_TOOL_NAMES)
        self.assertNotIn("openxref_files_basename", V.TWENTY_ONE_TOOL_NAMES)
        self.assertIn("openxref_file_symbols", V.CURRENT_TOOL_NAMES)
        self.assertIn("openxref_symbols_substring", V.CURRENT_TOOL_NAMES)
        self.assertIn("openxref_files_basename", V.CURRENT_TOOL_NAMES)
        self.assertIn("openxref_files_basename", V.TWENTY_TWO_TOOL_NAMES)
        self.assertNotIn("openxref_symbol_details", V.TWENTY_TWO_TOOL_NAMES)
        self.assertNotIn("openxref_symbol_details", V.TWENTY_ONE_TOOL_NAMES)
        self.assertIn("openxref_symbol_details", V.TWENTY_THREE_TOOL_NAMES)
        self.assertNotIn("openxref_relationship_neighborhood", V.TWENTY_THREE_TOOL_NAMES)
        self.assertNotIn("openxref_relationship_neighborhood", V.TWENTY_TWO_TOOL_NAMES)
        self.assertIn("openxref_symbol_details", V.CURRENT_TOOL_NAMES)
        self.assertIn("openxref_relationship_neighborhood", V.TWENTY_FOUR_TOOL_NAMES)
        self.assertNotIn("openxref_mount_file_diff", V.TWENTY_FOUR_TOOL_NAMES)
        self.assertNotIn("openxref_mount_file_diff", V.TWENTY_THREE_TOOL_NAMES)
        self.assertIn("openxref_mount_file_diff", V.TWENTY_FIVE_TOOL_NAMES)
        self.assertNotIn("openxref_mount_file_blame", V.TWENTY_FIVE_TOOL_NAMES)
        self.assertNotIn("openxref_mount_file_blame", V.TWENTY_FOUR_TOOL_NAMES)
        self.assertIn("openxref_mount_file_blame", V.TWENTY_SIX_TOOL_NAMES)
        self.assertNotIn("openxref_mount_file_history", V.TWENTY_SIX_TOOL_NAMES)
        self.assertIn("openxref_relationship_neighborhood", V.CURRENT_TOOL_NAMES)
        self.assertIn("openxref_mount_file_diff", V.CURRENT_TOOL_NAMES)
        self.assertIn("openxref_mount_file_blame", V.CURRENT_TOOL_NAMES)
        self.assertIn("openxref_mount_file_history", V.CURRENT_TOOL_NAMES)
        self.assertIn("openxref_mount_file_history", V.TWENTY_SEVEN_TOOL_NAMES)
        self.assertNotIn("openxref_search_literal", V.TWENTY_SEVEN_TOOL_NAMES)
        self.assertIn("openxref_search_literal", V.TWENTY_EIGHT_TOOL_NAMES)
        self.assertIn("openxref_search_literal", V.CURRENT_TOOL_NAMES)
        self.assertNotIn("openxref_symbols_prefix_pages", V.TWENTY_SEVEN_TOOL_NAMES)
        self.assertNotIn("openxref_symbols_prefix_pages", V.TWENTY_EIGHT_TOOL_NAMES)
        self.assertIn("openxref_symbols_prefix_pages", V.CURRENT_TOOL_NAMES)
        self.assertNotIn("openxref_file_diff", V.THIRTEEN_TOOL_NAMES)

        # Exact #163 baseline 73e9e06 accepts only the exact eleven-tool set.
        eleven = copy.deepcopy(self.report)
        eleven["binary"]["build_info"]["commit"] = V.ELEVEN_TOOL_BASELINE_COMMIT
        for side in ("a", "b"):
            eleven["sdk"]["session_setup"][side]["tools_listed"] = 11
            eleven["sdk"]["session_setup"][side]["tool_names"] = list(V.ELEVEN_TOOL_NAMES)
        self.assertTrue(V.verify_report(eleven, self.tasks, self.corpus_manifest)["ok"])

        # Exact #165 baseline 2ebdf92 accepts only the exact twelve-tool set.
        twelve = copy.deepcopy(self.report)
        twelve["binary"]["build_info"]["commit"] = V.TWELVE_TOOL_BASELINE_COMMIT
        for side in ("a", "b"):
            twelve["sdk"]["session_setup"][side]["tools_listed"] = 12
            twelve["sdk"]["session_setup"][side]["tool_names"] = list(V.TWELVE_TOOL_NAMES)
        self.assertTrue(V.verify_report(twelve, self.tasks, self.corpus_manifest)["ok"])
        names_twelve = twelve["sdk"]["session_setup"]["a"]["tool_names"]
        self.assertIn("openxref_file_find", names_twelve)
        self.assertIn("openxref_file_blame", names_twelve)
        self.assertNotIn("openxref_file_history", names_twelve)

        # Exact #167 baseline 904bed8 and its implementation commit c52a390
        # accept only the exact thirteen-tool set (no file_diff).
        for label, commit in (
            ("904bed8", V.THIRTEEN_TOOL_BASELINE_COMMIT),
            ("c52a390", V.EARLY_THIRTEEN_TOOL_BASELINE_COMMIT),
        ):
            thirteen = copy.deepcopy(self.report)
            thirteen["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                thirteen["sdk"]["session_setup"][side]["tools_listed"] = 13
                thirteen["sdk"]["session_setup"][side]["tool_names"] = list(V.THIRTEEN_TOOL_NAMES)
            self.assertTrue(V.verify_report(thirteen, self.tasks, self.corpus_manifest)["ok"], label)
            names_thirteen = thirteen["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_file_history", names_thirteen)
            self.assertNotIn("openxref_file_diff", names_thirteen)

        # Exact #170 baseline d9ad404 and its implementation commit cf28c0f
        # accept only the exact fourteen-tool set (no directory_history).
        for label, commit in (
            ("d9ad404", V.FOURTEEN_TOOL_BASELINE_COMMIT),
            ("cf28c0f", V.EARLY_FOURTEEN_TOOL_BASELINE_COMMIT),
        ):
            fourteen = copy.deepcopy(self.report)
            fourteen["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                fourteen["sdk"]["session_setup"][side]["tools_listed"] = 14
                fourteen["sdk"]["session_setup"][side]["tool_names"] = list(V.FOURTEEN_TOOL_NAMES)
            self.assertTrue(V.verify_report(fourteen, self.tasks, self.corpus_manifest)["ok"], label)
            names_fourteen = fourteen["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_file_diff", names_fourteen)
            self.assertNotIn("openxref_directory_history", names_fourteen)

        # Exact #174 implementation commit 27f9d01 accepts only the exact
        # fifteen-tool set (adds directory_history, no file_history_pages).
        fifteen = copy.deepcopy(self.report)
        fifteen["binary"]["build_info"]["commit"] = V.FIFTEEN_TOOL_BASELINE_COMMIT
        for side in ("a", "b"):
            fifteen["sdk"]["session_setup"][side]["tools_listed"] = 15
            fifteen["sdk"]["session_setup"][side]["tool_names"] = list(V.FIFTEEN_TOOL_NAMES)
        self.assertTrue(V.verify_report(fifteen, self.tasks, self.corpus_manifest)["ok"])
        names_fifteen = fifteen["sdk"]["session_setup"]["a"]["tool_names"]
        self.assertIn("openxref_directory_history", names_fifteen)
        self.assertNotIn("openxref_file_history_pages", names_fifteen)

        # Both exact #176 commits (implementation 333fcda and fix 5773a8c,
        # each independently run) accept only the exact sixteen-tool set
        # (adds file_history_pages, no directory_history_pages).
        for label, commit in (
            ("333fcda", "333fcda7eead5586f4345c2d07ad1f51a3195ec6"),
            ("5773a8c", "5773a8cc898a30f0da4e126aa50fa802099d367f"),
        ):
            sixteen = copy.deepcopy(self.report)
            sixteen["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                sixteen["sdk"]["session_setup"][side]["tools_listed"] = 16
                sixteen["sdk"]["session_setup"][side]["tool_names"] = list(V.SIXTEEN_TOOL_NAMES)
            self.assertTrue(V.verify_report(sixteen, self.tasks, self.corpus_manifest)["ok"], label)
            names_sixteen = sixteen["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_file_history_pages", names_sixteen)
            self.assertNotIn("openxref_directory_history_pages", names_sixteen)

        # Exact #178 implementation commit 3a1bd3f accepts only the exact
        # seventeen-tool set (adds directory_history_pages, no search_ast).
        seventeen = copy.deepcopy(self.report)
        seventeen["binary"]["build_info"]["commit"] = "3a1bd3f6a79a9d7f44d85acaa893bb8e4f1a1718"
        for side in ("a", "b"):
            seventeen["sdk"]["session_setup"][side]["tools_listed"] = 17
            seventeen["sdk"]["session_setup"][side]["tool_names"] = list(V.SEVENTEEN_TOOL_NAMES)
        self.assertTrue(V.verify_report(seventeen, self.tasks, self.corpus_manifest)["ok"])
        names_seventeen = seventeen["sdk"]["session_setup"]["a"]["tool_names"]
        self.assertIn("openxref_directory_history_pages", names_seventeen)
        self.assertNotIn("openxref_search_ast", names_seventeen)

        # Every known #245 implementation/fix/final clean commit accepts only
        # the exact eighteen-tool profile (adds search_ast, no include yet).
        for commit in sorted(V.EIGHTEEN_TOOL_BASELINE_COMMITS):
            eighteen = copy.deepcopy(self.report)
            eighteen["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                eighteen["sdk"]["session_setup"][side]["tools_listed"] = 18
                eighteen["sdk"]["session_setup"][side]["tool_names"] = list(V.EIGHTEEN_TOOL_NAMES)
            self.assertTrue(
                V.verify_report(eighteen, self.tasks, self.corpus_manifest)["ok"],
                commit,
            )
            names_eighteen = eighteen["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_search_ast", names_eighteen)
            self.assertNotIn("openxref_include", names_eighteen)

        # Every known #247 clean commit accepts only the exact nineteen-tool
        # profile (adds include, no file_symbols yet).
        for commit in sorted(V.NINETEEN_TOOL_BASELINE_COMMITS):
            nineteen = copy.deepcopy(self.report)
            nineteen["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                nineteen["sdk"]["session_setup"][side]["tools_listed"] = 19
                nineteen["sdk"]["session_setup"][side]["tool_names"] = list(V.NINETEEN_TOOL_NAMES)
            self.assertTrue(
                V.verify_report(nineteen, self.tasks, self.corpus_manifest)["ok"],
                commit,
            )
            names_nineteen = nineteen["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_include", names_nineteen)
            self.assertNotIn("openxref_file_symbols", names_nineteen)

        # Every known #249/#248/#250 clean commit accepts only the exact
        # twenty-tool profile (adds file_symbols, no symbols_substring yet).
        for commit in sorted(V.TWENTY_TOOL_BASELINE_COMMITS):
            twenty = copy.deepcopy(self.report)
            twenty["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                twenty["sdk"]["session_setup"][side]["tools_listed"] = 20
                twenty["sdk"]["session_setup"][side]["tool_names"] = list(V.TWENTY_TOOL_NAMES)
            self.assertTrue(
                V.verify_report(twenty, self.tasks, self.corpus_manifest)["ok"],
                commit,
            )
            names_twenty = twenty["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_file_symbols", names_twenty)
            self.assertNotIn("openxref_symbols_substring", names_twenty)

        # Every known #251 clean commit accepts only the exact twenty-one-tool
        # profile (adds symbols_substring, no files_basename yet).
        for commit in sorted(V.TWENTY_ONE_TOOL_BASELINE_COMMITS):
            twenty_one = copy.deepcopy(self.report)
            twenty_one["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                twenty_one["sdk"]["session_setup"][side]["tools_listed"] = 21
                twenty_one["sdk"]["session_setup"][side]["tool_names"] = list(V.TWENTY_ONE_TOOL_NAMES)
            self.assertTrue(
                V.verify_report(twenty_one, self.tasks, self.corpus_manifest)["ok"],
                commit,
            )
            names_twenty_one = twenty_one["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_symbols_substring", names_twenty_one)
            self.assertNotIn("openxref_files_basename", names_twenty_one)

        # Every known #253 22-tool clean commit accepts only the exact
        # twenty-two-tool profile (adds files_basename, no symbol_details).
        for commit in sorted(V.TWENTY_TWO_TOOL_BASELINE_COMMITS):
            twenty_two = copy.deepcopy(self.report)
            twenty_two["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                twenty_two["sdk"]["session_setup"][side]["tools_listed"] = 22
                twenty_two["sdk"]["session_setup"][side]["tool_names"] = list(V.TWENTY_TWO_TOOL_NAMES)
            self.assertTrue(
                V.verify_report(twenty_two, self.tasks, self.corpus_manifest)["ok"],
                commit,
            )
            names_twenty_two = twenty_two["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_files_basename", names_twenty_two)
            self.assertNotIn("openxref_symbol_details", names_twenty_two)

        # Every known #289/#293/#294/#295 23-tool clean commit accepts only the
        # exact twenty-three-tool profile (adds symbol_details, no
        # relationship_neighborhood).
        for commit in sorted(V.TWENTY_THREE_TOOL_BASELINE_COMMITS):
            twenty_three = copy.deepcopy(self.report)
            twenty_three["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                twenty_three["sdk"]["session_setup"][side]["tools_listed"] = 23
                twenty_three["sdk"]["session_setup"][side]["tool_names"] = list(V.TWENTY_THREE_TOOL_NAMES)
            self.assertTrue(
                V.verify_report(twenty_three, self.tasks, self.corpus_manifest)["ok"],
                commit,
            )
            names_twenty_three = twenty_three["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_symbol_details", names_twenty_three)
            self.assertNotIn("openxref_relationship_neighborhood", names_twenty_three)

        # Every known #296 24-tool clean commit accepts only the exact
        # twenty-four-tool profile (adds relationship_neighborhood, no
        # mount_file_diff).
        for commit in sorted(V.TWENTY_FOUR_TOOL_BASELINE_COMMITS):
            twenty_four = copy.deepcopy(self.report)
            twenty_four["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                twenty_four["sdk"]["session_setup"][side]["tools_listed"] = 24
                twenty_four["sdk"]["session_setup"][side]["tool_names"] = list(V.TWENTY_FOUR_TOOL_NAMES)
            self.assertTrue(
                V.verify_report(twenty_four, self.tasks, self.corpus_manifest)["ok"],
                commit,
            )
            names_twenty_four = twenty_four["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_relationship_neighborhood", names_twenty_four)
            self.assertNotIn("openxref_mount_file_diff", names_twenty_four)

        # Every known #297/#298 25-tool clean commit accepts only the exact
        # twenty-five-tool profile (adds mount_file_diff, no mount_file_blame).
        for commit in sorted(V.TWENTY_FIVE_TOOL_BASELINE_COMMITS):
            twenty_five = copy.deepcopy(self.report)
            twenty_five["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                twenty_five["sdk"]["session_setup"][side]["tools_listed"] = 25
                twenty_five["sdk"]["session_setup"][side]["tool_names"] = list(V.TWENTY_FIVE_TOOL_NAMES)
            self.assertTrue(
                V.verify_report(twenty_five, self.tasks, self.corpus_manifest)["ok"],
                commit,
            )
            names_twenty_five = twenty_five["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_mount_file_diff", names_twenty_five)
            self.assertNotIn("openxref_mount_file_blame", names_twenty_five)

        # Every known #299/#300 26-tool clean commit accepts only the exact
        # twenty-six-tool profile (adds mount_file_blame, no mount_file_history).
        for commit in sorted(V.TWENTY_SIX_TOOL_BASELINE_COMMITS):
            twenty_six = copy.deepcopy(self.report)
            twenty_six["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                twenty_six["sdk"]["session_setup"][side]["tools_listed"] = 26
                twenty_six["sdk"]["session_setup"][side]["tool_names"] = list(V.TWENTY_SIX_TOOL_NAMES)
            self.assertTrue(
                V.verify_report(twenty_six, self.tasks, self.corpus_manifest)["ok"],
                commit,
            )
            names_twenty_six = twenty_six["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_mount_file_blame", names_twenty_six)
            self.assertNotIn("openxref_mount_file_history", names_twenty_six)

        # Every known #301..#315 27-tool clean commit accepts only the exact
        # twenty-seven-tool profile (adds mount_file_history, no search_literal).
        for commit in sorted(V.TWENTY_SEVEN_TOOL_BASELINE_COMMITS):
            twenty_seven = copy.deepcopy(self.report)
            twenty_seven["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                twenty_seven["sdk"]["session_setup"][side]["tools_listed"] = 27
                twenty_seven["sdk"]["session_setup"][side]["tool_names"] = list(V.TWENTY_SEVEN_TOOL_NAMES)
            self.assertTrue(
                V.verify_report(twenty_seven, self.tasks, self.corpus_manifest)["ok"],
                commit,
            )
            names_twenty_seven = twenty_seven["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_mount_file_history", names_twenty_seven)
            self.assertNotIn("openxref_search_literal", names_twenty_seven)

        # Every known #316..#319 28-tool clean commit accepts only the exact
        # twenty-eight-tool profile (adds search_literal, no symbols_prefix_pages).
        for commit in sorted(V.TWENTY_EIGHT_TOOL_BASELINE_COMMITS):
            twenty_eight = copy.deepcopy(self.report)
            twenty_eight["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                twenty_eight["sdk"]["session_setup"][side]["tools_listed"] = 28
                twenty_eight["sdk"]["session_setup"][side]["tool_names"] = list(V.TWENTY_EIGHT_TOOL_NAMES)
            self.assertTrue(
                V.verify_report(twenty_eight, self.tasks, self.corpus_manifest)["ok"],
                commit,
            )
            names_twenty_eight = twenty_eight["sdk"]["session_setup"]["a"]["tool_names"]
            self.assertIn("openxref_search_literal", names_twenty_eight)
            self.assertNotIn("openxref_symbols_prefix_pages", names_twenty_eight)

        # Every other clean commit is the current twenty-nine-tool profile.
        current = copy.deepcopy(self.report)
        current["binary"]["build_info"]["commit"] = "b0b2ba0970a7eea96e37296beffa5b8044267a26"
        for side in ("a", "b"):
            current["sdk"]["session_setup"][side]["tools_listed"] = 29
            current["sdk"]["session_setup"][side]["tool_names"] = list(V.CURRENT_TOOL_NAMES)
        names = current["sdk"]["session_setup"]["a"]["tool_names"]
        self.assertIn("openxref_file_find", names)
        self.assertIn("openxref_file_blame", names)
        self.assertIn("openxref_file_history", names)
        self.assertIn("openxref_file_diff", names)
        self.assertIn("openxref_directory_history", names)
        self.assertIn("openxref_file_history_pages", names)
        self.assertIn("openxref_directory_history_pages", names)
        self.assertIn("openxref_search_ast", names)
        self.assertIn("openxref_search_literal", names)
        self.assertIn("openxref_symbols_prefix_pages", names)
        self.assertIn("openxref_include", names)
        self.assertIn("openxref_file_symbols", names)
        self.assertIn("openxref_symbols_substring", names)
        self.assertIn("openxref_files_basename", names)
        self.assertIn("openxref_symbol_details", names)
        self.assertIn("openxref_relationship_neighborhood", names)
        self.assertIn("openxref_mount_file_diff", names)
        self.assertIn("openxref_mount_file_blame", names)
        self.assertIn("openxref_mount_file_history", names)
        self.assertTrue(V.verify_report(current, self.tasks, self.corpus_manifest)["ok"])

        def expect(name: str, mutate):
            changed = copy.deepcopy(self.report)
            mutate(changed)
            with self.assertRaises(V.VerifyError) as ctx:
                V.verify_report(changed, self.tasks, self.corpus_manifest)
            self.assertEqual(ctx.exception.code, "sdk_mismatch", f"{name}: {ctx.exception.message}")

        def set_inventory(report, commit, count, names):
            report["binary"]["build_info"]["commit"] = commit
            for side in ("a", "b"):
                report["sdk"]["session_setup"][side]["tools_listed"] = count
                report["sdk"]["session_setup"][side]["tool_names"] = list(names)

        # Old 8dfdec5 baseline cannot claim eleven or any later profile.
        expect("old baseline as eleven", lambda r: set_inventory(r, V.HISTORICAL_BASELINE_COMMIT, 11, V.ELEVEN_TOOL_NAMES))
        expect("old baseline as twelve", lambda r: set_inventory(r, V.HISTORICAL_BASELINE_COMMIT, 12, V.TWELVE_TOOL_NAMES))
        expect("old baseline as thirteen", lambda r: set_inventory(r, V.HISTORICAL_BASELINE_COMMIT, 13, V.THIRTEEN_TOOL_NAMES))
        expect("old baseline as fourteen", lambda r: set_inventory(r, V.HISTORICAL_BASELINE_COMMIT, 14, V.FOURTEEN_TOOL_NAMES))
        expect("old baseline as fifteen", lambda r: set_inventory(r, V.HISTORICAL_BASELINE_COMMIT, 15, V.FIFTEEN_TOOL_NAMES))
        expect("old baseline as sixteen", lambda r: set_inventory(r, V.HISTORICAL_BASELINE_COMMIT, 16, V.SIXTEEN_TOOL_NAMES))
        expect("old baseline as seventeen", lambda r: set_inventory(r, V.HISTORICAL_BASELINE_COMMIT, 17, V.SEVENTEEN_TOOL_NAMES))
        expect("old baseline as eighteen", lambda r: set_inventory(r, V.HISTORICAL_BASELINE_COMMIT, 18, V.EIGHTEEN_TOOL_NAMES))
        expect("old baseline as nineteen", lambda r: set_inventory(r, V.HISTORICAL_BASELINE_COMMIT, 19, V.NINETEEN_TOOL_NAMES))
        expect("old baseline as current twenty-nine", lambda r: set_inventory(r, V.HISTORICAL_BASELINE_COMMIT, 29, V.CURRENT_TOOL_NAMES))

        # 73e9e06 baseline cannot claim twelve or any later profile.
        for count, names, label in (
            (12, V.TWELVE_TOOL_NAMES, "twelve"),
            (13, V.THIRTEEN_TOOL_NAMES, "thirteen"),
            (14, V.FOURTEEN_TOOL_NAMES, "fourteen"),
            (15, V.FIFTEEN_TOOL_NAMES, "fifteen"),
            (16, V.SIXTEEN_TOOL_NAMES, "sixteen"),
            (17, V.SEVENTEEN_TOOL_NAMES, "seventeen"),
            (18, V.EIGHTEEN_TOOL_NAMES, "eighteen"),
            (19, V.NINETEEN_TOOL_NAMES, "nineteen"),
            (29, V.CURRENT_TOOL_NAMES, "twenty_nine"),
            (25, V.TWENTY_FIVE_TOOL_NAMES, "twenty_five"),
            (24, V.TWENTY_FOUR_TOOL_NAMES, "twenty_four"),
            (23, V.TWENTY_THREE_TOOL_NAMES, "twenty_three"),
            (22, V.TWENTY_TWO_TOOL_NAMES, "twenty_two"),
            (21, V.TWENTY_ONE_TOOL_NAMES, "twenty_one"),
            (20, V.TWENTY_TOOL_NAMES, "twenty"),
            (10, V.HISTORICAL_TOOL_NAMES, "ten"),
        ):
            expect(f"73e9e06 as {label}", lambda r, c=count, n=names: set_inventory(r, V.ELEVEN_TOOL_BASELINE_COMMIT, c, n))

        # 2ebdf92 baseline cannot claim eleven or any later profile.
        for count, names, label in (
            (11, V.ELEVEN_TOOL_NAMES, "eleven"),
            (13, V.THIRTEEN_TOOL_NAMES, "thirteen"),
            (14, V.FOURTEEN_TOOL_NAMES, "fourteen"),
            (15, V.FIFTEEN_TOOL_NAMES, "fifteen"),
            (16, V.SIXTEEN_TOOL_NAMES, "sixteen"),
            (17, V.SEVENTEEN_TOOL_NAMES, "seventeen"),
            (18, V.EIGHTEEN_TOOL_NAMES, "eighteen"),
            (19, V.NINETEEN_TOOL_NAMES, "nineteen"),
            (29, V.CURRENT_TOOL_NAMES, "twenty_nine"),
            (25, V.TWENTY_FIVE_TOOL_NAMES, "twenty_five"),
            (24, V.TWENTY_FOUR_TOOL_NAMES, "twenty_four"),
            (23, V.TWENTY_THREE_TOOL_NAMES, "twenty_three"),
            (21, V.TWENTY_ONE_TOOL_NAMES, "twenty_one"),
            (20, V.TWENTY_TOOL_NAMES, "twenty"),
            (10, V.HISTORICAL_TOOL_NAMES, "ten"),
        ):
            expect(f"2ebdf92 as {label}", lambda r, c=count, n=names: set_inventory(r, V.TWELVE_TOOL_BASELINE_COMMIT, c, n))

        # 904bed8/c52a390 historical thirteen cannot claim fourteen or later,
        # or swap tools within the thirteen-tool set.
        for label, commit in (
            ("904bed8", V.THIRTEEN_TOOL_BASELINE_COMMIT),
            ("c52a390", V.EARLY_THIRTEEN_TOOL_BASELINE_COMMIT),
        ):
            for count, names, tier in (
                (14, V.FOURTEEN_TOOL_NAMES, "fourteen"),
                (15, V.FIFTEEN_TOOL_NAMES, "fifteen"),
                (16, V.SIXTEEN_TOOL_NAMES, "sixteen"),
                (17, V.SEVENTEEN_TOOL_NAMES, "seventeen"),
                (19, V.NINETEEN_TOOL_NAMES, "nineteen"),
                (29, V.CURRENT_TOOL_NAMES, "twenty_nine"),
                (25, V.TWENTY_FIVE_TOOL_NAMES, "twenty_five"),
                (24, V.TWENTY_FOUR_TOOL_NAMES, "twenty_four"),
                (23, V.TWENTY_THREE_TOOL_NAMES, "twenty_three"),
                (21, V.TWENTY_ONE_TOOL_NAMES, "twenty_one"),
                (20, V.TWENTY_TOOL_NAMES, "twenty"),
                (12, V.TWELVE_TOOL_NAMES, "twelve"),
            ):
                expect(
                    f"{label} as {tier}",
                    lambda r, c=commit, cnt=count, n=names: set_inventory(r, c, cnt, n),
                )
            expect(f"{label} as thirteen without history", lambda r, c=commit: set_inventory(r, c, 13, V.TWELVE_TOOL_NAMES + ["openxref_file_diff"]))

        # d9ad404/cf28c0f historical fourteen cannot claim fifteen or later or
        # swap file_diff for directory_history.
        for label, commit in (
            ("d9ad404", V.FOURTEEN_TOOL_BASELINE_COMMIT),
            ("cf28c0f", V.EARLY_FOURTEEN_TOOL_BASELINE_COMMIT),
        ):
            for count, names, tier in (
                (15, V.FIFTEEN_TOOL_NAMES, "fifteen"),
                (16, V.SIXTEEN_TOOL_NAMES, "sixteen"),
                (17, V.SEVENTEEN_TOOL_NAMES, "seventeen"),
                (19, V.NINETEEN_TOOL_NAMES, "nineteen"),
                (29, V.CURRENT_TOOL_NAMES, "twenty_nine"),
            (25, V.TWENTY_FIVE_TOOL_NAMES, "twenty_five"),
            (24, V.TWENTY_FOUR_TOOL_NAMES, "twenty_four"),
                (23, V.TWENTY_THREE_TOOL_NAMES, "twenty_three"),
                (21, V.TWENTY_ONE_TOOL_NAMES, "twenty_one"),
                (20, V.TWENTY_TOOL_NAMES, "twenty"),
                (13, V.THIRTEEN_TOOL_NAMES, "thirteen"),
            ):
                expect(
                    f"{label} as {tier}",
                    lambda r, c=commit, cnt=count, n=names: set_inventory(r, c, cnt, n),
                )
            expect(
                f"{label} fourteen with directory_history instead of file_diff",
                lambda r, c=commit: set_inventory(
                    r, c, 14, V.THIRTEEN_TOOL_NAMES + ["openxref_directory_history"]
                ),
            )

            def mixed_fourteen_ab(report, c=commit):
                set_inventory(report, c, 14, V.FOURTEEN_TOOL_NAMES)
                report["sdk"]["session_setup"]["b"]["tools_listed"] = 15
                report["sdk"]["session_setup"]["b"]["tool_names"] = list(V.FIFTEEN_TOOL_NAMES)

            expect(f"{label} mixed A14/B15", mixed_fourteen_ab)

        # #174 baseline 27f9d01 cannot claim sixteen/seventeen/fourteen or
        # replace directory_history with file_history_pages.
        expect(
            "#174 baseline as sixteen",
            lambda r: set_inventory(
                r, V.FIFTEEN_TOOL_BASELINE_COMMIT, 16, V.SIXTEEN_TOOL_NAMES
            ),
        )
        expect(
            "#174 baseline as seventeen",
            lambda r: set_inventory(
                r, V.FIFTEEN_TOOL_BASELINE_COMMIT, 17, V.SEVENTEEN_TOOL_NAMES
            ),
        )
        expect(
            "#174 baseline as eighteen",
            lambda r: set_inventory(
                r, V.FIFTEEN_TOOL_BASELINE_COMMIT, 18, V.EIGHTEEN_TOOL_NAMES
            ),
        )
        expect(
            "#174 baseline as nineteen",
            lambda r: set_inventory(
                r, V.FIFTEEN_TOOL_BASELINE_COMMIT, 19, V.NINETEEN_TOOL_NAMES
            ),
        )
        expect(
            "#174 baseline as twenty-three",
            lambda r: set_inventory(
                r, V.FIFTEEN_TOOL_BASELINE_COMMIT, 23, V.TWENTY_THREE_TOOL_NAMES
            ),
        )
        expect(
            "#174 baseline as current twenty-nine",
            lambda r: set_inventory(
                r, V.FIFTEEN_TOOL_BASELINE_COMMIT, 29, V.CURRENT_TOOL_NAMES
            ),
        )
        expect(
            "#174 baseline as fourteen",
            lambda r: set_inventory(r, V.FIFTEEN_TOOL_BASELINE_COMMIT, 14, V.FOURTEEN_TOOL_NAMES),
        )
        expect(
            "#174 baseline fifteen with file_history_pages instead of directory_history",
            lambda r: set_inventory(
                r,
                V.FIFTEEN_TOOL_BASELINE_COMMIT,
                15,
                V.FOURTEEN_TOOL_NAMES + ["openxref_file_history_pages"],
            ),
        )

        def mixed_fifteen_sixteen(report):
            set_inventory(report, V.FIFTEEN_TOOL_BASELINE_COMMIT, 15, V.FIFTEEN_TOOL_NAMES)
            report["sdk"]["session_setup"]["b"]["tools_listed"] = 16
            report["sdk"]["session_setup"]["b"]["tool_names"] = list(V.SIXTEEN_TOOL_NAMES)

        expect("#174 baseline mixed A15/B16", mixed_fifteen_sixteen)

        # Both #176 baseline commits cannot claim seventeen/nineteen/fifteen or
        # replace file_history_pages with directory_history_pages, nor mix A/B tiers.
        for label, commit in (
            ("333fcda", "333fcda7eead5586f4345c2d07ad1f51a3195ec6"),
            ("5773a8c", "5773a8cc898a30f0da4e126aa50fa802099d367f"),
        ):
            expect(
                f"#176 {label} as seventeen",
                lambda r, c=commit: set_inventory(r, c, 17, V.SEVENTEEN_TOOL_NAMES),
            )
            expect(
                f"#176 {label} as eighteen",
                lambda r, c=commit: set_inventory(r, c, 18, V.EIGHTEEN_TOOL_NAMES),
            )
            expect(
                f"#176 {label} as nineteen",
                lambda r, c=commit: set_inventory(r, c, 19, V.NINETEEN_TOOL_NAMES),
            )
            expect(
                f"#176 {label} as twenty-three",
                lambda r, c=commit: set_inventory(r, c, 23, V.TWENTY_THREE_TOOL_NAMES),
            )
            expect(
                f"#176 {label} as current twenty-nine",
                lambda r, c=commit: set_inventory(r, c, 29, V.CURRENT_TOOL_NAMES),
            )
            expect(
                f"#176 {label} as fifteen",
                lambda r, c=commit: set_inventory(r, c, 15, V.FIFTEEN_TOOL_NAMES),
            )
            expect(
                f"#176 {label} sixteen with directory_history_pages instead of file_history_pages",
                lambda r, c=commit: set_inventory(
                    r,
                    c,
                    16,
                    V.FIFTEEN_TOOL_NAMES + ["openxref_directory_history_pages"],
                ),
            )

            def mixed_sixteen_seventeen(report, c=commit):
                set_inventory(report, c, 16, V.SIXTEEN_TOOL_NAMES)
                report["sdk"]["session_setup"]["b"]["tools_listed"] = 17
                report["sdk"]["session_setup"]["b"]["tool_names"] = list(V.SEVENTEEN_TOOL_NAMES)

            expect(f"#176 {label} mixed A16/B17", mixed_sixteen_seventeen)

            def mixed_fifteen_sixteen_176(report, c=commit):
                set_inventory(report, c, 15, V.FIFTEEN_TOOL_NAMES)
                report["sdk"]["session_setup"]["b"]["tools_listed"] = 16
                report["sdk"]["session_setup"]["b"]["tool_names"] = list(V.SIXTEEN_TOOL_NAMES)

            expect(f"#176 {label} mixed A15/B16", mixed_fifteen_sixteen_176)

        # Current clean commit cannot claim historical profiles; current
        # missing/replaced/mixed inventories rejected.
        current_commit = "b0b2ba0970a7eea96e37296beffa5b8044267a26"
        for count, names, tier in (
            (29, V.HISTORICAL_TOOL_NAMES, "twenty_nine_bad_names"),
            (28, V.TWENTY_EIGHT_TOOL_NAMES, "twenty_eight"),
            (27, V.TWENTY_SEVEN_TOOL_NAMES, "twenty_seven"),
            (26, V.TWENTY_SIX_TOOL_NAMES, "twenty_six"),
            (25, V.HISTORICAL_TOOL_NAMES, "twenty_five_bad_names"),
            (25, V.TWENTY_FIVE_TOOL_NAMES, "twenty_five"),
            (24, V.TWENTY_FOUR_TOOL_NAMES, "twenty_four"),
            (23, V.TWENTY_THREE_TOOL_NAMES, "twenty_three"),
            (22, V.TWENTY_TWO_TOOL_NAMES, "twenty_two"),
            (21, V.TWENTY_ONE_TOOL_NAMES, "twenty_one"),
            (20, V.TWENTY_TOOL_NAMES, "twenty"),
            (19, V.NINETEEN_TOOL_NAMES, "nineteen"),
            (18, V.EIGHTEEN_TOOL_NAMES, "eighteen"),
            (17, V.SEVENTEEN_TOOL_NAMES, "seventeen"),
            (16, V.SIXTEEN_TOOL_NAMES, "sixteen"),
            (15, V.FIFTEEN_TOOL_NAMES, "fifteen"),
            (14, V.FOURTEEN_TOOL_NAMES, "fourteen"),
            (13, V.THIRTEEN_TOOL_NAMES, "thirteen"),
            (12, V.TWELVE_TOOL_NAMES, "twelve"),
            (11, V.ELEVEN_TOOL_NAMES, "eleven"),
            (10, V.HISTORICAL_TOOL_NAMES, "ten"),
        ):
            expect(
                f"current as {tier}",
                lambda r, cnt=count, n=names: set_inventory(r, current_commit, cnt, n),
            )
        expect(
            "current twenty-nine replace relationship_neighborhood with duplicate include",
            lambda r: set_inventory(
                r,
                current_commit,
                28,
                [name for name in V.CURRENT_TOOL_NAMES if name != "openxref_relationship_neighborhood"]
                + ["openxref_include"],
            ),
        )
        expect(
            "current twenty-nine replace symbols_substring with duplicate include",
            lambda r: set_inventory(
                r,
                current_commit,
                28,
                [name for name in V.CURRENT_TOOL_NAMES if name != "openxref_symbols_substring"]
                + ["openxref_include"],
            ),
        )

        def mixed_ab(report):
            set_inventory(report, current_commit, 29, V.CURRENT_TOOL_NAMES)
            report["sdk"]["session_setup"]["a"]["tools_listed"] = 17
            report["sdk"]["session_setup"]["a"]["tool_names"] = list(V.SEVENTEEN_TOOL_NAMES)

        expect("current mixed A17/B29", mixed_ab)

        def mixed_old_current(report):
            report["binary"]["build_info"]["commit"] = V.ELEVEN_TOOL_BASELINE_COMMIT
            report["sdk"]["session_setup"]["a"]["tools_listed"] = 11
            report["sdk"]["session_setup"]["a"]["tool_names"] = list(V.ELEVEN_TOOL_NAMES)
            report["sdk"]["session_setup"]["b"]["tools_listed"] = 12
            report["sdk"]["session_setup"]["b"]["tool_names"] = list(V.TWELVE_TOOL_NAMES)

        expect("73e9e06 mixed A11/B12", mixed_old_current)

        def mixed_twelve_current(report):
            report["binary"]["build_info"]["commit"] = V.TWELVE_TOOL_BASELINE_COMMIT
            report["sdk"]["session_setup"]["a"]["tools_listed"] = 12
            report["sdk"]["session_setup"]["a"]["tool_names"] = list(V.TWELVE_TOOL_NAMES)
            report["sdk"]["session_setup"]["b"]["tools_listed"] = 13
            report["sdk"]["session_setup"]["b"]["tool_names"] = list(V.THIRTEEN_TOOL_NAMES)

        expect("2ebdf92 mixed A12/B13", mixed_twelve_current)

        def current_drop_search_ast_one(report):
            set_inventory(report, current_commit, 29, V.CURRENT_TOOL_NAMES)
            report["sdk"]["session_setup"]["b"]["tools_listed"] = 17
            report["sdk"]["session_setup"]["b"]["tool_names"] = list(V.SEVENTEEN_TOOL_NAMES)

        expect("current drop search_ast on B only", current_drop_search_ast_one)

        def old_tier_disguised_as_current(report):
            set_inventory(report, V.HISTORICAL_BASELINE_COMMIT, 29, V.CURRENT_TOOL_NAMES)

        expect("old 8dfdec5 disguised as current twenty-nine", old_tier_disguised_as_current)

        def sixteen_tier_disguised_as_current(report):
            set_inventory(report, "5773a8cc898a30f0da4e126aa50fa802099d367f", 29, V.CURRENT_TOOL_NAMES)

        expect("old #176 5773a8c disguised as current twenty-nine", sixteen_tier_disguised_as_current)

        # P2 regression controls: known 18-tool SHAs cannot claim current 20,
        # classes; current SHA cannot claim 19/18; A/B mixed tiers and
        # replaced/duplicate tool names are rejected while all six 18-tool
        # baseline SHAs and all four 19-tool baseline SHAs remain accepted.
        for label, commit in (
            ("0d87b5e", "0d87b5e0987ef5540408bc29cc31d6914113b2f9"),
            ("97e6166", "97e6166af45e6516814dd545889a6565a5220a7f"),
            ("5d04209", "5d042098edf84b2287391a4e50c03587598e8c00"),
            ("57087a6", "57087a63df8fa2c5530258aed62fdb73ceabcbce"),
            ("1675d6f", "1675d6fbb981775fffdfbf8256bd97287a70131e"),
            ("c93ee32", "c93ee3252492dab0472358b77e0d5761c5fb82a7"),
        ):
            expect(
                f"#245 {label} as current twenty-nine",
                lambda r, c=commit: set_inventory(r, c, 29, V.CURRENT_TOOL_NAMES),
            )
            expect(
                f"#245 {label} as twenty-three",
                lambda r, c=commit: set_inventory(r, c, 23, V.TWENTY_THREE_TOOL_NAMES),
            )
            expect(
                f"#245 {label} as seventeen",
                lambda r, c=commit: set_inventory(r, c, 17, V.SEVENTEEN_TOOL_NAMES),
            )
        expect(
            "current as eighteen",
            lambda r: set_inventory(r, current_commit, 18, V.EIGHTEEN_TOOL_NAMES),
        )

        def eight_then_current(report):
            set_inventory(
                report,
                "c93ee3252492dab0472358b77e0d5761c5fb82a7",
                18,
                V.EIGHTEEN_TOOL_NAMES,
            )
            report["sdk"]["session_setup"]["b"]["tools_listed"] = 19
            report["sdk"]["session_setup"]["b"]["tool_names"] = list(V.NINETEEN_TOOL_NAMES)

        expect("c93ee32 mixed A18/B19", eight_then_current)

        def current_then_eight(report):
            set_inventory(report, current_commit, 29, V.CURRENT_TOOL_NAMES)
            report["sdk"]["session_setup"]["b"]["tools_listed"] = 19
            report["sdk"]["session_setup"]["b"]["tool_names"] = list(V.NINETEEN_TOOL_NAMES)

        expect("current mixed A20/B19", current_then_eight)

        def c93_duplicate_eighteen(report):
            names = list(V.EIGHTEEN_TOOL_NAMES)
            names[names.index("openxref_search_ast")] = "openxref_directory_history_pages"
            set_inventory(
                report,
                "c93ee3252492dab0472358b77e0d5761c5fb82a7",
                18,
                names,
            )

        expect("c93ee32 eighteen replace search_ast with duplicate", c93_duplicate_eighteen)

        def c93_duplicate_list_eighteen(report):
            names = list(V.EIGHTEEN_TOOL_NAMES[:-1]) + [V.EIGHTEEN_TOOL_NAMES[0]]
            set_inventory(
                report,
                "c93ee3252492dab0472358b77e0d5761c5fb82a7",
                18,
                names,
            )

        expect("c93ee32 eighteen duplicate/missing tool", c93_duplicate_list_eighteen)

        # #249 regression controls: known 19-tool SHAs cannot claim current
        # twenty or eighteen; current commit cannot claim nineteen; A/B mixed
        # 19/20 tiers and replaced/duplicate current/19 tools are rejected.
        for label, commit in (
            ("1357a56", "1357a561daa5fe07491127fe28580fd47964bc54"),
            ("f37cc1a", "f37cc1a2644d30f8197a71f09aa8f88b7434cd65"),
            ("b8a0a7d", "b8a0a7d220cdd544816d5521159300852d499597"),
            ("1c1ce90", "1c1ce90f88a0c0bb0c9d86979277fdbc162286de"),
        ):
            expect(
                f"#247 {label} as current twenty-nine",
                lambda r, c=commit: set_inventory(r, c, 29, V.CURRENT_TOOL_NAMES),
            )
            expect(
                f"#247 {label} as twenty-three",
                lambda r, c=commit: set_inventory(r, c, 23, V.TWENTY_THREE_TOOL_NAMES),
            )
            expect(
                f"#247 {label} as eighteen",
                lambda r, c=commit: set_inventory(r, c, 18, V.EIGHTEEN_TOOL_NAMES),
            )
        expect(
            "current as nineteen",
            lambda r: set_inventory(r, current_commit, 19, V.NINETEEN_TOOL_NAMES),
        )

        def nineteen_then_twenty(report):
            set_inventory(
                report,
                "1357a561daa5fe07491127fe28580fd47964bc54",
                19,
                V.NINETEEN_TOOL_NAMES,
            )
            report["sdk"]["session_setup"]["b"]["tools_listed"] = 20
            report["sdk"]["session_setup"]["b"]["tool_names"] = list(V.TWENTY_TOOL_NAMES)

        expect("1357a56 mixed A19/B20", nineteen_then_twenty)

        def nineteen_duplicate(report):
            names = list(V.NINETEEN_TOOL_NAMES)
            names[names.index("openxref_include")] = "openxref_directory_history_pages"
            set_inventory(
                report,
                "1c1ce90f88a0c0bb0c9d86979277fdbc162286de",
                19,
                names,
            )

        expect("1c1ce90 nineteen replace include with duplicate", nineteen_duplicate)

        def current_duplicate_substring(report):
            names = list(V.CURRENT_TOOL_NAMES)
            names[names.index("openxref_symbols_substring")] = "openxref_include"
            set_inventory(report, current_commit, 28, names)

        expect("current twenty-nine replace symbols_substring with duplicate", current_duplicate_substring)

        def current_duplicate_files_basename(report):
            names = list(V.CURRENT_TOOL_NAMES)
            names[names.index("openxref_files_basename")] = "openxref_include"
            set_inventory(report, current_commit, 28, names)

        expect("current twenty-nine replace files_basename with duplicate", current_duplicate_files_basename)

        def current_replace_relationship_neighborhood(report):
            names = list(V.CURRENT_TOOL_NAMES)
            names[names.index("openxref_relationship_neighborhood")] = "openxref_include"
            set_inventory(report, current_commit, 28, names)

        expect("current twenty-nine replace relationship_neighborhood with duplicate", current_replace_relationship_neighborhood)

        def current_replace_mount_file_diff(report):
            names = list(V.CURRENT_TOOL_NAMES)
            names[names.index("openxref_mount_file_diff")] = "openxref_include"
            set_inventory(report, current_commit, 28, names)

        expect("current twenty-nine replace mount_file_diff with duplicate", current_replace_mount_file_diff)

        # #251 regression controls: every known 20-tool merged SHA accepts only
        # exact TWENTY_TOOL_NAMES and rejects current 22 / 21 / 19 / replaced names.
        for label, commit in (
            ("c40f7b5", "c40f7b566b7cbc03b5f03f0030d39ba00caaf53f"),
            ("1cbfeaf", "1cbfeaf879d814f22e6441bd03d3190d5b569bd4"),
            ("98ff8b0", "98ff8b08943d4cbd6a37587893f5394fc3fb68e9"),
            ("d3095d1", "d3095d1854c1cd805b4bd14e6f77427666dea6e4"),
            ("4e9d4ed", "4e9d4edc21157fcde66d1c813cb5e6e778ea652d"),
            ("b882a3f", "b882a3fae89e368716a7eee1801850ad4e1542c5"),
            ("798d630", "798d6308d0296eaad8b78afad1ecb995bf447ad0"),
            ("4397b69", "4397b69852dd45403a04c4e0a51171766580c3a6"),
            ("2bdabb7", "2bdabb777122f5aa8848dcb3cb41284aeb55d4c5"),
        ):
            expect(
                f"#249 {label} as current twenty-nine",
                lambda r, c=commit: set_inventory(r, c, 29, V.CURRENT_TOOL_NAMES),
            )
            expect(
                f"#249 {label} as twenty-three",
                lambda r, c=commit: set_inventory(r, c, 23, V.TWENTY_THREE_TOOL_NAMES),
            )
            expect(
                f"#249 {label} as twenty-one",
                lambda r, c=commit: set_inventory(r, c, 21, V.TWENTY_ONE_TOOL_NAMES),
            )
            expect(
                f"#249 {label} as nineteen",
                lambda r, c=commit: set_inventory(r, c, 19, V.NINETEEN_TOOL_NAMES),
            )

            def duplicate_20_control(r, c=commit):
                names = list(V.TWENTY_TOOL_NAMES)
                names[names.index("openxref_file_symbols")] = "openxref_include"
                set_inventory(r, c, 20, names)

            expect(
                f"#249 {label} twenty replace file_symbols with duplicate",
                duplicate_20_control,
            )

        # A/B mixed 20/22 tiers on a known 20-tool SHA must be rejected.
        def twenty_then_current(r):
            set_inventory(
                r,
                "4397b69852dd45403a04c4e0a51171766580c3a6",
                20,
                V.TWENTY_TOOL_NAMES,
            )
            r["sdk"]["session_setup"]["b"]["tools_listed"] = 23
            r["sdk"]["session_setup"]["b"]["tool_names"] = list(V.TWENTY_THREE_TOOL_NAMES)

        expect("4397b69 mixed A20/B23", twenty_then_current)

        # #253 regression controls: every known 21-tool (#251/#252) merged SHA accepts only
        # exact TWENTY_ONE_TOOL_NAMES and rejects current 22 / 20 / replaced names.
        for label, commit in (
            ("b53e0c8", "b53e0c88124abe438e500e1e7d15054f577770e2"),
            ("00fce2e", "00fce2ecd96cb35e52bfb2aa02220a589a5df052"),
            ("b6c4160", "b6c4160b2cec993d7a757c13f447112946625c28"),
            ("39ea334", "39ea3349e92986a9625ed4c9910ade28d5b2f2eb"),
            ("c68ce93", "c68ce9318a81e700f4efaef0e69009f30528853b"),
        ):
            expect(
                f"#251 {label} as current twenty-nine",
                lambda r, c=commit: set_inventory(r, c, 29, V.CURRENT_TOOL_NAMES),
            )
            expect(
                f"#251 {label} as twenty-three",
                lambda r, c=commit: set_inventory(r, c, 23, V.TWENTY_THREE_TOOL_NAMES),
            )
            expect(
                f"#251 {label} as twenty",
                lambda r, c=commit: set_inventory(r, c, 20, V.TWENTY_TOOL_NAMES),
            )

            def duplicate_21_control(r, c=commit):
                names = list(V.TWENTY_ONE_TOOL_NAMES)
                names[names.index("openxref_symbols_substring")] = "openxref_include"
                set_inventory(r, c, 21, names)

            expect(
                f"#251 {label} twenty-one replace symbols_substring with duplicate",
                duplicate_21_control,
            )

            def mixed_21_22(r, c=commit):
                set_inventory(r, c, 21, V.TWENTY_ONE_TOOL_NAMES)
                r["sdk"]["session_setup"]["b"]["tools_listed"] = 23
                r["sdk"]["session_setup"]["b"]["tool_names"] = list(V.TWENTY_THREE_TOOL_NAMES)

            expect(f"#251 {label} mixed A21/B23", mixed_21_22)

        # #289 regression controls: known 22-tool baseline commits accept only
        # exact TWENTY_TWO_TOOL_NAMES and reject current 23 / 21 / replaced names.
        for label, commit in (
            ("e3ce794", "e3ce794b5dd6a5fa4a382a66cdd78b0d37368989"),
            ("8f05066", "8f05066ea69067bf1a7a626403518044aa2bf82f"),
            ("c6c61f8", "c6c61f8115fc0ef929befb61535ac10bf2f16064"),
        ):
            self.assertIn(commit, V.TWENTY_TWO_TOOL_BASELINE_COMMITS)
            expect(
                f"#253 {label} as current twenty-nine",
                lambda r, c=commit: set_inventory(r, c, 29, V.CURRENT_TOOL_NAMES),
            )
            expect(
                f"#253 {label} as twenty-three",
                lambda r, c=commit: set_inventory(r, c, 23, V.TWENTY_THREE_TOOL_NAMES),
            )
            expect(
                f"#253 {label} as twenty-one",
                lambda r, c=commit: set_inventory(r, c, 21, V.TWENTY_ONE_TOOL_NAMES),
            )
            def duplicate_22_control(r, c=commit):
                names = list(V.TWENTY_TWO_TOOL_NAMES)
                names[names.index("openxref_files_basename")] = "openxref_include"
                set_inventory(r, c, 22, names)
            expect(f"#253 {label} twenty-two replace files_basename with duplicate", duplicate_22_control)

            def mixed_22_23(r, c=commit):
                set_inventory(r, c, 22, V.TWENTY_TWO_TOOL_NAMES)
                r["sdk"]["session_setup"]["b"]["tools_listed"] = 23
                r["sdk"]["session_setup"]["b"]["tool_names"] = list(V.TWENTY_THREE_TOOL_NAMES)
            expect(f"#253 {label} mixed A22/B23", mixed_22_23)

        def current_missing_symbol_details(r):
            set_inventory(
                r,
                current_commit,
                28,
                [name for name in V.CURRENT_TOOL_NAMES if name != "openxref_symbol_details"],
            )
        expect("current twenty-nine missing symbol_details", current_missing_symbol_details)

        def current_missing_relationship_neighborhood(r):
            set_inventory(
                r,
                current_commit,
                28,
                [name for name in V.CURRENT_TOOL_NAMES if name != "openxref_relationship_neighborhood"],
            )
        expect("current twenty-nine missing relationship_neighborhood", current_missing_relationship_neighborhood)

        def current_missing_mount_file_diff(r):
            set_inventory(
                r,
                current_commit,
                28,
                [name for name in V.CURRENT_TOOL_NAMES if name != "openxref_mount_file_diff"],
            )
        expect("current twenty-nine missing mount_file_diff", current_missing_mount_file_diff)

        def current_missing_mount_file_blame(r):
            set_inventory(
                r,
                current_commit,
                28,
                [name for name in V.CURRENT_TOOL_NAMES if name != "openxref_mount_file_blame"],
            )
        expect("current twenty-nine missing mount_file_blame", current_missing_mount_file_blame)

        def current_replace_mount_file_blame(report):
            names = list(V.CURRENT_TOOL_NAMES)
            names[names.index("openxref_mount_file_blame")] = "openxref_include"
            set_inventory(report, current_commit, 28, names)

        expect("current twenty-nine replace mount_file_blame with duplicate", current_replace_mount_file_blame)

        def current_missing_mount_file_history(r):
            set_inventory(
                r,
                current_commit,
                28,
                [name for name in V.CURRENT_TOOL_NAMES if name != "openxref_mount_file_history"],
            )
        expect("current twenty-nine missing mount_file_history", current_missing_mount_file_history)

        def current_replace_mount_file_history(report):
            names = list(V.CURRENT_TOOL_NAMES)
            names[names.index("openxref_mount_file_history")] = "openxref_include"
            set_inventory(report, current_commit, 28, names)

        expect("current twenty-nine replace mount_file_history with duplicate", current_replace_mount_file_history)

        def current_missing_search_literal(r):
            set_inventory(
                r,
                current_commit,
                28,
                [name for name in V.CURRENT_TOOL_NAMES if name != "openxref_search_literal"],
            )
        expect("current twenty-nine missing search_literal", current_missing_search_literal)

        def current_replace_search_literal(report):
            names = list(V.CURRENT_TOOL_NAMES)
            names[names.index("openxref_search_literal")] = "openxref_include"
            set_inventory(report, current_commit, 28, names)

        expect("current twenty-nine replace search_literal with duplicate", current_replace_search_literal)

        def current_missing_symbols_prefix_pages(r):
            set_inventory(
                r,
                current_commit,
                28,
                [name for name in V.CURRENT_TOOL_NAMES if name != "openxref_symbols_prefix_pages"],
            )
        expect("current twenty-nine missing symbols_prefix_pages", current_missing_symbols_prefix_pages)

        def current_replace_symbols_prefix_pages(report):
            names = list(V.CURRENT_TOOL_NAMES)
            names[names.index("openxref_symbols_prefix_pages")] = "openxref_include"
            set_inventory(report, current_commit, 28, names)

        expect("current twenty-nine replace symbols_prefix_pages with duplicate", current_replace_symbols_prefix_pages)

        def current_historical_twenty_eight(r):
            set_inventory(r, current_commit, 28, V.TWENTY_EIGHT_TOOL_NAMES)
        expect("current twenty-nine claiming historical twenty-eight", current_historical_twenty_eight)

        def current_historical_twenty_seven(r):
            set_inventory(r, current_commit, 27, V.TWENTY_SEVEN_TOOL_NAMES)
        expect("current twenty-nine claiming historical twenty-seven", current_historical_twenty_seven)

        def current_historical_twenty_six(r):
            set_inventory(r, current_commit, 26, V.TWENTY_SIX_TOOL_NAMES)
        expect("current twenty-nine claiming historical twenty-six", current_historical_twenty_six)

        def current_historical_twenty_three(r):
            set_inventory(r, current_commit, 23, V.TWENTY_THREE_TOOL_NAMES)
        expect("current twenty-nine claiming historical twenty-three", current_historical_twenty_three)

        def current_historical_twenty_four(r):
            set_inventory(r, current_commit, 24, V.TWENTY_FOUR_TOOL_NAMES)
        expect("current twenty-nine claiming historical twenty-four", current_historical_twenty_four)

        def current_historical_twenty_five(r):
            set_inventory(r, current_commit, 25, V.TWENTY_FIVE_TOOL_NAMES)
        expect("current twenty-nine claiming historical twenty-five", current_historical_twenty_five)

    def test_dirty_binary_or_bad_build_info_rejected(self):
        def dirty(r):
            r["binary"]["build_info"]["dirty"] = True
            r["binary"]["build_info"]["dirty_label"] = "true"
        self.mutate_and_expect(dirty, "binary_invalid")

        def bad_commit(r):
            r["binary"]["build_info"]["commit"] = "not-a-sha"
        self.mutate_and_expect(bad_commit, "binary_invalid")

        def bad_repo_head(r):
            r["binary"]["repo_head"] = "zz"
        self.mutate_and_expect(bad_repo_head, "binary_invalid")

    def test_corpus_and_generation_b_hash_tamper_rejected(self):
        def digest(r):
            r["corpus"]["digest_sha256"] = "0" * 64
        self.mutate_and_expect(digest, "corpus_mismatch")

        def rt_hash(r):
            r["corpus"]["generation_b_extra_file"]["sha256"] = "0" * 64
        self.mutate_and_expect(rt_hash, "corpus_mismatch")

        def rt_bytes(r):
            r["corpus"]["generation_b_extra_file"]["bytes"] += 1
        self.mutate_and_expect(rt_bytes, "corpus_mismatch")

        def language(r):
            r["corpus"]["language_coverage"] = "Python only"
        self.mutate_and_expect(language, "corpus_mismatch")

        def dirty_flag(r):
            r["corpus"]["capture"]["worktree_dirty_after_index"] = False
        self.mutate_and_expect(dirty_flag, "corpus_mismatch")

        def marker(r):
            r["corpus"]["capture"]["dirty_mutations"] = ["append something else"]
        self.mutate_and_expect(marker, "corpus_mismatch")

    def test_task_truth_and_result_category_tamper_rejected(self):
        def truth(r):
            r["tasks"][0]["truth"]["prefix"] = "fake"
        self.mutate_and_expect(truth, "task_truth_mismatch")

        def title(r):
            r["tasks"][2]["title"] += " tampered"
        self.mutate_and_expect(title, "task_truth_mismatch")

        def category(r):
            r["tasks"][1]["result_category"] = "correct"
        self.mutate_and_expect(category, "task_status_mismatch")

    def test_context_merge_and_documentation_boundaries_rejected(self):
        def unsupported_claim(r):
            r["context_merge_coverage"]["unsupported_tools_not_claimed_mergeable"].append("openxref_search")
            r["context_merge_coverage"]["supported_item_kinds_exercised"].append("search")
        self.mutate_and_expect(unsupported_claim, "evidence_mismatch")

        def taxonomy(r):
            del r["benchmark"]["classification_taxonomy"]["unknown"]
        self.mutate_and_expect(taxonomy, "schema_error")

        def metric_def(r):
            r["benchmark"]["metric_definitions"]["effective_data_bytes"] = "token count"
        self.mutate_and_expect(metric_def, "schema_error")

        def latency(r):
            r["benchmark"]["latency_definition"] = "wall time, Diagnostic only, not production SLO"
        self.mutate_and_expect(latency, "schema_error")

        def limitations(r):
            r["limitations"] = [x for x in r["limitations"] if "no claim is made that openxref_context merges unsupported tools" not in x]
        self.mutate_and_expect(limitations, "schema_error")

    def test_timing_and_summary_tamper_rejected(self):
        def min_ms(r):
            r["tasks"][0]["aggregate"]["task_ms"]["min_ms"] += 10
        self.mutate_and_expect(min_ms, "aggregate_mismatch")

        def samples(r):
            r["tasks"][0]["aggregate"]["task_ms"]["samples"][0] += 1
        self.mutate_and_expect(samples, "aggregate_mismatch")

        def call_ms(r):
            r["tasks"][0]["aggregate"]["sum_sdk_call_ms"]["median_ms"] += 1
        self.mutate_and_expect(call_ms, "aggregate_mismatch")

        def repeat_total(r):
            r["warm_repeats"]["repeat_total_task_ms"]["samples"][0] += 50
        self.mutate_and_expect(repeat_total, "aggregate_mismatch")

        def summary(r):
            r["summary"]["success_tasks"] = 6
            r["summary"]["partial_tasks"] = 1
        self.mutate_and_expect(summary, "aggregate_mismatch")

        def forged_ok(r):
            r["ok"] = False
            r["status"] = "failed"
        self.mutate_and_expect(forged_ok, "report_not_success")

        def schema(r):
            r["schema"] = "wrong-schema"
        self.mutate_and_expect(schema, "schema_error")

    def test_cli_exit_codes_and_json(self):
        ok = subprocess.run(
            [sys.executable, str(VERIFIER_PATH), "--report", str(ARTIFACT_PATH)],
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(ok.returncode, 0, ok.stderr)
        payload = json.loads(ok.stdout)
        self.assertTrue(payload["ok"])
        with tempfile.TemporaryDirectory() as tmp:
            bad = copy.deepcopy(self.report)
            bad["tasks"].pop()
            bad_path = Path(tmp) / "bad.json"
            bad_path.write_text(json.dumps(bad), encoding="utf-8")
            failed = subprocess.run(
                [sys.executable, str(VERIFIER_PATH), "--report", str(bad_path)],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(failed.returncode, 0)
            payload = json.loads(failed.stdout)
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["error"]["code"], "task_set_mismatch")
            missing = subprocess.run(
                [sys.executable, str(VERIFIER_PATH), "--report", str(Path(tmp) / "does-not-exist.json")],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(missing.returncode, 0)
            self.assertEqual(json.loads(missing.stdout)["error"]["code"], "input_error")


class BenchmarkCliBoundaryTest(unittest.TestCase):
    def _dummy_binary(self, tmp: str) -> Path:
        dummy = Path(tmp) / "dummy-xref.bin"
        dummy.write_bytes(b"not executed by CLI boundary checks\n")
        return dummy

    def test_refuses_existing_output_and_preserves_content(self):
        with tempfile.TemporaryDirectory() as tmp:
            existing = Path(tmp) / "existing.json"
            existing.write_text("keep-me\n", encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(self._dummy_binary(tmp)), "--corpus", tmp, "--out", str(existing)],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(existing.read_text(encoding="utf-8"), "keep-me\n")
            payload = json.loads(result.stdout)
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["error"]["code"], "output_exists")

    def test_refuses_dangling_symlink_output_without_creating_target(self):
        with tempfile.TemporaryDirectory() as tmp:
            dummy = self._dummy_binary(tmp)
            missing_target = Path(tmp) / "missing-target.json"
            dangling = Path(tmp) / "dangling.json"
            try:
                dangling.symlink_to(missing_target.name)
            except (OSError, NotImplementedError) as exc:
                self.skipTest(f"symlink creation unavailable in this environment: {exc}")
            self.assertTrue(dangling.is_symlink())
            result = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--corpus", tmp, "--out", str(dangling)],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(result.returncode, 0)
            payload = json.loads(result.stdout)
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["error"]["code"], "output_symlink")
            self.assertFalse(missing_target.exists(), "dangling symlink target must not be created on refusal")
            self.assertTrue(dangling.is_symlink(), "dangling symlink must remain untouched")

            existing_target = Path(tmp) / "existing-target.json"
            existing_target.write_text("keep-existing\n", encoding="utf-8")
            existing_link = Path(tmp) / "existing-link.json"
            try:
                existing_link.symlink_to(existing_target.name)
            except (OSError, NotImplementedError) as exc:
                self.skipTest(f"symlink creation unavailable in this environment: {exc}")
            second = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--corpus", tmp, "--out", str(existing_link)],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(second.returncode, 0)
            self.assertEqual(json.loads(second.stdout)["error"]["code"], "output_symlink")
            self.assertEqual(existing_target.read_text(encoding="utf-8"), "keep-existing\n")

    def test_rejects_invalid_repeats_missing_corpus_and_missing_parent(self):
        with tempfile.TemporaryDirectory() as tmp:
            dummy = self._dummy_binary(tmp)
            bad_repeats = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--fetch", "--repeats", "2"],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(bad_repeats.returncode, 0)
            self.assertEqual(json.loads(bad_repeats.stdout)["error"]["code"], "invalid_argument")

            missing_corpus = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--out", str(Path(tmp) / "new.json")],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(missing_corpus.returncode, 0)
            self.assertEqual(json.loads(missing_corpus.stdout)["error"]["code"], "corpus_required")

            missing_parent = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(dummy), "--corpus", tmp, "--out", str(Path(tmp) / "absent" / "new.json")],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(missing_parent.returncode, 0)
            self.assertEqual(json.loads(missing_parent.stdout)["error"]["code"], "output_parent_missing")

            missing_binary = subprocess.run(
                [sys.executable, str(BENCH_PATH), "--binary", str(Path(tmp) / "no-such.exe"), "--corpus", tmp, "--out", str(Path(tmp) / "new2.json")],
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertNotEqual(missing_binary.returncode, 0)
            self.assertEqual(json.loads(missing_binary.stdout)["error"]["code"], "binary_not_found")


if __name__ == "__main__":
    unittest.main(verbosity=2)
