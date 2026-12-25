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
        self.assertEqual(len(V.CURRENT_TOOL_NAMES), 17)
        self.assertEqual(
            V.SIXTEEN_TOOL_BASELINE_COMMITS,
            {
                "333fcda7eead5586f4345c2d07ad1f51a3195ec6",
                "5773a8cc898a30f0da4e126aa50fa802099d367f",
            },
        )
        self.assertIn("openxref_file_diff", V.FOURTEEN_TOOL_NAMES)
        self.assertNotIn("openxref_directory_history", V.FOURTEEN_TOOL_NAMES)
        self.assertIn("openxref_directory_history", V.FIFTEEN_TOOL_NAMES)
        self.assertNotIn("openxref_file_history_pages", V.FIFTEEN_TOOL_NAMES)
        self.assertIn("openxref_file_history_pages", V.SIXTEEN_TOOL_NAMES)
        self.assertNotIn("openxref_directory_history_pages", V.SIXTEEN_TOOL_NAMES)
        self.assertIn("openxref_directory_history_pages", V.CURRENT_TOOL_NAMES)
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

        # Every other clean commit is the current seventeen-tool profile.
        current = copy.deepcopy(self.report)
        current["binary"]["build_info"]["commit"] = "b0b2ba0970a7eea96e37296beffa5b8044267a26"
        for side in ("a", "b"):
            current["sdk"]["session_setup"][side]["tools_listed"] = 17
            current["sdk"]["session_setup"][side]["tool_names"] = list(V.CURRENT_TOOL_NAMES)
        names = current["sdk"]["session_setup"]["a"]["tool_names"]
        self.assertIn("openxref_file_find", names)
        self.assertIn("openxref_file_blame", names)
        self.assertIn("openxref_file_history", names)
        self.assertIn("openxref_file_diff", names)
        self.assertIn("openxref_directory_history", names)
        self.assertIn("openxref_file_history_pages", names)
        self.assertIn("openxref_directory_history_pages", names)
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
        expect("old baseline as seventeen", lambda r: set_inventory(r, V.HISTORICAL_BASELINE_COMMIT, 17, V.CURRENT_TOOL_NAMES))

        # 73e9e06 baseline cannot claim twelve or any later profile.
        for count, names, label in (
            (12, V.TWELVE_TOOL_NAMES, "twelve"),
            (13, V.THIRTEEN_TOOL_NAMES, "thirteen"),
            (14, V.FOURTEEN_TOOL_NAMES, "fourteen"),
            (15, V.FIFTEEN_TOOL_NAMES, "fifteen"),
            (16, V.SIXTEEN_TOOL_NAMES, "sixteen"),
            (17, V.CURRENT_TOOL_NAMES, "seventeen"),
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
            (17, V.CURRENT_TOOL_NAMES, "seventeen"),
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
                (17, V.CURRENT_TOOL_NAMES, "seventeen"),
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
                (17, V.CURRENT_TOOL_NAMES, "seventeen"),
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
                r, V.FIFTEEN_TOOL_BASELINE_COMMIT, 17, V.CURRENT_TOOL_NAMES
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

        # Both #176 baseline commits cannot claim seventeen/fifteen or replace
        # file_history_pages with directory_history_pages, nor mix A/B tiers.
        for label, commit in (
            ("333fcda", "333fcda7eead5586f4345c2d07ad1f51a3195ec6"),
            ("5773a8c", "5773a8cc898a30f0da4e126aa50fa802099d367f"),
        ):
            expect(
                f"#176 {label} as seventeen",
                lambda r, c=commit: set_inventory(r, c, 17, V.CURRENT_TOOL_NAMES),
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
                report["sdk"]["session_setup"]["b"]["tool_names"] = list(V.CURRENT_TOOL_NAMES)

            expect(f"#176 {label} mixed A16/B17", mixed_sixteen_seventeen)

            def mixed_fifteen_sixteen_176(report, c=commit):
                set_inventory(report, c, 15, V.FIFTEEN_TOOL_NAMES)
                report["sdk"]["session_setup"]["b"]["tools_listed"] = 16
                report["sdk"]["session_setup"]["b"]["tool_names"] = list(V.SIXTEEN_TOOL_NAMES)

            expect(f"#176 {label} mixed A15/B16", mixed_fifteen_sixteen_176)

        # Current clean commit cannot claim historical profiles; current
        # sixteen/seventeen with missing/replaced/mixed inventories rejected.
        current_commit = "b0b2ba0970a7eea96e37296beffa5b8044267a26"
        for count, names, tier in (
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
            "current seventeen replace directory_history_pages with duplicate file_history_pages",
            lambda r: set_inventory(
                r,
                current_commit,
                17,
                V.SIXTEEN_TOOL_NAMES + ["openxref_file_history_pages"],
            ),
        )

        def mixed_ab(report):
            set_inventory(report, current_commit, 17, V.CURRENT_TOOL_NAMES)
            report["sdk"]["session_setup"]["a"]["tools_listed"] = 16
            report["sdk"]["session_setup"]["a"]["tool_names"] = list(V.SIXTEEN_TOOL_NAMES)

        expect("current mixed A16/B17", mixed_ab)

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

        def current_drop_directory_history_pages_one(report):
            set_inventory(report, current_commit, 17, V.CURRENT_TOOL_NAMES)
            report["sdk"]["session_setup"]["b"]["tools_listed"] = 16
            report["sdk"]["session_setup"]["b"]["tool_names"] = list(V.SIXTEEN_TOOL_NAMES)

        expect("current drop directory_history_pages on B only", current_drop_directory_history_pages_one)

        def old_tier_disguised_as_current(report):
            set_inventory(report, V.HISTORICAL_BASELINE_COMMIT, 17, V.CURRENT_TOOL_NAMES)

        expect("old 8dfdec5 disguised as current seventeen", old_tier_disguised_as_current)

        def sixteen_tier_disguised_as_current(report):
            set_inventory(report, "5773a8cc898a30f0da4e126aa50fa802099d367f", 17, V.CURRENT_TOOL_NAMES)

        expect("old #176 5773a8c disguised as current seventeen", sixteen_tier_disguised_as_current)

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
