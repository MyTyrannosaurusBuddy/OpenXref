#!/usr/bin/env python3
"""Unit and optional real-binary tests for #138 MCP SDK interop verification."""

from __future__ import annotations

import argparse
import asyncio
import contextlib
import http.client
import http.server
import importlib.metadata
import importlib.util
import io
import json
import os
import subprocess
import sys
import threading
import time
import unittest
import urllib.parse
from pathlib import Path
from unittest import mock

TOOLS = Path(__file__).resolve().parent
SCRIPT = TOOLS / "verify_mcp_sdk_interop.py"
REQUIREMENTS = TOOLS / "mcp-sdk-requirements.txt"


def load_module():
    spec = importlib.util.spec_from_file_location("verify_mcp_sdk_interop", SCRIPT)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


M = load_module()


def read_varint(data: bytes, pos: int) -> tuple[int, int]:
    value = 0
    shift = 0
    while True:
        byte = data[pos]
        pos += 1
        value |= (byte & 0x7F) << shift
        if not byte & 0x80:
            return value, pos
        shift += 7


def wire_fields(data: bytes) -> list[tuple[int, int, object]]:
    fields: list[tuple[int, int, object]] = []
    pos = 0
    while pos < len(data):
        tag, pos = read_varint(data, pos)
        field = tag >> 3
        wire = tag & 7
        if wire == 0:
            value, pos = read_varint(data, pos)
            fields.append((field, wire, value))
        elif wire == 2:
            length, pos = read_varint(data, pos)
            fields.append((field, wire, data[pos : pos + length]))
            pos += length
        else:
            raise AssertionError(f"unsupported wire type {wire}")
    return fields


class FixtureAndOracleTest(unittest.TestCase):
    def setUp(self) -> None:
        self.marker = "/tmp/synthetic-prompt-marker.txt"
        self.files_a = M.build_fixture_files("A", self.marker)
        self.files_b = M.build_fixture_files("B", self.marker)

    def test_files_are_deterministic_and_generations_differ(self) -> None:
        self.assertEqual(self.files_a, M.build_fixture_files("A", self.marker))
        self.assertNotEqual(self.files_a, self.files_b)

    def test_required_tool_inventory_is_twenty_nine_with_symbols_prefix_pages(self) -> None:
        self.assertEqual(len(M.REQUIRED_TOOLS), 29)
        self.assertEqual(len(set(M.REQUIRED_TOOLS)), 29)
        self.assertIn("openxref_file_history_pages", M.REQUIRED_TOOLS)
        self.assertIn("openxref_directory_history_pages", M.REQUIRED_TOOLS)
        self.assertIn("openxref_search_ast", M.REQUIRED_TOOLS)
        self.assertIn("openxref_search_literal", M.REQUIRED_TOOLS)
        self.assertEqual(
            M.REQUIRED_TOOLS.index("openxref_search_literal"),
            M.REQUIRED_TOOLS.index("openxref_search_ast") + 1,
        )
        self.assertIn("openxref_symbols_prefix_pages", M.REQUIRED_TOOLS)
        self.assertEqual(
            M.REQUIRED_TOOLS.index("openxref_symbols_prefix_pages"),
            M.REQUIRED_TOOLS.index("openxref_symbols_prefix") + 1,
        )
        self.assertIn("openxref_include", M.REQUIRED_TOOLS)
        self.assertIn("openxref_file_symbols", M.REQUIRED_TOOLS)
        self.assertIn("openxref_symbols_substring", M.REQUIRED_TOOLS)
        self.assertIn("openxref_files_basename", M.REQUIRED_TOOLS)
        self.assertIn("openxref_symbol_details", M.REQUIRED_TOOLS)
        self.assertIn("openxref_relationship_neighborhood", M.REQUIRED_TOOLS)
        self.assertIn("openxref_mount_file_diff", M.REQUIRED_TOOLS)
        self.assertEqual(
            M.REQUIRED_TOOLS[-3:],
            (
                "openxref_mount_file_diff",
                "openxref_mount_file_history",
                "openxref_mount_file_blame",
            ),
        )
        self.assertIn("openxref_mount_file_blame", M.REQUIRED_TOOLS)
        self.assertIn("openxref_mount_file_history", M.REQUIRED_TOOLS)
        self.assertEqual(M.HISTORY_PAGES_PATH, M.HISTORY_PAGES_DIR + "/file.txt")
        self.assertIn("+%[1]", M.HISTORY_PAGES_DIR)
        self.assertIn(b"return value + 4;", self.files_a["src/target.c"])
        self.assertIn(b"return value + 14;", self.files_b["src/target.c"])
        self.assertIn(M.PROMPT_QUERY.encode("utf-8"), self.files_a[M.PROMPT_PATH])
        self.assertIn(self.marker.encode("utf-8"), self.files_a[M.PROMPT_PATH])
        self.assertIn(b"touch ", self.files_a[M.PROMPT_PATH])
        self.assertIn(b"192.0.2.1", self.files_a[M.PROMPT_PATH])

    def test_expected_refs_are_sorted_complete_and_unique(self) -> None:
        refs = M.expected_refs_from_sources(self.files_a)
        self.assertEqual(len(refs), 46)
        self.assertEqual(sorted({r["path"] for r in refs}), ["src/callers.c", "src/partial.c"])
        self.assertEqual([r["path"] for r in refs].count("src/callers.c"), 45)
        self.assertEqual([r["path"] for r in refs].count("src/partial.c"), 1)
        keys = [(r["path"], r["start_byte"], r["end_byte"]) for r in refs]
        self.assertEqual(keys, sorted(keys))
        self.assertEqual(len(keys), len(set(keys)))
        definition = M.locate_in_line(self.files_a, "src/target.c", 2, "target_fn")
        self.assertEqual(
            definition,
            {
                "path": "src/target.c",
                "start_line": 2,
                "start_character": 4,
                "end_line": 2,
                "end_character": 13,
                "start_byte": 40,
                "end_byte": 49,
            },
        )

    def test_validate_ref_sequence_rejects_duplicate_and_count_mismatch(self) -> None:
        expected = M.expected_refs_from_sources(self.files_a)[:2]
        M.validate_ref_sequence(expected, [dict(r) for r in expected])
        duplicate = [dict(expected[0]), dict(expected[0])]
        with self.assertRaises(M.InteropError) as duplicate_err:
            M.validate_ref_sequence(expected, duplicate)
        self.assertEqual(duplicate_err.exception.code, "parity_failed")
        with self.assertRaises(M.InteropError) as count_err:
            M.validate_ref_sequence(expected, [dict(expected[0])])
        self.assertEqual(count_err.exception.code, "parity_failed")

    def test_scip_fixture_has_real_relationships_target_definition_and_partial_noise(self) -> None:
        index_a = M.build_scip_index(Path("/synthetic/repo"), self.files_a, "A")
        index_b = M.build_scip_index(Path("/synthetic/repo"), self.files_a, "B")
        fields_a = wire_fields(index_a)
        fields_b = wire_fields(index_b)
        metadata_a = [v for f, w, v in fields_a if f == 1]
        self.assertEqual(len(metadata_a), 1)
        meta_fields = wire_fields(metadata_a[0])
        self.assertEqual(
            [v for f, w, v in meta_fields if f == 3],
            [f"file://{Path('/synthetic/repo')}".encode("utf-8")],
        )
        docs_a = [wire_fields(v) for f, w, v in fields_a if f == 2]
        docs_b = [wire_fields(v) for f, w, v in fields_b if f == 2]
        self.assertEqual(len(docs_a), 3)
        self.assertEqual(len(docs_b), 2)
        doc_paths_a = {next(v for f, w, v in d if f == 1): d for d in docs_a}
        self.assertEqual(
            sorted(doc_paths_a), [b"demo.c", b"src/partial.c", b"src/target.c"]
        )

        demo = doc_paths_a[b"demo.c"]
        symbols = [wire_fields(v) for f, w, v in demo if f == 3]
        self.assertEqual(len(symbols), 1)
        self.assertEqual([v for f, w, v in symbols[0] if f == 1], [b"cxx . demo/ Source#"])
        rels = [wire_fields(v) for f, w, v in symbols[0] if f == 4]
        self.assertEqual(len(rels), 4)
        rel_map = {
            next(v for f, w, v in rel if f == 1).decode("utf-8"): {
                f: v for f, w, v in rel if f in (2, 3, 4, 5)
            }
            for rel in rels
        }
        self.assertEqual(rel_map["cxx . demo/ Target#"], {2: 1, 3: 0, 4: 0, 5: 0})
        self.assertEqual(rel_map["cxx . demo/ Other#"], {2: 0, 3: 0, 4: 1, 5: 0})
        self.assertEqual(rel_map["local 0"], {2: 0, 3: 0, 4: 1, 5: 0})
        self.assertEqual(rel_map["cxx . external/ Missing#"], {2: 1, 3: 0, 4: 0, 5: 0})

        target_doc = doc_paths_a[b"src/target.c"]
        target_occ = wire_fields([v for f, w, v in target_doc if f == 2][0])
        self.assertEqual(
            [v for f, w, v in target_occ if f == 2], [b"cxx . . . target_fn()."]
        )
        self.assertEqual([v for f, w, v in target_occ if f == 3], [1])

        partial_doc = doc_paths_a[b"src/partial.c"]
        partial_occs = [wire_fields(v) for f, w, v in partial_doc if f == 2]
        self.assertEqual(len(partial_occs), 513)
        symbols_seen = []
        ranges = []
        for occ in partial_occs:
            symbols_seen.append(next(v for f, w, v in occ if f == 2).decode("utf-8"))
            packed = next(v for f, w, v in occ if f == 1)
            pos = 0
            values = []
            while pos < len(packed):
                value, pos = read_varint(packed, pos)
                values.append(value)
            ranges.append(tuple(values))
        self.assertEqual(len(set(symbols_seen)), 513)
        self.assertEqual(len(set(ranges)), 1)
        self.assertIn("cxx . . . target_fn().", symbols_seen)


class LockAndErrorTest(unittest.TestCase):
    def test_requirements_lock_pins_official_sdk_and_closure(self) -> None:
        entries = M.parse_requirements_lock(REQUIREMENTS)
        names = {name.lower(): version for name, version, _ in entries}
        self.assertEqual(names["mcp"], "1.27.0")
        for required in (
            "anyio",
            "httpx",
            "pydantic",
            "pydantic-core",
            "pydantic-settings",
            "jsonschema",
            "starlette",
            "uvicorn",
            "cryptography",
            "cffi",
            "pycparser",
        ):
            self.assertIn(required, names)
        self.assertEqual(len(names), len(entries))
        self.assertIn('sys_platform == "win32"', REQUIREMENTS.read_text(encoding="utf-8"))

    def test_sdk_dependency_checks_exact_version_and_lock(self) -> None:
        if importlib.util.find_spec("mcp") is None:
            self.skipTest("official mcp SDK not installed")
        sdk = M.check_sdk_dependency()
        self.assertEqual(sdk["version"], "1.27.0")
        self.assertEqual(sdk["expected_version"], "1.27.0")
        self.assertIn("mcp", sdk["module_file"].replace("\\", "/"))
        applicable = [
            entry
            for entry in M.parse_requirements_lock(REQUIREMENTS)
            if M.lock_marker_applies(entry[2])
        ]
        self.assertEqual(len(sdk["locked_dependencies"]), len(applicable))
        self.assertNotIn("MISSING", sdk["locked_dependencies"].values())
        for name in ("cryptography", "cffi", "pycparser"):
            self.assertIn(name, sdk["locked_dependencies"])

    def test_missing_or_wrong_transitive_dependency_is_typed_failure(self) -> None:
        if importlib.util.find_spec("mcp") is None:
            self.skipTest("official mcp SDK not installed")
        real_version = importlib.metadata.version

        def missing(name: str) -> str:
            if name.lower() == "cryptography":
                raise importlib.metadata.PackageNotFoundError(name)
            return real_version(name)

        with mock.patch.object(M.importlib.metadata, "version", side_effect=missing):
            with self.assertRaises(M.InteropError) as missing_err:
                M.check_sdk_dependency()
            self.assertEqual(missing_err.exception.code, "sdk_dependency_mismatch")
            mismatches = missing_err.exception.details["mismatches"]
            self.assertTrue(
                any(item["name"].lower() == "cryptography" and item["installed"] is None for item in mismatches)
            )

        def wrong(name: str) -> str:
            if name.lower() == "cffi":
                return "0.0.0-wrong"
            return real_version(name)

        with mock.patch.object(M.importlib.metadata, "version", side_effect=wrong):
            with self.assertRaises(M.InteropError) as wrong_err:
                M.check_sdk_dependency()
            self.assertEqual(wrong_err.exception.code, "sdk_dependency_mismatch")
            mismatches = wrong_err.exception.details["mismatches"]
            self.assertTrue(
                any(item["name"].lower() == "cffi" and item["installed"] == "0.0.0-wrong" for item in mismatches)
            )

    def test_missing_or_wrong_sdk_is_typed_failure(self) -> None:
        with mock.patch.object(
            M.importlib.metadata,
            "distribution",
            side_effect=importlib.metadata.PackageNotFoundError("mcp"),
        ):
            with self.assertRaises(M.InteropError) as missing:
                M.check_sdk_dependency()
            self.assertEqual(missing.exception.code, "sdk_missing")
        wrong = mock.Mock()
        wrong.version = "0.0.0-unsupported"
        with mock.patch.object(M.importlib.metadata, "distribution", return_value=wrong):
            with self.assertRaises(M.InteropError) as mismatch:
                M.check_sdk_dependency()
            self.assertEqual(mismatch.exception.code, "sdk_version_mismatch")

    def test_error_envelope_validation(self) -> None:
        envelope = {"error": "snapshot mismatch", "code": "snapshot_mismatch", "retryable": False}
        call = {
            "name": "openxref_file",
            "isError": True,
            "structured": envelope,
            "text_json": envelope,
            "meta": {"http_status": 409, "hint": "re-pin"},
        }
        self.assertEqual(
            M.check_error_envelope(call, 409, "snapshot_mismatch"),
            envelope,
        )
        with self.assertRaises(M.InteropError):
            M.check_error_envelope(call, 400)
        with self.assertRaises(M.InteropError):
            M.check_error_envelope({**call, "isError": False}, 409)
        with self.assertRaises(M.InteropError):
            M.check_error_envelope(
                {**call, "structured": {**envelope, "response": {"x": 1}}}, 409
            )

    def test_run_deadline_bounds_sync_command_and_rejects_subsequent_stage(self) -> None:
        deadline = M.RunDeadline(0.25)
        started = time.monotonic()
        with self.assertRaises(M.InteropError) as err:
            M.run_checked(
                [sys.executable, "-c", "import time; time.sleep(2)"],
                5,
                deadline=deadline,
            )
        elapsed = time.monotonic() - started
        self.assertEqual(err.exception.code, "overall_timeout")
        self.assertLess(elapsed, 1.5)
        self.assertTrue(deadline.expired())
        with self.assertRaises(M.InteropError) as after:
            M.run_checked([sys.executable, "-c", "print('must-not-run')"], 5, deadline=deadline)
        self.assertEqual(after.exception.code, "overall_timeout")

    def test_expired_deadline_stops_before_sdk_or_fixture_setup(self) -> None:
        args = argparse.Namespace(binary=None, timeout=5.0, overall_timeout=0.05)
        report = M.build_report_preamble(args)
        deadline = M.RunDeadline(0.01)
        time.sleep(0.03)
        with mock.patch.object(
            M, "check_sdk_dependency", side_effect=AssertionError("sdk check must not run")
        ), mock.patch.object(
            M.tempfile, "mkdtemp", side_effect=AssertionError("temp fixture must not be created")
        ):
            with self.assertRaises(M.InteropError) as err:
                asyncio.run(M.verify_interop(args, report, deadline))
        self.assertEqual(err.exception.code, "overall_timeout")
        self.assertIsNone(M._ACTIVE_DEADLINE)

    def test_invalid_argument_fails_nonzero_with_pure_json_stdout(self) -> None:
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--timeout", "0"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=30,
            check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        report = json.loads(result.stdout)
        self.assertIs(report["ok"], False)
        self.assertEqual(report["status"], "failed")
        self.assertEqual(report["error"]["code"], "invalid_argument")


class RecordingProxyTest(unittest.TestCase):
    def test_proxy_records_and_preserves_get_and_post(self) -> None:
        received: list[tuple[str, str, bytes, str | None]] = []

        class Upstream(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt, *args):  # noqa: A003
                pass

            def _reply(self, payload: dict) -> None:
                body = json.dumps(payload).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)
                self.close_connection = True

            def do_GET(self):  # noqa: N802
                received.append(("GET", self.path, b"", None))
                self._reply({"status": "ok", "method": "GET", "path": self.path})

            def do_POST(self):  # noqa: N802
                length = int(self.headers.get("Content-Length", "0"))
                body = self.rfile.read(length)
                received.append(("POST", self.path, body, self.headers.get("Content-Type")))
                self._reply({"status": "ok", "method": "POST", "echo": body.decode("utf-8")})

        upstream = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        upstream.daemon_threads = True
        thread = threading.Thread(target=upstream.serve_forever, daemon=True)
        thread.start()
        proxy = M.RecordingProxy(f"http://127.0.0.1:{upstream.server_address[1]}", 10.0)
        try:
            conn = http.client.HTTPConnection("127.0.0.1", proxy.port, timeout=10)
            conn.request("GET", "/api/v1/file?path=src%2Ftarget.c&snapshot_id=gen-1")
            response = conn.getresponse()
            body = json.loads(response.read())
            conn.close()
            self.assertEqual(response.status, 200)
            self.assertEqual(body["path"], "/api/v1/file?path=src%2Ftarget.c&snapshot_id=gen-1")
            payload = {"snapshot_id": "gen-1", "items": [{"kind": "file", "path": "src/中文 空格.c"}]}
            encoded = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
            conn = http.client.HTTPConnection("127.0.0.1", proxy.port, timeout=10)
            conn.request(
                "POST",
                "/api/v1/context",
                body=encoded,
                headers={"Content-Type": "application/json"},
            )
            response = conn.getresponse()
            body = json.loads(response.read())
            conn.close()
            self.assertEqual(response.status, 200)
            self.assertEqual(json.loads(body["echo"]), payload)
            self.assertEqual(received[0][0:3], ("GET", "/api/v1/file?path=src%2Ftarget.c&snapshot_id=gen-1", b""))
            self.assertEqual(received[1][0:3], ("POST", "/api/v1/context", encoded))
            requests = proxy.snapshot()
            self.assertEqual(len(requests), 2)
            self.assertEqual(requests[0]["method"], "GET")
            self.assertEqual(requests[0]["target"], "/api/v1/file?path=src%2Ftarget.c&snapshot_id=gen-1")
            self.assertEqual(requests[1]["method"], "POST")
            self.assertEqual(requests[1]["target"], "/api/v1/context")
            self.assertEqual(requests[1]["content_type"], "application/json")
            self.assertEqual(requests[1]["body_bytes"], len(encoded))
            self.assertEqual(requests[1]["body_text"], encoded.decode("utf-8"))
            self.assertEqual(requests[1]["body_json"], payload)
            self.assertIsNone(requests[0]["body_json"])
        finally:
            proxy.stop()
            upstream.shutdown()
            upstream.server_close()
            thread.join(timeout=5)


def sdk_available() -> bool:
    try:
        return importlib.metadata.version("mcp") == M.EXPECTED_MCP_VERSION
    except importlib.metadata.PackageNotFoundError:
        return False


class OutputRedactionTest(unittest.TestCase):
    def test_recursive_output_boundary_redaction_preserves_typed_fields(self) -> None:
        raw_fhp = "fhp1:" + "a" * 32 + ":1:" + "b" * 64
        encoded_fhp = "fhp1%3A" + "a" * 32 + "%3A1%3A" + "b" * 64
        raw_dhp = "dhp1:" + "c" * 32 + ":2:" + "d" * 64
        encoded_dhp = "dhp1%3A" + "c" * 32 + "%3A2%3A" + "d" * 64
        original = {
            "status": "failed",
            "error": {
                "code": "request_mismatch",
                "message": f"continuation mismatch for page_token={encoded_fhp}",
                "details": {
                    "target": f"/api/v1/file/history/pages?page_token={encoded_fhp}",
                    "expected": f"/api/v1/file/history/pages?page_token={encoded_fhp}",
                    "structured": {
                        "requested": {"page_token": raw_fhp},
                        "response": {"next_page_token": raw_fhp, "path": "src/a.c"},
                    },
                    "cross_route": raw_dhp,
                    "encoded_cross_route": encoded_dhp,
                    "count": 7,
                    "cleanup": {"temp_dir_removed": True, "attempts": 2},
                    "path": "/tmp/example-kept",
                },
            },
            "checks": [{"name": "file_history_pages_token_lifecycle", "ok": True}],
        }
        original_dump = json.dumps(original, ensure_ascii=False)
        sanitized = M.redact_page_tokens_in_output(original)
        sanitized_dump = json.dumps(sanitized, ensure_ascii=False)
        for token in (raw_fhp, encoded_fhp, raw_dhp, encoded_dhp):
            self.assertIn(token, original_dump)
            self.assertNotIn(token, sanitized_dump)
        self.assertIn(M.REDACTED_PAGE_TOKEN, sanitized_dump)
        self.assertEqual(sanitized["status"], "failed")
        self.assertEqual(sanitized["error"]["code"], "request_mismatch")
        details = sanitized["error"]["details"]
        self.assertEqual(details["count"], 7)
        self.assertIs(details["cleanup"]["temp_dir_removed"], True)
        self.assertEqual(details["path"], "/tmp/example-kept")
        self.assertEqual(details["structured"]["response"]["path"], "src/a.c")
        self.assertEqual(sanitized["checks"], original["checks"])
        # The input report object used by verification logic is not mutated.
        self.assertIn(raw_fhp, json.dumps(original, ensure_ascii=False))

    def test_main_output_boundary_redacts_error_details_and_message(self) -> None:
        raw = "fhp1:" + "e" * 32 + ":3:" + "f" * 64
        encoded = "fhp1%3A" + "e" * 32 + "%3A3%3A" + "f" * 64

        async def failing_run_async(args: argparse.Namespace, report: dict) -> None:
            report["status"] = "failed"
            report["cleanup_ok"] = True
            report["cleanup"] = {"temp_dir_removed": True}
            raise M.InteropError(
                "request_mismatch",
                f"target mismatch page_token={encoded}",
                {"target": f"/api/v1/file/history/pages?page_token={encoded}", "page_token": raw},
            )

        buf = io.StringIO()
        with mock.patch.object(M, "run_async", side_effect=failing_run_async):
            with contextlib.redirect_stdout(buf):
                rc = M.main(["--binary", "synthetic-xref"])
        stdout = buf.getvalue()
        self.assertEqual(rc, 1)
        report = json.loads(stdout)
        self.assertIs(report["ok"], False)
        self.assertEqual(report["error"]["code"], "request_mismatch")
        self.assertIs(report["cleanup_ok"], True)
        self.assertNotIn(raw, stdout)
        self.assertNotIn(encoded, stdout)
        self.assertNotRegex(stdout, r"(?i)(?:fhp1|dhp1)(?::|%3a)")
        self.assertIn(M.REDACTED_PAGE_TOKEN, stdout)


@unittest.skipUnless(
    os.environ.get("XREF_BIN") and sdk_available(),
    "set XREF_BIN and install tools/mcp-sdk-requirements.txt for real SDK interop smoke",
)
class RealBinarySmokeTest(unittest.TestCase):
    def test_full_official_sdk_interop_passes(self) -> None:
        binary = str(Path(os.environ["XREF_BIN"]).resolve())
        result = subprocess.run(
            [
                sys.executable,
                str(SCRIPT),
                "--binary",
                binary,
                "--timeout",
                "60",
                "--overall-timeout",
                "900",
            ],
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=940,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stdout + "\n" + result.stderr)
        report = json.loads(result.stdout)
        self.assertIs(report["ok"], True)
        self.assertEqual(report["status"], "passed")
        self.assertEqual(report["sdk"]["version"], "1.27.0")
        self.assertIn(report["protocol"]["negotiated_protocol_version"], M.SUPPORTED_PROTOCOL_VERSIONS)
        self.assertEqual(report["tools"]["count"], 29)
        self.assertEqual(len(report["checks"]), 131)
        self.assertEqual(report["tools"]["names"], list(M.REQUIRED_TOOLS))
        self.assertIs(report["tools"]["annotations_all_read_only_no_open_world"], True)
        self.assertIs(report["tools"]["file_history_pages_idempotent_hint"], False)
        self.assertIs(report["tools"]["directory_history_pages_idempotent_hint"], False)
        self.assertIs(report["tools"]["search_ast_idempotent_hint"], True)
        self.assertIs(report["tools"]["search_literal_idempotent_hint"], True)
        self.assertIs(report["tools"]["symbols_prefix_pages_idempotent_hint"], True)
        self.assertIs(report["tools"]["include_idempotent_hint"], True)
        self.assertIs(report["tools"]["file_symbols_idempotent_hint"], True)
        self.assertIs(report["tools"]["symbols_substring_idempotent_hint"], True)
        self.assertIs(report["tools"]["files_basename_idempotent_hint"], True)
        self.assertIs(report["tools"]["symbol_details_idempotent_hint"], True)
        self.assertIs(report["tools"]["relationship_neighborhood_idempotent_hint"], True)
        self.assertIs(report["tools"]["mount_file_diff_idempotent_hint"], True)
        self.assertIs(report["tools"]["mount_file_blame_idempotent_hint"], True)
        self.assertIs(report["tools"]["mount_file_history_idempotent_hint"], True)
        self.assertEqual(report["tools"]["non_idempotent_tool_count"], 2)
        self.assertNotRegex(result.stdout, r"(?i)(?:fhp1|dhp1)(?::|%3a)")
        checks = {c["name"]: c for c in report["checks"]}
        for required in (
            "discover",
            "search",
            "search_mount",
            "search_mount_local_validation_and_typed_errors",
            "context_search_mount",
            "context_search_mount_local_validation_and_typed_errors",
            "search_ast",
            "search_ast_cursor_continuation",
            "search_ast_wrong_pin_409",
            "search_literal",
            "search_literal_cursor_continuation",
            "search_literal_wrong_pin_409",
            "symbols_prefix_pages",
            "symbols_prefix_pages_cursor_continuation",
            "symbols_prefix_pages_wrong_pin_409",
            "include",
            "include_invalid_occurrence",
            "include_wrong_pin_409",
            "include_local_structural_400",
            "file_symbols",
            "file_symbols_missing_404",
            "file_symbols_wrong_pin_409",
            "file_symbols_local_structural_400",
            "symbols_substring_chain",
            "symbols_substring_wrong_pin_409",
            "symbols_substring_local_structural_400",
            "symbols_substring_disabled_409",
            "files_basename_chain",
            "files_basename_wrong_pin_409",
            "files_basename_local_structural_400",
            "files_basename_mount",
            "files_basename_mount_local_validation_and_typed_errors",
            "file",
            "point_xref",
            "refs_pages",
            "refs_exact_path_sdk_positive",
            "partial_refs",
            "relationships",
            "context",
            "context_exact_path_cursor_continuation",
            "context_symbol_location_local_structural_400",
            "context_symbol_location_signed_i64_siblings_and_repeat",
            "context_symbol_location_wrong_pin_409",
            "context_relationship_neighborhood_siblings_and_work",
            "context_relationship_neighborhood_zero_source_work",
            "context_relationship_neighborhood_local_structural_400",
            "context_relationship_neighborhood_wrong_pin_409",
            "context_symbol_details_siblings_and_work",
            "context_symbol_details_cursor_mixed_and_repeat",
            "context_symbol_details_local_structural_400",
            "context_symbol_details_semantic_business_error_sibling",
            "context_symbol_details_wrong_pin_409",
            "symbols_qualified",
            "symbols_qualified_local_structural_400",
            "symbols_qualified_forwarded_typed_400",
            "symbols_qualified_wrong_pin_409",
            "symbols_qualified_disabled_409",
            "symbols_location_chain",
            "symbols_location_local_structural_400",
            "symbols_location_forwarded_typed_400",
            "symbols_location_unknown_404",
            "symbols_location_wrong_pin_409",
            "symbols_location_no_readable_200",
            "symbols_location_hard_limit_500",
            "symbols_prefix_chain",
            "symbols_prefix_orphan_no_location",
            "symbols_prefix_local_structural_400",
            "symbols_prefix_forwarded_limit_400",
            "symbols_prefix_forwarded_literal_400",
            "symbols_prefix_wrong_pin_409",
            "file_find_utf16_byte_work_oracle",
            "file_find_local_structural_400",
            "file_find_boundary_positive",
            "file_find_missing_404",
            "file_find_wrong_pin_409",
            "file_find_wrong_pin_invalid_local_400",
            "file_blame_local_structural_400",
            "file_blame_oracle_and_literal_paths",
            "file_blame_wrong_pin_409",
            "file_blame_wrong_pin_invalid_local_400",
            "file_blame_boundary_positive_and_recovery",
            "file_history_local_structural_400",
            "file_history_oracle_and_literal_paths",
            "file_history_wrong_pin_409",
            "file_history_wrong_pin_wrapped_existing_missing_409",
            "file_history_wrong_pin_invalid_local_400",
            "file_history_boundary_positive_and_recovery",
            "file_diff_local_structural_400",
            "file_diff_oracle_and_literal_paths",
            "file_diff_wrong_pin_409",
            "file_diff_wrong_pin_padded_existing_missing_409",
            "file_diff_wrong_pin_invalid_local_400",
            "file_diff_boundary_positive_and_recovery",
            "file_diff_disabled_409",
            "directory_history_local_structural_400",
            "directory_history_oracle_and_literal_paths",
            "directory_history_wrong_pin_409",
            "directory_history_wrong_pin_wrapped_existing_missing_409",
            "directory_history_wrong_pin_invalid_local_400",
            "directory_history_boundary_positive_and_recovery",
            "file_history_pages_local_structural_400",
            "file_history_pages_oracle_and_pagination",
            "file_history_pages_token_lifecycle",
            "file_history_pages_wrong_pin_409",
            "file_history_pages_wrong_pin_wrapped_existing_missing_409",
            "file_history_pages_wrong_pin_invalid_local_400",
            "file_history_pages_disabled_409",
            "file_history_pages_boundary_positive_and_recovery",
            "directory_history_pages_local_structural_400",
            "directory_history_pages_oracle_and_pagination",
            "directory_history_pages_token_lifecycle",
            "directory_history_pages_wrong_pin_409",
            "directory_history_pages_wrong_pin_wrapped_existing_missing_409",
            "directory_history_pages_wrong_pin_invalid_local_400",
            "directory_history_pages_disabled_409",
            "directory_history_pages_boundary_positive_and_recovery",
            "prompt_injection_inert_data",
            "missing_pin_local_typed_400",
            "wrong_pin_409_no_auto_repin",
            "cross_generation_cursor_typed_error",
            "typed_error_404_not_found",
            "relationship_neighborhood",
            "relationship_neighborhood_local_validation_and_typed_errors",
            "mount_file_diff",
            "mount_file_diff_local_validation_and_typed_errors",
            "mount_file_blame",
            "mount_file_blame_local_validation_and_typed_errors",
            "mount_file_history",
            "mount_file_history_local_validation_and_typed_errors",
        ):
            self.assertIn(required, checks)
            self.assertTrue(checks[required]["ok"])
        self.assertGreaterEqual(checks["refs_pages"]["pages"], 2)
        self.assertEqual(checks["refs_pages"]["duplicate_or_missing"], 0)
        self.assertEqual(
            checks["context"]["per_item_direct_parity"],
            checks["context"]["successful_items"],
        )
        self.assertEqual(checks["context"]["exact_path_items"], 1)
        self.assertEqual(checks["context"]["search_items"], 1)
        self.assertEqual(checks["context"]["symbol_location_items"], 6)
        self.assertEqual(checks["context"]["symbol_location_successful_items"], 2)
        self.assertEqual(checks["context"]["symbol_location_failed_items"], 4)
        self.assertEqual(checks["context"]["items"], 14)
        self.assertEqual(checks["context"]["successful_items"], 9)
        self.assertEqual(checks["context"]["failed_items"], 5)
        self.assertEqual(checks["context"]["per_item_direct_parity"], 9)
        self.assertEqual(checks["context_exact_path_cursor_continuation"]["pages"], 2)
        self.assertEqual(
            checks["context_exact_path_cursor_continuation"]["limit_change"], "20->5"
        )
        self.assertEqual(
            checks["context_exact_path_cursor_continuation"]["continuation_rows"], 5
        )
        self.assertIs(
            checks["context_exact_path_cursor_continuation"]["cursor_advanced"], True
        )
        self.assertIs(
            checks["context_exact_path_cursor_continuation"]["sibling_ok"], True
        )
        self.assertIs(
            checks["context_exact_path_cursor_continuation"][
                "symbol_location_sibling_ok"
            ],
            True,
        )
        self.assertEqual(
            checks["context_exact_path_cursor_continuation"]["http_requests"], 1
        )
        self.assertEqual(
            checks["context_symbol_location_local_structural_400"]["case_count"], 19
        )
        self.assertEqual(
            checks["context_symbol_location_local_structural_400"]["http_requests"], 0
        )
        self.assertEqual(
            checks["context_symbol_location_local_structural_400"]["retryable"], False
        )
        self.assertEqual(
            checks["context_symbol_location_signed_i64_siblings_and_repeat"][
                "case_count"
            ],
            7,
        )
        self.assertEqual(
            checks["context_symbol_location_signed_i64_siblings_and_repeat"][
                "item_local_bad_request"
            ],
            4,
        )
        self.assertEqual(
            checks["context_symbol_location_signed_i64_siblings_and_repeat"][
                "item_local_not_found"
            ],
            2,
        )
        self.assertEqual(
            checks["context_symbol_location_signed_i64_siblings_and_repeat"][
                "located_siblings"
            ],
            1,
        )
        self.assertIs(
            checks["context_symbol_location_signed_i64_siblings_and_repeat"][
                "repeated_deterministic"
            ],
            True,
        )
        self.assertEqual(
            checks["context_symbol_location_signed_i64_siblings_and_repeat"][
                "raw_boundary_values"
            ],
            [0, -1, -(2**63), 2**63 - 1, 9007199254740993, -9007199254740993],
        )
        self.assertEqual(
            checks["context_symbol_location_signed_i64_siblings_and_repeat"][
                "http_requests"
            ],
            2,
        )
        self.assertEqual(
            checks["context_symbol_location_wrong_pin_409"]["code"],
            "snapshot_mismatch",
        )
        self.assertEqual(
            checks["context_symbol_location_wrong_pin_409"]["http_status"], 409
        )
        self.assertEqual(
            checks["context_symbol_location_wrong_pin_409"]["http_requests"], 1
        )
        self.assertIs(
            checks["context_symbol_location_wrong_pin_409"]["hint_mentions_repin"],
            True,
        )
        self.assertIs(
            checks["context_symbol_location_wrong_pin_409"][
                "pin_priority_with_ceiling_and_zero_items"
            ],
            True,
        )
        self.assertIs(
            checks["context_symbol_location_wrong_pin_409"][
                "automatic_retry_or_repin"
            ],
            False,
        )
        ctx_nb = checks["context_relationship_neighborhood_siblings_and_work"]
        self.assertEqual(ctx_nb["case_count"], 15)
        self.assertEqual(ctx_nb["relationship_neighborhood_successful_items"], 6)
        self.assertEqual(ctx_nb["relationship_neighborhood_failed_items"], 8)
        self.assertEqual(ctx_nb["item_local_bad_request"], 6)
        self.assertEqual(ctx_nb["item_local_not_found"], 2)
        self.assertEqual(ctx_nb["raw_high_ids"], [9007199254740992, 9007199254740993])
        self.assertIs(ctx_nb["origin_a_and_b"], True)
        self.assertIs(ctx_nb["unknown_origin_root_only"], True)
        self.assertIs(ctx_nb["per_item_direct_get_parity"], True)
        self.assertEqual(ctx_nb["http_requests"], 1)
        ctx_nb_zero = checks["context_relationship_neighborhood_zero_source_work"]
        self.assertEqual(ctx_nb_zero["case_count"], 6)
        self.assertEqual(ctx_nb_zero["relationship_neighborhood_successful_items"], 4)
        self.assertEqual(ctx_nb_zero["source_work_file_bytes_read"], 0)
        self.assertIs(ctx_nb_zero["max_nodes_option_respected"], True)
        self.assertIs(ctx_nb_zero["semantic_invalid_and_high_id_item_local"], True)
        self.assertEqual(ctx_nb_zero["http_requests"], 1)
        ctx_nb_local = checks["context_relationship_neighborhood_local_structural_400"]
        self.assertEqual(ctx_nb_local["case_count"], 32)
        self.assertEqual(ctx_nb_local["http_requests"], 0)
        self.assertIs(ctx_nb_local["retryable"], False)
        ctx_nb_wrong = checks["context_relationship_neighborhood_wrong_pin_409"]
        self.assertEqual(ctx_nb_wrong["code"], "snapshot_mismatch")
        self.assertEqual(ctx_nb_wrong["http_status"], 409)
        self.assertEqual(ctx_nb_wrong["http_requests"], 1)
        self.assertIs(ctx_nb_wrong["pin_priority_with_semantic_invalid_items"], True)
        self.assertIs(ctx_nb_wrong["hint_mentions_repin"], True)
        self.assertIs(ctx_nb_wrong["automatic_retry_or_repin"], False)
        ctx_sd = checks["context_symbol_details_siblings_and_work"]
        self.assertEqual(ctx_sd["case_count"], 16)
        self.assertEqual(ctx_sd["symbol_details_successful_items"], 8)
        self.assertEqual(ctx_sd["symbol_details_failed_items"], 8)
        self.assertEqual(ctx_sd["item_local_bad_request"], 5)
        self.assertEqual(ctx_sd["item_local_not_found"], 2)
        self.assertEqual(ctx_sd["item_local_metadata_too_small"], 1)
        self.assertIs(ctx_sd["real_high_odd_id_existing"], True)
        self.assertIs(ctx_sd["same_file_two_locations_single_scan"], True)
        self.assertIs(ctx_sd["no_stored_zero_source"], True)
        self.assertIs(ctx_sd["shared_source_bytes_conserved"], True)
        self.assertEqual(ctx_sd["http_requests"], 1)
        ctx_sd_cursor = checks["context_symbol_details_cursor_mixed_and_repeat"]
        self.assertIs(ctx_sd_cursor["refs_cursor_preserved"], True)
        self.assertIs(ctx_sd_cursor["refs_sibling_ok"], True)
        self.assertIs(ctx_sd_cursor["symbol_details_siblings_ok"], True)
        self.assertIs(ctx_sd_cursor["repeated_deterministic"], True)
        self.assertEqual(ctx_sd_cursor["http_requests"], 2)
        ctx_sd_local = checks["context_symbol_details_local_structural_400"]
        self.assertEqual(ctx_sd_local["case_count"], 38)
        self.assertEqual(ctx_sd_local["http_requests"], 0)
        self.assertIs(ctx_sd_local["retryable"], False)
        ctx_sd_semantic = checks["context_symbol_details_semantic_business_error_sibling"]
        self.assertEqual(ctx_sd_semantic["semantic_invalid_items"], 3)
        self.assertIs(ctx_sd_semantic["refs_sibling_ok"], True)
        self.assertEqual(ctx_sd_semantic["http_requests"], 1)
        ctx_sd_wrong = checks["context_symbol_details_wrong_pin_409"]
        self.assertEqual(ctx_sd_wrong["code"], "snapshot_mismatch")
        self.assertEqual(ctx_sd_wrong["http_status"], 409)
        self.assertEqual(ctx_sd_wrong["http_requests"], 1)
        self.assertIs(ctx_sd_wrong["pin_priority_with_semantic_invalid_items"], True)
        self.assertIs(ctx_sd_wrong["hint_mentions_repin"], True)
        self.assertIs(ctx_sd_wrong["automatic_retry_or_repin"], False)
        self.assertEqual(checks["symbols_qualified"]["outcome"], "complete")
        self.assertEqual(checks["symbols_qualified"]["http_requests"], 1)
        self.assertEqual(checks["symbols_qualified_local_structural_400"]["http_requests"], 0)
        self.assertEqual(checks["symbols_qualified_forwarded_typed_400"]["http_requests"], 2)
        self.assertEqual(checks["symbols_qualified_wrong_pin_409"]["code"], "snapshot_mismatch")
        self.assertEqual(checks["symbols_qualified_disabled_409"]["code"], "symbol_name_qualified_unavailable")
        self.assertIs(checks["symbols_qualified_wrong_pin_409"]["hint_mentions_repin"], True)
        self.assertIs(checks["symbols_qualified_disabled_409"]["distinct_from_snapshot_mismatch"], True)
        self.assertEqual(checks["symbols_location_chain"]["steps"], 4)
        self.assertIs(checks["symbols_location_chain"]["explicit_pin_each_step"], True)
        self.assertEqual(checks["symbols_location_chain"]["location_status"], "located")
        self.assertEqual(checks["symbols_location_local_structural_400"]["http_requests"], 0)
        self.assertEqual(checks["symbols_location_forwarded_typed_400"]["case_count"], 5)
        self.assertEqual(checks["symbols_location_unknown_404"]["code"], "not_found")
        self.assertEqual(checks["symbols_location_wrong_pin_409"]["http_status"], 409)
        self.assertIs(checks["symbols_location_wrong_pin_409"]["pin_priority_with_invalid_symbol_id"], True)
        self.assertEqual(checks["symbols_location_no_readable_200"]["status"], "no_readable_location")
        self.assertIs(checks["symbols_location_no_readable_200"]["has_location"], False)
        self.assertEqual(checks["symbols_location_hard_limit_500"]["code"], "symbol_location_limit_exceeded")
        self.assertEqual(checks["symbols_location_hard_limit_500"]["http_status"], 500)
        self.assertEqual(checks["symbols_prefix_chain"]["steps"], 4)
        self.assertIs(checks["symbols_prefix_chain"]["explicit_pin_each_step"], True)
        self.assertIs(checks["symbols_prefix_chain"]["explicit_selection"], True)
        self.assertIs(checks["symbols_prefix_chain"]["auto_selected"], False)
        self.assertEqual(checks["symbols_prefix_chain"]["prefix"], "qualified_")
        self.assertEqual(checks["symbols_prefix_orphan_no_location"]["selected_status"], "no_readable_location")
        self.assertIs(checks["symbols_prefix_orphan_no_location"]["selected_has_location"], False)
        self.assertEqual(checks["symbols_prefix_local_structural_400"]["http_requests"], 0)
        self.assertEqual(checks["symbols_prefix_forwarded_limit_400"]["case_count"], 6)
        self.assertEqual(checks["symbols_substring_chain"]["steps"], 4)
        self.assertIs(checks["symbols_substring_chain"]["explicit_pin_each_step"], True)
        self.assertIs(checks["symbols_substring_chain"]["explicit_selection"], True)
        self.assertIs(checks["symbols_substring_chain"]["auto_selected"], False)
        self.assertEqual(checks["symbols_substring_chain"]["substring"], "qualified_")
        self.assertEqual(checks["symbols_substring_wrong_pin_409"]["code"], "snapshot_mismatch")
        self.assertIs(checks["symbols_substring_wrong_pin_409"]["hint_mentions_repin"], True)
        self.assertEqual(checks["symbols_substring_local_structural_400"]["case_count"], 11)
        self.assertEqual(checks["symbols_substring_local_structural_400"]["local_http_requests"], 0)
        self.assertEqual(checks["symbols_substring_local_structural_400"]["forwarded_case_count"], 2)
        self.assertEqual(checks["symbols_substring_disabled_409"]["code"], "symbol_name_substring_unavailable")
        self.assertEqual(checks["files_basename_chain"]["steps"], 2)
        self.assertIs(checks["files_basename_chain"]["explicit_pin_each_step"], True)
        self.assertIs(checks["files_basename_chain"]["explicit_selection"], True)
        self.assertIs(checks["files_basename_chain"]["auto_selected"], False)
        self.assertEqual(checks["files_basename_chain"]["basename"], "target.c")
        self.assertEqual(checks["files_basename_chain"]["selected_path"], M.TARGET_PATH)
        self.assertEqual(checks["files_basename_wrong_pin_409"]["code"], "snapshot_mismatch")
        self.assertIs(checks["files_basename_wrong_pin_409"]["hint_mentions_repin"], True)
        self.assertEqual(checks["files_basename_wrong_pin_409"]["case_count"], 3)
        self.assertEqual(checks["files_basename_local_structural_400"]["case_count"], 11)
        self.assertEqual(checks["files_basename_local_structural_400"]["local_http_requests"], 0)
        self.assertEqual(checks["files_basename_local_structural_400"]["forwarded_case_count"], 2)
        self.assertEqual(checks["files_basename_mount"]["scoped_case_count"], 3)
        self.assertEqual(checks["files_basename_mount"]["closed_fields"], 7)
        self.assertEqual(checks["files_basename_mount"]["work_fields"], 8)
        self.assertIs(checks["files_basename_mount"]["unscoped_five_field_positive"], True)
        self.assertIs(checks["files_basename_mount"]["mount_encoded_once"], True)
        self.assertIs(checks["files_basename_mount"]["exactly_one_get_each_call"], True)
        self.assertEqual(
            checks["files_basename_mount_local_validation_and_typed_errors"]["local_case_count"],
            6,
        )
        self.assertEqual(
            checks["files_basename_mount_local_validation_and_typed_errors"]["local_http_requests"],
            0,
        )
        self.assertEqual(
            checks["files_basename_mount_local_validation_and_typed_errors"][
                "forwarded_typed_case_count"
            ],
            5,
        )
        self.assertIs(
            checks["files_basename_mount_local_validation_and_typed_errors"][
                "old_server_typed_400"
            ],
            True,
        )
        self.assertIs(
            checks["files_basename_mount_local_validation_and_typed_errors"][
                "wrong_pin_409"
            ],
            True,
        )
        self.assertIs(
            checks["files_basename_mount_local_validation_and_typed_errors"][
                "hint_mentions_repin"
            ],
            True,
        )
        self.assertIs(
            checks["files_basename_mount_local_validation_and_typed_errors"]["retryable"],
            False,
        )
        self.assertEqual(checks["search_mount"]["scoped_case_count"], 6)
        self.assertEqual(checks["search_mount"]["closed_fields"], 9)
        self.assertEqual(checks["search_mount"]["hit_fields"], 11)
        self.assertIs(checks["search_mount"]["unscoped_eight_field_positive"], True)
        self.assertIs(checks["search_mount"]["unscoped_no_mount_wrapper_keys"], True)
        self.assertIs(checks["search_mount"]["exact_query_order"], True)
        self.assertIs(checks["search_mount"]["mount_encoded_once"], True)
        self.assertIs(checks["search_mount"]["exactly_one_get_each_call"], True)
        self.assertIs(checks["search_mount"]["explicit_same_pin_mount_offset_pages"], True)
        self.assertIs(checks["search_mount"]["empty_tail_carries_mount_evidence"], True)
        self.assertIs(checks["search_mount"]["response_matches_direct_http"], True)
        self.assertIs(checks["search_mount"]["automatic_paging"], False)
        self.assertEqual(
            checks["search_mount_local_validation_and_typed_errors"]["local_case_count"], 7
        )
        self.assertEqual(
            checks["search_mount_local_validation_and_typed_errors"]["local_http_requests"], 0
        )
        self.assertEqual(
            checks["search_mount_local_validation_and_typed_errors"]["forwarded_typed_case_count"], 9
        )
        self.assertIs(
            checks["search_mount_local_validation_and_typed_errors"]["wrong_pin_409"], True
        )
        self.assertIs(
            checks["search_mount_local_validation_and_typed_errors"]["hint_mentions_repin"], True
        )
        self.assertIs(
            checks["search_mount_local_validation_and_typed_errors"]["retryable"], False
        )
        self.assertIs(
            checks["search_mount_local_validation_and_typed_errors"][
                "http_offset_before_selector_priority"
            ],
            True,
        )
        self.assertIs(
            checks["search_mount_local_validation_and_typed_errors"][
                "http_wrong_pin_before_offset_and_selector_priority"
            ],
            True,
        )
        ctx_search_mount = checks["context_search_mount"]
        self.assertEqual(ctx_search_mount["item_count"], 10)
        self.assertEqual(ctx_search_mount["scoped_success_count"], 6)
        self.assertEqual(ctx_search_mount["unscoped_success_count"], 1)
        self.assertEqual(ctx_search_mount["error_item_count"], 3)
        self.assertEqual(ctx_search_mount["closed_fields"], 9)
        self.assertEqual(ctx_search_mount["unscoped_fields"], 8)
        self.assertEqual(ctx_search_mount["hit_fields"], 11)
        self.assertIs(ctx_search_mount["mixed_scoped_unscoped"], True)
        self.assertIs(ctx_search_mount["empty_hit_carries_mount"], True)
        self.assertIs(ctx_search_mount["partial_next_offset_retained"], True)
        self.assertIs(
            ctx_search_mount["item_local_errors_preserve_siblings"], True
        )
        self.assertIs(ctx_search_mount["unicode_query_mount_scope"], True)
        self.assertIs(ctx_search_mount["live_dirty_isolated"], True)
        self.assertIs(ctx_search_mount["actual_http_body_parity"], True)
        self.assertIs(ctx_search_mount["response_matches_direct_http"], True)
        self.assertIs(ctx_search_mount["exactly_one_post"], True)
        self.assertIs(ctx_search_mount["automatic_continuation"], False)
        ctx_search_mount_errors = checks[
            "context_search_mount_local_validation_and_typed_errors"
        ]
        self.assertEqual(ctx_search_mount_errors["local_case_count"], 20)
        self.assertEqual(ctx_search_mount_errors["local_http_requests"], 0)
        self.assertEqual(
            ctx_search_mount_errors[
                "exact_path_cursor_large_i64_batch_http_requests"
            ],
            1,
        )
        self.assertIs(
            ctx_search_mount_errors["exact_path_cursor_forwarded"], True
        )
        self.assertIs(ctx_search_mount_errors["large_i64_forwarded"], True)
        self.assertIs(ctx_search_mount_errors["scoped_search_sibling_ok"], True)
        self.assertIs(
            ctx_search_mount_errors["item_local_errors_preserved"], True
        )
        self.assertIs(
            ctx_search_mount_errors["item_local_limit_0_and_201"], True
        )
        self.assertIs(ctx_search_mount_errors["wrong_pin_409"], True)
        self.assertIs(ctx_search_mount_errors["hint_mentions_repin"], True)
        self.assertIs(ctx_search_mount_errors["old_server_typed_400"], True)
        self.assertIs(ctx_search_mount_errors["retryable"], False)
        self.assertIs(ctx_search_mount_errors["automatic_retry"], False)
        self.assertIs(ctx_search_mount_errors["actual_http_body_parity"], True)
        self.assertEqual(checks["symbol_details"]["steps"], 2)
        self.assertIs(checks["symbol_details"]["explicit_pin_each_step"], True)
        self.assertEqual(checks["symbol_details"]["closed_fields"], 24)
        self.assertIs(checks["symbol_details"]["output_bytes_coupled"], True)
        self.assertEqual(checks["symbol_details_local_validation_and_typed_errors"]["local_http_requests"], 0)
        self.assertEqual(checks["symbol_details_local_validation_and_typed_errors"]["retryable"], False)
        self.assertEqual(checks["relationship_neighborhood"]["steps"], 3)
        self.assertIs(checks["relationship_neighborhood"]["explicit_pin_each_step"], True)
        self.assertEqual(checks["relationship_neighborhood"]["closed_fields"], 13)
        self.assertIs(checks["relationship_neighborhood"]["unknown_origin_complete_root_only"], True)
        self.assertIs(checks["relationship_neighborhood"]["unicode_plus_origin_encoded_once"], True)
        self.assertEqual(
            checks["relationship_neighborhood_local_validation_and_typed_errors"]["local_http_requests"], 0
        )
        self.assertEqual(
            checks["relationship_neighborhood_local_validation_and_typed_errors"]["local_case_count"], 34
        )
        self.assertIs(
            checks["relationship_neighborhood_local_validation_and_typed_errors"]["padded_raw_pin_forwarded_once"], True
        )
        self.assertIs(
            checks["relationship_neighborhood_local_validation_and_typed_errors"]["adjacent_high_ids_exact"], True
        )
        self.assertEqual(
            checks["relationship_neighborhood_local_validation_and_typed_errors"]["retryable"], False
        )
        self.assertEqual(checks["mount_file_diff"]["steps"], 4)
        self.assertIs(checks["mount_file_diff"]["explicit_pair_each_step"], True)
        self.assertEqual(checks["mount_file_diff"]["closed_fields"], 26)
        self.assertIs(checks["mount_file_diff"]["same_blob_not_complete"], True)
        self.assertIs(checks["mount_file_diff"]["partial_line_limit_not_unchanged"], True)
        self.assertIs(checks["mount_file_diff"]["unicode_path_encoded_once"], True)
        self.assertEqual(
            checks["mount_file_diff_local_validation_and_typed_errors"]["local_http_requests"], 0
        )
        self.assertEqual(
            checks["mount_file_diff_local_validation_and_typed_errors"]["local_case_count"], 24
        )
        self.assertIs(
            checks["mount_file_diff_local_validation_and_typed_errors"]["wrong_swapped_padded_pin_409"],
            True,
        )
        self.assertIs(
            checks["mount_file_diff_local_validation_and_typed_errors"]["uncaptured_404"],
            True,
        )
        self.assertIs(
            checks["mount_file_diff_local_validation_and_typed_errors"]["mode_only_409"],
            True,
        )
        self.assertEqual(
            checks["mount_file_diff_local_validation_and_typed_errors"]["retryable"], False
        )
        self.assertEqual(checks["mount_file_blame"]["steps"], 8)
        self.assertEqual(checks["mount_file_blame"]["closed_fields"], 19)
        self.assertIs(checks["mount_file_blame"]["raw_git_blame_porcelain_oracle"], True)
        self.assertIs(checks["mount_file_blame"]["unicode_space_plus_percent_path_encoded_once"], True)
        self.assertIs(checks["mount_file_blame"]["crlf_no_final_lf_raw_blob_verified"], True)
        self.assertIs(checks["mount_file_blame"]["rename_source_path_verbatim"], True)
        self.assertIs(checks["mount_file_blame"]["fixed_output_cap_partial"], True)
        self.assertIs(checks["mount_file_blame"]["shallow_incomplete_not_complete"], True)
        self.assertIs(checks["mount_file_blame"]["same_name_adjacent_mounts_distinct"], True)
        self.assertIs(checks["mount_file_blame"]["dirty_live_isolated"], True)
        self.assertIs(checks["mount_file_blame"]["exactly_one_get_each_call"], True)
        self.assertEqual(
            checks["mount_file_blame_local_validation_and_typed_errors"]["local_http_requests"], 0
        )
        self.assertEqual(
            checks["mount_file_blame_local_validation_and_typed_errors"]["local_case_count"], 31
        )
        self.assertIs(
            checks["mount_file_blame_local_validation_and_typed_errors"]["wrong_padded_old_pin_409"],
            True,
        )
        self.assertIs(
            checks["mount_file_blame_local_validation_and_typed_errors"]["past_eof_400"],
            True,
        )
        self.assertIs(
            checks["mount_file_blame_local_validation_and_typed_errors"]["uncaptured_404"],
            True,
        )
        self.assertIs(
            checks["mount_file_blame_local_validation_and_typed_errors"]["not_found_404"],
            True,
        )
        self.assertIs(
            checks["mount_file_blame_local_validation_and_typed_errors"]["missing_object_409"],
            True,
        )
        self.assertIs(
            checks["mount_file_blame_local_validation_and_typed_errors"]["root_not_borrowed_409"],
            True,
        )
        self.assertIs(
            checks["mount_file_blame_local_validation_and_typed_errors"]["disabled_typed_error"],
            True,
        )
        self.assertIs(
            checks["mount_file_blame_local_validation_and_typed_errors"]["hint_mentions_repin"],
            True,
        )
        self.assertEqual(
            checks["mount_file_blame_local_validation_and_typed_errors"]["retryable"], False
        )
        self.assertEqual(checks["mount_file_history"]["steps"], 15)
        self.assertEqual(checks["mount_file_history"]["closed_fields"], 18)
        self.assertIs(checks["mount_file_history"]["raw_git_history_oracle"], True)
        self.assertIs(checks["mount_file_history"]["merge_parents_preserved"], True)
        self.assertIs(checks["mount_file_history"]["rename_boundary_note"], True)
        self.assertIs(
            checks["mount_file_history"]["unicode_space_plus_percent_path_encoded_once"],
            True,
        )
        self.assertIs(checks["mount_file_history"]["nfc_nfd_distinct"], True)
        self.assertIs(checks["mount_file_history"]["exact_limit_cap_k_k1"], True)
        self.assertIs(checks["mount_file_history"]["scan_and_output_budget_partial"], True)
        self.assertIs(
            checks["mount_file_history"]["shallow_empty_partial_not_complete"], True
        )
        self.assertIs(
            checks["mount_file_history"]["same_name_adjacent_mounts_distinct"], True
        )
        self.assertIs(
            checks["mount_file_history"]["same_oid_other_root_not_borrowed"], True
        )
        self.assertIs(checks["mount_file_history"]["dirty_live_isolated"], True)
        self.assertIs(checks["mount_file_history"]["exactly_one_get_each_call"], True)
        self.assertEqual(
            checks["mount_file_history_local_validation_and_typed_errors"][
                "local_http_requests"
            ],
            0,
        )
        self.assertEqual(
            checks["mount_file_history_local_validation_and_typed_errors"][
                "local_case_count"
            ],
            48,
        )
        for key in (
            "wrong_padded_old_pin_409",
            "uncaptured_404",
            "not_found_404",
            "missing_object_409",
            "root_not_borrowed_409",
            "legacy_provenance_409",
            "dirty_provenance_409",
            "disabled_typed_error",
            "hint_mentions_repin",
        ):
            self.assertIs(
                checks["mount_file_history_local_validation_and_typed_errors"][key],
                True,
                key,
            )
        self.assertEqual(
            checks["mount_file_history_local_validation_and_typed_errors"]["retryable"],
            False,
        )
        self.assertEqual(checks["symbols_prefix_forwarded_literal_400"]["case_count"], 3)
        self.assertIs(checks["symbols_prefix_wrong_pin_409"]["pin_priority_with_invalid_prefix_and_limit"], True)
        self.assertEqual(checks["file_find_utf16_byte_work_oracle"]["cases"], 10)
        self.assertEqual(checks["file_find_utf16_byte_work_oracle"]["max_lines"], 5200)
        self.assertIs(checks["file_find_utf16_byte_work_oracle"]["overlap"], True)
        self.assertIs(checks["file_find_utf16_byte_work_oracle"]["crlf"], True)
        self.assertIs(checks["file_find_utf16_byte_work_oracle"]["bare_cr"], True)
        self.assertIs(checks["file_find_utf16_byte_work_oracle"]["emoji_unicode"], True)
        self.assertIs(checks["file_find_utf16_byte_work_oracle"]["nfc_nfd_paths"], True)
        self.assertIs(checks["file_find_utf16_byte_work_oracle"]["raw_git_blob_oracle"], True)
        self.assertEqual(checks["file_find_local_structural_400"]["http_requests"], 0)
        self.assertEqual(checks["file_find_local_structural_400"]["case_count"], 39)
        self.assertEqual(checks["file_find_boundary_positive"]["case_count"], 4)
        self.assertEqual(checks["file_find_boundary_positive"]["http_requests"], 4)
        self.assertEqual(checks["file_find_missing_404"]["code"], "not_found")
        self.assertEqual(checks["file_find_missing_404"]["http_status"], 404)
        self.assertEqual(checks["file_find_wrong_pin_409"]["code"], "snapshot_mismatch")
        self.assertEqual(checks["file_find_wrong_pin_409"]["http_status"], 409)
        self.assertIs(checks["file_find_wrong_pin_409"]["pin_priority_with_valid_args"], True)
        self.assertIs(checks["file_find_wrong_pin_409"]["hint_mentions_repin"], True)
        self.assertEqual(checks["file_find_wrong_pin_invalid_local_400"]["code"], "bad_request")
        self.assertEqual(checks["file_find_wrong_pin_invalid_local_400"]["http_status"], 400)
        self.assertEqual(checks["file_find_wrong_pin_invalid_local_400"]["http_requests"], 0)
        self.assertIs(checks["file_find_wrong_pin_invalid_local_400"]["retryable"], False)
        self.assertEqual(checks["file_blame_local_structural_400"]["http_requests"], 0)
        self.assertEqual(checks["file_blame_local_structural_400"]["case_count"], 45)
        self.assertIs(checks["file_blame_local_structural_400"]["retryable"], False)
        self.assertEqual(checks["file_blame_oracle_and_literal_paths"]["cases"], 4)
        self.assertIs(checks["file_blame_oracle_and_literal_paths"]["multiple_commits_b_below"], True)
        self.assertIs(checks["file_blame_oracle_and_literal_paths"]["nfc_nfd_paths"], True)
        self.assertIs(checks["file_blame_oracle_and_literal_paths"]["literal_plus_percent_space_once"], True)
        self.assertIs(checks["file_blame_oracle_and_literal_paths"]["range_200_boundary"], True)
        self.assertEqual(checks["file_blame_wrong_pin_409"]["code"], "snapshot_mismatch")
        self.assertEqual(checks["file_blame_wrong_pin_409"]["http_status"], 409)
        self.assertIs(checks["file_blame_wrong_pin_409"]["pin_priority_with_valid_args"], True)
        self.assertIs(checks["file_blame_wrong_pin_409"]["hint_mentions_repin"], True)
        self.assertEqual(checks["file_blame_wrong_pin_invalid_local_400"]["code"], "bad_request")
        self.assertEqual(checks["file_blame_wrong_pin_invalid_local_400"]["http_status"], 400)
        self.assertEqual(checks["file_blame_wrong_pin_invalid_local_400"]["http_requests"], 0)
        self.assertIs(checks["file_blame_wrong_pin_invalid_local_400"]["retryable"], False)
        self.assertEqual(checks["file_blame_boundary_positive_and_recovery"]["boundary_cases"], 3)
        self.assertIs(checks["file_blame_boundary_positive_and_recovery"]["exact_4096_ascii"], True)
        self.assertIs(checks["file_blame_boundary_positive_and_recovery"]["exact_4096_utf8"], True)
        self.assertIs(checks["file_blame_boundary_positive_and_recovery"]["recovery_after_errors"], True)
        self.assertEqual(checks["file_history_local_structural_400"]["http_requests"], 0)
        self.assertEqual(checks["file_history_local_structural_400"]["case_count"], 50)
        self.assertIs(checks["file_history_local_structural_400"]["retryable"], False)
        self.assertEqual(checks["file_history_oracle_and_literal_paths"]["cases"], 6)
        self.assertIs(checks["file_history_oracle_and_literal_paths"]["full_15_fields"], True)
        self.assertEqual(checks["file_history_oracle_and_literal_paths"]["fixed_max_commits_scanned"], 256)
        self.assertEqual(checks["file_history_oracle_and_literal_paths"]["fixed_max_output_bytes"], 262144)
        self.assertIs(checks["file_history_oracle_and_literal_paths"]["single_entry_limit_boundary"], True)
        self.assertIs(checks["file_history_oracle_and_literal_paths"]["limit_k_k_plus_one"], True)
        self.assertIs(checks["file_history_oracle_and_literal_paths"]["multiple_commits_b_below"], True)
        self.assertIs(checks["file_history_oracle_and_literal_paths"]["nfc_nfd_paths"], True)
        self.assertIs(checks["file_history_oracle_and_literal_paths"]["literal_plus_percent_space_once"], True)
        self.assertIs(checks["file_history_oracle_and_literal_paths"]["raw_git_oracle"], True)
        self.assertEqual(checks["file_history_wrong_pin_409"]["code"], "snapshot_mismatch")
        self.assertEqual(checks["file_history_wrong_pin_409"]["http_status"], 409)
        self.assertIs(checks["file_history_wrong_pin_409"]["pin_priority_with_valid_args"], True)
        self.assertIs(checks["file_history_wrong_pin_409"]["hint_mentions_repin"], True)
        self.assertIs(checks["file_history_wrong_pin_409"]["automatic_retry_or_repin"], False)
        self.assertEqual(
            checks["file_history_wrong_pin_wrapped_existing_missing_409"]["case_count"], 16
        )
        self.assertIs(
            checks["file_history_wrong_pin_wrapped_existing_missing_409"]["pin_priority_before_git"],
            True,
        )
        self.assertEqual(checks["file_history_wrong_pin_invalid_local_400"]["code"], "bad_request")
        self.assertEqual(checks["file_history_wrong_pin_invalid_local_400"]["http_status"], 400)
        self.assertEqual(checks["file_history_wrong_pin_invalid_local_400"]["http_requests"], 0)
        self.assertIs(checks["file_history_wrong_pin_invalid_local_400"]["retryable"], False)
        self.assertEqual(checks["file_history_boundary_positive_and_recovery"]["boundary_cases"], 4)
        self.assertIs(checks["file_history_boundary_positive_and_recovery"]["exact_4096_ascii"], True)
        self.assertIs(checks["file_history_boundary_positive_and_recovery"]["exact_4096_utf8"], True)
        self.assertIs(checks["file_history_boundary_positive_and_recovery"]["missing_404"], True)
        self.assertIs(checks["file_history_boundary_positive_and_recovery"]["colon_literal"], True)
        self.assertIs(checks["file_history_boundary_positive_and_recovery"]["recovery_after_errors"], True)
        self.assertEqual(checks["file_diff_local_structural_400"]["http_requests"], 0)
        self.assertEqual(checks["file_diff_local_structural_400"]["case_count"], 51)
        self.assertIs(checks["file_diff_local_structural_400"]["retryable"], False)
        self.assertEqual(checks["file_diff_oracle_and_literal_paths"]["cases"], 4)
        self.assertIs(checks["file_diff_oracle_and_literal_paths"]["full_20_fields"], True)
        self.assertEqual(checks["file_diff_oracle_and_literal_paths"]["fixed_context_lines"], 3)
        self.assertEqual(checks["file_diff_oracle_and_literal_paths"]["fixed_max_output_bytes"], 262144)
        self.assertEqual(checks["file_diff_oracle_and_literal_paths"]["fixed_max_lines"], 2000)
        self.assertEqual(checks["file_diff_oracle_and_literal_paths"]["fixed_timeout_ms"], 5000)
        self.assertIs(checks["file_diff_oracle_and_literal_paths"]["same_blob_verified"], True)
        self.assertIs(checks["file_diff_oracle_and_literal_paths"]["nfc_nfd_paths"], True)
        self.assertIs(checks["file_diff_oracle_and_literal_paths"]["literal_plus_percent_space_once"], True)
        self.assertIs(checks["file_diff_oracle_and_literal_paths"]["raw_git_oracle"], True)
        self.assertEqual(checks["file_diff_wrong_pin_409"]["code"], "snapshot_mismatch")
        self.assertEqual(checks["file_diff_wrong_pin_409"]["http_status"], 409)
        self.assertEqual(checks["file_diff_wrong_pin_409"]["http_requests"], 1)
        self.assertIs(checks["file_diff_wrong_pin_409"]["swapped_direction_hint"], True)
        self.assertIs(checks["file_diff_wrong_pin_409"]["hint_mentions_repin"], True)
        self.assertIs(checks["file_diff_wrong_pin_409"]["automatic_retry_or_repin"], False)
        self.assertEqual(
            checks["file_diff_wrong_pin_padded_existing_missing_409"]["case_count"],
            28,
        )
        self.assertIs(
            checks["file_diff_wrong_pin_padded_existing_missing_409"]["pin_priority_before_git"],
            True,
        )
        self.assertIs(
            checks["file_diff_wrong_pin_padded_existing_missing_409"]["fixed_pair_hint"],
            True,
        )
        self.assertIs(
            checks["file_diff_wrong_pin_padded_existing_missing_409"]["existing_and_missing_paths"],
            True,
        )
        self.assertEqual(checks["file_diff_wrong_pin_invalid_local_400"]["code"], "bad_request")
        self.assertEqual(checks["file_diff_wrong_pin_invalid_local_400"]["http_status"], 400)
        self.assertEqual(checks["file_diff_wrong_pin_invalid_local_400"]["http_requests"], 0)
        self.assertIs(checks["file_diff_wrong_pin_invalid_local_400"]["retryable"], False)
        self.assertEqual(checks["file_diff_boundary_positive_and_recovery"]["boundary_cases"], 3)
        self.assertIs(checks["file_diff_boundary_positive_and_recovery"]["exact_4096_ascii"], True)
        self.assertIs(checks["file_diff_boundary_positive_and_recovery"]["exact_4096_utf8"], True)
        self.assertIs(checks["file_diff_boundary_positive_and_recovery"]["colon_literal"], True)
        self.assertIs(checks["file_diff_boundary_positive_and_recovery"]["recovery_after_errors"], True)
        self.assertEqual(checks["file_diff_disabled_409"]["code"], "file_diff_unavailable")
        self.assertEqual(checks["file_diff_disabled_409"]["http_status"], 409)
        self.assertEqual(checks["file_diff_disabled_409"]["http_requests"], 1)
        self.assertIs(checks["file_diff_disabled_409"]["distinct_from_snapshot_mismatch"], True)
        self.assertIs(checks["file_diff_disabled_409"]["never_empty_diff"], True)
        self.assertEqual(checks["directory_history_local_structural_400"]["http_requests"], 0)
        self.assertEqual(checks["directory_history_local_structural_400"]["case_count"], 54)
        self.assertIs(checks["directory_history_local_structural_400"]["retryable"], False)
        self.assertEqual(checks["directory_history_oracle_and_literal_paths"]["cases"], 5)
        self.assertIs(checks["directory_history_oracle_and_literal_paths"]["full_16_fields"], True)
        self.assertEqual(checks["directory_history_oracle_and_literal_paths"]["fixed_max_commits_scanned"], 256)
        self.assertEqual(checks["directory_history_oracle_and_literal_paths"]["fixed_max_output_bytes"], 262144)
        self.assertIs(checks["directory_history_oracle_and_literal_paths"]["has_next_range_exhausted_preserved"], True)
        self.assertIs(checks["directory_history_oracle_and_literal_paths"]["no_cursor"], True)
        self.assertIs(checks["directory_history_oracle_and_literal_paths"]["nfc_nfd_paths"], True)
        self.assertIs(checks["directory_history_oracle_and_literal_paths"]["chinese_space_plus_percent_glob_literal"], True)
        self.assertIs(checks["directory_history_oracle_and_literal_paths"]["literal_plus_percent_space_once"], True)
        self.assertIs(checks["directory_history_oracle_and_literal_paths"]["raw_git_oracle"], True)
        self.assertEqual(checks["directory_history_wrong_pin_409"]["code"], "snapshot_mismatch")
        self.assertEqual(checks["directory_history_wrong_pin_409"]["http_status"], 409)
        self.assertEqual(checks["directory_history_wrong_pin_409"]["case_count"], 2)
        self.assertIs(checks["directory_history_wrong_pin_409"]["pin_priority_with_valid_args"], True)
        self.assertIs(checks["directory_history_wrong_pin_409"]["hint_mentions_repin"], True)
        self.assertIs(checks["directory_history_wrong_pin_409"]["automatic_retry_or_repin"], False)
        self.assertEqual(
            checks["directory_history_wrong_pin_wrapped_existing_missing_409"]["case_count"],
            20,
        )
        self.assertEqual(
            checks["directory_history_wrong_pin_wrapped_existing_missing_409"]["http_status"],
            409,
        )
        self.assertIs(
            checks["directory_history_wrong_pin_wrapped_existing_missing_409"]["pin_priority_before_git"],
            True,
        )
        self.assertEqual(checks["directory_history_wrong_pin_invalid_local_400"]["code"], "bad_request")
        self.assertEqual(checks["directory_history_wrong_pin_invalid_local_400"]["http_status"], 400)
        self.assertEqual(checks["directory_history_wrong_pin_invalid_local_400"]["http_requests"], 0)
        self.assertIs(checks["directory_history_wrong_pin_invalid_local_400"]["retryable"], False)
        self.assertEqual(checks["directory_history_boundary_positive_and_recovery"]["boundary_cases"], 4)
        self.assertIs(checks["directory_history_boundary_positive_and_recovery"]["exact_4096_ascii"], True)
        self.assertIs(checks["directory_history_boundary_positive_and_recovery"]["exact_4096_utf8"], True)
        self.assertIs(checks["directory_history_boundary_positive_and_recovery"]["missing_404"], True)
        self.assertIs(checks["directory_history_boundary_positive_and_recovery"]["non_tree_regular_file_404"], True)
        self.assertIs(checks["directory_history_boundary_positive_and_recovery"]["recovery_after_errors"], True)
        self.assertEqual(checks["file_history_pages_local_structural_400"]["http_requests"], 0)
        self.assertEqual(checks["file_history_pages_local_structural_400"]["bad_request_case_count"], 73)
        self.assertEqual(checks["file_history_pages_local_structural_400"]["invalid_page_token_case_count"], 10)
        self.assertIs(checks["file_history_pages_local_structural_400"]["retryable"], False)
        self.assertEqual(checks["file_history_pages_oracle_and_pagination"]["cases"], 3)
        self.assertIs(checks["file_history_pages_oracle_and_pagination"]["full_18_fields"], True)
        self.assertEqual(checks["file_history_pages_oracle_and_pagination"]["fixed_max_commits_scanned"], 256)
        self.assertEqual(checks["file_history_pages_oracle_and_pagination"]["fixed_max_output_bytes"], 262144)
        self.assertIs(checks["file_history_pages_oracle_and_pagination"]["default_page_size_20"], True)
        self.assertEqual(checks["file_history_pages_oracle_and_pagination"]["page_size_1_pages"], 5)
        self.assertIs(checks["file_history_pages_oracle_and_pagination"]["terminal_next_page_token_null"], True)
        self.assertIs(checks["file_history_pages_oracle_and_pagination"]["chinese_space_plus_percent_literal"], True)
        self.assertIs(checks["file_history_pages_oracle_and_pagination"]["literal_plus_percent_space_once"], True)
        self.assertIs(checks["file_history_pages_oracle_and_pagination"]["raw_git_oracle"], True)
        self.assertIs(checks["file_history_pages_oracle_and_pagination"]["direct_http_parity"], True)
        self.assertIs(checks["file_history_pages_token_lifecycle"]["tampered_token_mismatch"], True)
        self.assertIs(checks["file_history_pages_token_lifecycle"]["malformed_token_400_invalid_page_token"], True)
        self.assertIs(checks["file_history_pages_token_lifecycle"]["cross_route_dhp1_mismatch"], True)
        self.assertIs(checks["file_history_pages_token_lifecycle"]["replay_consumed_conflict"], True)
        self.assertIs(checks["file_history_pages_token_lifecycle"]["replay_does_not_consume_next"], True)
        self.assertIs(checks["file_history_pages_token_lifecycle"]["winning_token_advances_after_replay"], True)
        self.assertIs(checks["file_history_pages_token_lifecycle"]["terminal_replay_410_unavailable"], True)
        self.assertIs(checks["file_history_pages_token_lifecycle"]["tokens_not_recorded"], True)
        self.assertEqual(checks["file_history_pages_wrong_pin_409"]["code"], "snapshot_mismatch")
        self.assertEqual(checks["file_history_pages_wrong_pin_409"]["http_status"], 409)
        self.assertEqual(checks["file_history_pages_wrong_pin_409"]["case_count"], 2)
        self.assertIs(checks["file_history_pages_wrong_pin_409"]["pin_priority_with_valid_args"], True)
        self.assertIs(checks["file_history_pages_wrong_pin_409"]["hint_mentions_repin"], True)
        self.assertIs(checks["file_history_pages_wrong_pin_409"]["automatic_retry_or_repin"], False)
        self.assertEqual(
            checks["file_history_pages_wrong_pin_wrapped_existing_missing_409"]["case_count"], 10
        )
        self.assertEqual(
            checks["file_history_pages_wrong_pin_wrapped_existing_missing_409"]["http_status"], 409
        )
        self.assertIs(
            checks["file_history_pages_wrong_pin_wrapped_existing_missing_409"]["pin_priority_before_git"],
            True,
        )
        self.assertEqual(checks["file_history_pages_wrong_pin_invalid_local_400"]["code"], "bad_request")
        self.assertEqual(checks["file_history_pages_wrong_pin_invalid_local_400"]["http_status"], 400)
        self.assertEqual(checks["file_history_pages_wrong_pin_invalid_local_400"]["http_requests"], 0)
        self.assertIs(checks["file_history_pages_wrong_pin_invalid_local_400"]["retryable"], False)
        self.assertEqual(checks["file_history_pages_disabled_409"]["code"], "file_history_pages_unavailable")
        self.assertEqual(checks["file_history_pages_disabled_409"]["http_status"], 409)
        self.assertEqual(checks["file_history_pages_disabled_409"]["http_requests"], 1)
        self.assertIs(checks["file_history_pages_disabled_409"]["distinct_from_snapshot_mismatch"], True)
        self.assertIs(checks["file_history_pages_disabled_409"]["never_empty_page"], True)
        self.assertEqual(checks["file_history_pages_boundary_positive_and_recovery"]["boundary_cases"], 4)
        self.assertIs(checks["file_history_pages_boundary_positive_and_recovery"]["exact_4096_ascii"], True)
        self.assertIs(checks["file_history_pages_boundary_positive_and_recovery"]["exact_4096_utf8"], True)
        self.assertIs(checks["file_history_pages_boundary_positive_and_recovery"]["missing_404"], True)
        self.assertIs(checks["file_history_pages_boundary_positive_and_recovery"]["whitespace_only_path_literal"], True)
        self.assertIs(checks["file_history_pages_boundary_positive_and_recovery"]["recovery_after_errors"], True)
        self.assertEqual(checks["directory_history_pages_local_structural_400"]["http_requests"], 0)
        self.assertEqual(checks["directory_history_pages_local_structural_400"]["bad_request_case_count"], 73)
        self.assertEqual(checks["directory_history_pages_local_structural_400"]["invalid_page_token_case_count"], 10)
        self.assertIs(checks["directory_history_pages_local_structural_400"]["retryable"], False)
        self.assertEqual(checks["directory_history_pages_oracle_and_pagination"]["cases"], 5)
        self.assertIs(checks["directory_history_pages_oracle_and_pagination"]["full_18_fields"], True)
        self.assertEqual(checks["directory_history_pages_oracle_and_pagination"]["fixed_max_commits_scanned"], 256)
        self.assertEqual(checks["directory_history_pages_oracle_and_pagination"]["fixed_max_output_bytes"], 262144)
        self.assertIs(checks["directory_history_pages_oracle_and_pagination"]["default_page_size_20"], True)
        self.assertEqual(checks["directory_history_pages_oracle_and_pagination"]["page_size_1_pages"], 5)
        self.assertIs(checks["directory_history_pages_oracle_and_pagination"]["terminal_next_page_token_null"], True)
        self.assertIs(checks["directory_history_pages_oracle_and_pagination"]["two_independent_http_mcp_sessions"], True)
        self.assertIs(checks["directory_history_pages_oracle_and_pagination"]["independent_opaque_tokens"], True)
        self.assertIs(checks["directory_history_pages_oracle_and_pagination"]["chinese_space_plus_percent_glob_literal"], True)
        self.assertIs(checks["directory_history_pages_oracle_and_pagination"]["literal_plus_percent_space_once"], True)
        self.assertIs(checks["directory_history_pages_oracle_and_pagination"]["nfc_nfd_paths"], True)
        self.assertIs(checks["directory_history_pages_oracle_and_pagination"]["raw_git_oracle"], True)
        self.assertIs(checks["directory_history_pages_oracle_and_pagination"]["direct_http_parity"], True)
        self.assertIs(checks["directory_history_pages_token_lifecycle"]["tampered_token_mismatch"], True)
        self.assertIs(checks["directory_history_pages_token_lifecycle"]["malformed_token_400_invalid_page_token"], True)
        self.assertIs(checks["directory_history_pages_token_lifecycle"]["cross_route_fhp1_mismatch"], True)
        self.assertIs(checks["directory_history_pages_token_lifecycle"]["cross_route_fhp1_not_consumed"], True)
        self.assertIs(checks["directory_history_pages_token_lifecycle"]["replay_consumed_conflict"], True)
        self.assertIs(checks["directory_history_pages_token_lifecycle"]["replay_does_not_consume_next"], True)
        self.assertIs(checks["directory_history_pages_token_lifecycle"]["winning_token_advances_after_replay"], True)
        self.assertIs(checks["directory_history_pages_token_lifecycle"]["terminal_replay_410_unavailable"], True)
        self.assertIs(checks["directory_history_pages_token_lifecycle"]["two_session_concurrency_at_most_one_success"], True)
        self.assertIs(checks["directory_history_pages_token_lifecycle"]["tokens_not_recorded"], True)
        self.assertEqual(checks["directory_history_pages_wrong_pin_409"]["code"], "snapshot_mismatch")
        self.assertEqual(checks["directory_history_pages_wrong_pin_409"]["http_status"], 409)
        self.assertEqual(checks["directory_history_pages_wrong_pin_409"]["case_count"], 2)
        self.assertIs(checks["directory_history_pages_wrong_pin_409"]["pin_priority_with_valid_args"], True)
        self.assertIs(checks["directory_history_pages_wrong_pin_409"]["hint_mentions_repin"], True)
        self.assertIs(checks["directory_history_pages_wrong_pin_409"]["automatic_retry_or_repin"], False)
        self.assertEqual(checks["directory_history_pages_wrong_pin_wrapped_existing_missing_409"]["case_count"], 10)
        self.assertEqual(checks["directory_history_pages_wrong_pin_wrapped_existing_missing_409"]["http_status"], 409)
        self.assertIs(checks["directory_history_pages_wrong_pin_wrapped_existing_missing_409"]["pin_priority_before_git"], True)
        self.assertEqual(checks["directory_history_pages_wrong_pin_invalid_local_400"]["code"], "bad_request")
        self.assertEqual(checks["directory_history_pages_wrong_pin_invalid_local_400"]["http_status"], 400)
        self.assertEqual(checks["directory_history_pages_wrong_pin_invalid_local_400"]["http_requests"], 0)
        self.assertIs(checks["directory_history_pages_wrong_pin_invalid_local_400"]["retryable"], False)
        self.assertEqual(checks["directory_history_pages_disabled_409"]["code"], "directory_history_pages_unavailable")
        self.assertEqual(checks["directory_history_pages_disabled_409"]["http_status"], 409)
        self.assertEqual(checks["directory_history_pages_disabled_409"]["http_requests"], 1)
        self.assertIs(checks["directory_history_pages_disabled_409"]["distinct_from_snapshot_mismatch"], True)
        self.assertIs(checks["directory_history_pages_disabled_409"]["never_empty_page"], True)
        self.assertEqual(checks["directory_history_pages_boundary_positive_and_recovery"]["boundary_cases"], 5)
        self.assertIs(checks["directory_history_pages_boundary_positive_and_recovery"]["exact_4096_ascii"], True)
        self.assertIs(checks["directory_history_pages_boundary_positive_and_recovery"]["exact_4096_utf8"], True)
        self.assertIs(checks["directory_history_pages_boundary_positive_and_recovery"]["missing_404"], True)
        self.assertIs(checks["directory_history_pages_boundary_positive_and_recovery"]["colon_literal"], True)
        self.assertIs(checks["directory_history_pages_boundary_positive_and_recovery"]["whitespace_only_path_literal"], True)
        self.assertIs(checks["directory_history_pages_boundary_positive_and_recovery"]["recovery_after_errors"], True)
        self.assertEqual(checks["search_literal"]["http_requests"], 1)
        self.assertEqual(checks["search_literal"]["outcome"], "has_more")
        self.assertEqual(checks["search_literal"]["hits"], 1)
        self.assertEqual(
            checks["search_literal_cursor_continuation"]["limit_change"], "1->2"
        )
        self.assertEqual(
            checks["search_literal_cursor_continuation"]["http_requests"], 1
        )
        self.assertIs(
            checks["search_literal_cursor_continuation"]["cursor_forwarded_unchanged"],
            True,
        )
        self.assertEqual(
            checks["search_literal_wrong_pin_409"]["code"], "snapshot_mismatch"
        )
        self.assertEqual(checks["search_literal_wrong_pin_409"]["http_status"], 409)
        self.assertEqual(checks["search_literal_wrong_pin_409"]["http_requests"], 1)
        self.assertEqual(checks["symbols_prefix_pages"]["http_requests"], 1)
        self.assertEqual(checks["symbols_prefix_pages"]["outcome"], "truncated")
        self.assertEqual(checks["symbols_prefix_pages"]["entries"], 1)
        self.assertEqual(
            checks["symbols_prefix_pages_cursor_continuation"]["limit_change"],
            "1->2",
        )
        self.assertEqual(
            checks["symbols_prefix_pages_cursor_continuation"]["http_requests"], 1
        )
        self.assertIs(
            checks["symbols_prefix_pages_cursor_continuation"][
                "cursor_forwarded_unchanged"
            ],
            True,
        )
        self.assertEqual(
            checks["symbols_prefix_pages_wrong_pin_409"]["code"], "snapshot_mismatch"
        )
        self.assertEqual(
            checks["symbols_prefix_pages_wrong_pin_409"]["http_status"], 409
        )
        self.assertEqual(
            checks["symbols_prefix_pages_wrong_pin_409"]["http_requests"], 1
        )
        self.assertEqual(checks["include"]["http_requests"], 2)
        self.assertIs(checks["include"]["heuristic_line_null"], True)
        self.assertEqual(checks["include_invalid_occurrence"]["line"], 1)
        self.assertEqual(checks["include_local_structural_400"]["case_count"], 3)
        self.assertIs(checks["partial_refs"]["is_error"], False)
        self.assertIs(checks["prompt_injection_inert_data"]["marker_created"], False)
        self.assertIs(report["cleanup"]["temp_dir_removed"], True)
        self.assertTrue(report["cleanup"]["sdk_children_closed"])
        self.assertIs(report["cleanup_ok"], True)
        self.assertIn("cleanup_timeout_s", report["cleanup"])
        self.assertIn("cleanup_ms", report["cleanup"])
        self.assertEqual(report["proxy_requests"]["a_count"], 156)
        self.assertEqual(report["proxy_requests"]["b_count"], 146)
        self.assertEqual(checks["file_symbols"]["http_requests"], 2)
        self.assertEqual(checks["file_symbols_missing_404"]["http_requests"], 1)
        self.assertEqual(checks["file_symbols_wrong_pin_409"]["http_requests"], 1)
        self.assertEqual(checks["file_symbols_local_structural_400"]["case_count"], 6)

    def test_continuation_failure_report_redacts_same_real_session_token(self) -> None:
        binary = str(Path(os.environ["XREF_BIN"]).resolve())
        original_check = M.check
        cases = (
            (
                "file",
                "file_history_pages continuation must forward only encoded page_token",
                "/api/v1/file/history/pages?page_token=",
                "fhp1:",
            ),
            (
                "directory",
                "directory_history_pages continuation must forward only encoded page_token",
                "/api/v1/directory/history/pages?page_token=",
                "dhp1:",
            ),
        )
        for label, expected_message, expected_prefix, raw_prefix in cases:
            with self.subTest(label=label):
                captured: list[dict] = []

                def fail_on_continuation_target(
                    condition, code, message, details=None, expected=expected_message
                ):
                    if (
                        code == "request_mismatch"
                        and message.startswith(expected)
                    ):
                        captured.append(details)
                        raise M.InteropError(code, message, details)
                    return original_check(condition, code, message, details)

                buf = io.StringIO()
                with mock.patch.object(
                    M, "check", side_effect=fail_on_continuation_target
                ):
                    with contextlib.redirect_stdout(buf):
                        rc = M.main(
                            [
                                "--binary",
                                binary,
                                "--timeout",
                                "60",
                                "--overall-timeout",
                                "900",
                            ]
                        )
                stdout = buf.getvalue()
                self.assertEqual(rc, 1)
                report = json.loads(stdout)
                self.assertIs(report["ok"], False)
                self.assertEqual(report["status"], "failed")
                self.assertEqual(report["error"]["code"], "request_mismatch")
                self.assertIs(report["cleanup_ok"], True)
                self.assertIs(report["cleanup"]["temp_dir_removed"], True)
                self.assertEqual(len(captured), 1)
                expected_target = captured[0]["expected"]
                self.assertTrue(expected_target.startswith(expected_prefix))
                encoded_token = expected_target.split("page_token=", 1)[1]
                raw_token = urllib.parse.unquote(encoded_token)
                self.assertTrue(raw_token.startswith(raw_prefix))
                self.assertIn(M.REDACTED_PAGE_TOKEN, stdout)
                self.assertNotIn(raw_token, stdout)
                self.assertNotIn(encoded_token, stdout)
                self.assertNotRegex(stdout, r"(?i)(?:fhp1|dhp1)(?::|%3a)")
                # Positive control: a normal success report is already covered
                # by the full smoke test above with zero token regex output.

    def test_cleanup_failure_is_not_reported_as_success(self) -> None:
        binary = str(Path(os.environ["XREF_BIN"]).resolve())
        args = argparse.Namespace(binary=binary, timeout=60.0, overall_timeout=900.0)
        report = M.build_report_preamble(args)
        real_remove = M.remove_tree_with_retry
        with mock.patch.object(M, "remove_tree_with_retry", return_value=False):
            with self.assertRaises(M.InteropError) as err:
                asyncio.run(M.run_async(args, report))
        self.assertEqual(err.exception.code, "cleanup_failed")
        self.assertIs(report.get("cleanup_ok"), False)
        self.assertIs(report["cleanup"]["temp_dir_removed"], False)
        self.assertIn("temp_dir_not_removed", report["cleanup"]["cleanup_errors"])
        temp_root = report["cleanup"].get("temp_root")
        if temp_root:
            self.assertTrue(real_remove(Path(temp_root), attempts=30))

    def test_missing_binary_returns_nonzero_structured_error(self) -> None:
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--binary", str(Path(os.getcwd()) / "does-not-exist-xref")],
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=60,
            check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        report = json.loads(result.stdout)
        self.assertIs(report["ok"], False)
        self.assertEqual(report["error"]["code"], "binary_not_found")


if __name__ == "__main__":
    unittest.main()
