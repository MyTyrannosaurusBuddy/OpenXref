#!/usr/bin/env python3
"""Validate actual HTTP v1 search/file/spans responses against the contract."""

import http.client
import json
import os
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

import yaml
from jsonschema import Draft202012Validator, ValidationError  # noqa: F401

ROOT = Path(__file__).resolve().parent.parent
SCHEMA_DIR = ROOT / "docs" / "api" / "schemas"
OPENAPI = ROOT / "docs" / "api" / "openapi-v1.yaml"
BINARY = Path(os.environ.get("XREF_BIN", ROOT / "target" / "release" / "xref")).resolve()


def load_schema(name: str) -> dict:
    schema = json.loads((SCHEMA_DIR / name).read_text(encoding="utf-8"))
    Draft202012Validator.check_schema(schema)
    return schema


def write_lf(path: Path, text: str) -> None:
    """Write a UTF-8 fixture with fixed LF line endings on every platform.

    Path.write_text() translates '\\n' to os.linesep on Windows; fixtures that
    assert LF-only line splitting must stay byte-identical across platforms.
    """
    path.write_bytes(text.encode("utf-8"))


SCHEMAS = {
    "error": load_schema("error.schema.json"),
    "search": load_schema("search-response.schema.json"),
    "file": load_schema("file-response.schema.json"),
    "file_find": load_schema("file-find-response.schema.json"),
    "spans": load_schema("spans-response.schema.json"),
    "health": load_schema("health-response.schema.json"),
    "context_item_error": load_schema("context-item-error.schema.json"),
}
VALIDATORS = {
    name: Draft202012Validator(schema) for name, schema in SCHEMAS.items()
}


def validate(kind: str, payload: dict) -> None:
    errors = sorted(VALIDATORS[kind].iter_errors(payload), key=lambda e: list(e.path))
    if errors:
        first = errors[0]
        path = "/".join(str(p) for p in first.path) or "<root>"
        raise AssertionError(
            f"{kind} response does not match schema at {path}: {first.message}\n{json.dumps(payload, ensure_ascii=False)[:2000]}"
        )


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


@unittest.skipUnless(BINARY.exists(), f"missing xref binary: {BINARY}")
class ApiSchemaTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.tmp = tempfile.TemporaryDirectory()
        root = Path(cls.tmp.name)
        cls.corpus = root / "corpus"
        cls.corpus.mkdir()
        write_lf(cls.corpus / "a.h", "int helper(void);\n")
        write_lf(
            cls.corpus / "a.c",
            '#include "a.h"\n'
            "int helper(void) { return 1; }\n"
            "int caller(void) { return helper() + missing_name; }\n",
        )
        # 205 one-hit lines let the tests observe search limit clamping:
        # limit=0 -> effective 1 hit; limit=201 -> effective 200 hits.
        write_lf(
            cls.corpus / "many.c",
            "".join(f"int m{i}(void) {{ return needle; }}\n" for i in range(205)),
        )
        write_lf(
            cls.corpus / "utf16.c",
            "/* 😀 */ int alpha(void) { return 1; }\n"
            "int beta(void) { return alpha(); }\n",
        )
        write_lf(
            cls.corpus / "huge.txt",
            "".join("z" * 100 + "\n" for _ in range(5000)),
        )
        # #156 literal find fixtures: literal %/+ space and NFC/NFD content,
        # plus two files whose pack bytes are corrupted below into binary NUL
        # and invalid UTF-8 content for typed file_content_unavailable tests.
        write_lf(cls.corpus / "find_literal.txt", "lit %+ caf\u00e9\nCafe\u0301 lit %+\n")
        write_lf(cls.corpus / "find_probe_binary.txt", "find probe text\n")
        write_lf(cls.corpus / "find_probe_encoding.txt", "find probe text\n")
        cls.request_count = 0
        cls.index = root / "index"
        subprocess.run(
            [str(BINARY), "index", str(cls.corpus), "-o", str(cls.index)],
            check=True,
            capture_output=True,
            text=True,
        )
        # Corrupt only the dedicated probe files inside their immutable pack
        # ranges (lengths unchanged so the snapshot still loads).
        current_generation = (cls.index / "CURRENT").read_text(encoding="utf-8").strip()
        gen_dir = cls.index / "generations" / current_generation
        manifest = json.loads((gen_dir / "manifest.json").read_text(encoding="utf-8"))
        pack_paths = {
            pack["id"]: gen_dir.parent
            / pack.get("generation", current_generation)
            / pack["file"]
            for pack in manifest["content"]["packs"]
        }
        con = sqlite3.connect(gen_dir / "index.sqlite")
        try:
            for rel, bad_byte in (
                ("find_probe_binary.txt", 0x00),
                ("find_probe_encoding.txt", 0xFF),
            ):
                row = con.execute(
                    "SELECT content_pack, content_offset FROM files WHERE path=?",
                    (rel,),
                ).fetchone()
                assert row is not None, rel
                with open(pack_paths[row[0]], "r+b") as handle:
                    handle.seek(row[1])
                    handle.write(bytes([bad_byte]))
        finally:
            con.close()
        cls.port = free_port()
        cls.server = subprocess.Popen(
            [
                str(BINARY),
                "serve",
                "-i",
                str(cls.index),
                "-r",
                str(cls.corpus),
                "-p",
                str(cls.port),
                "--bind",
                "127.0.0.1",
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        deadline = time.time() + 10
        while time.time() < deadline:
            if cls.server.poll() is not None:
                raise RuntimeError("xref serve exited before becoming healthy")
            try:
                status, _headers, _payload = cls.get("/api/v1/health")
                if status == 200:
                    break
            except OSError:
                pass
            time.sleep(0.05)
        else:
            cls.tearDownClass()
            raise RuntimeError("xref serve did not become healthy")
        status, headers, stats = cls.get("/api/v1/stats")
        assert status == 200, stats
        cls.snapshot = stats["snapshot_id"]

    @classmethod
    def tearDownClass(cls) -> None:
        if hasattr(cls, "server"):
            cls.server.terminate()
            try:
                cls.server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                cls.server.kill()
                cls.server.wait(timeout=5)
        if hasattr(cls, "tmp"):
            cls.tmp.cleanup()

    @classmethod
    def _request(
        cls, url: str, data: bytes | None = None, method: str = "GET"
    ) -> tuple[int, dict, object]:
        cls.request_count += 1
        headers = {"Content-Type": "application/json"} if data is not None else {}
        request = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(request, timeout=10) as response:
                body = response.read()
                response_headers = dict(response.headers.items())
                status = response.status
        except urllib.error.HTTPError as error:
            body = error.read()
            response_headers = dict(error.headers.items())
            status = error.code
        content_type = next(
            (
                value
                for key, value in response_headers.items()
                if key.lower() == "content-type"
            ),
            "",
        )
        if not content_type.startswith("application/json"):
            raise AssertionError(f"{url}: expected application/json, got {content_type!r}")
        return status, response_headers, json.loads(body)

    @classmethod
    def get(cls, path: str) -> tuple[int, dict, object]:
        url = f"http://127.0.0.1:{cls.port}{path}"
        return cls._request(url)

    @classmethod
    def post(cls, path: str, payload: object) -> tuple[int, dict, object]:
        url = f"http://127.0.0.1:{cls.port}{path}"
        return cls._request(url, json.dumps(payload).encode("utf-8"), "POST")

    def test_openapi_slice_and_schema_refs(self) -> None:
        spec = yaml.safe_load(OPENAPI.read_text(encoding="utf-8"))
        self.assertTrue(str(spec.get("openapi", "")).startswith("3.1"))
        self.assertEqual(
            set(spec["paths"]),
            {
                "/api/v1/search",
                "/api/v1/file",
                "/api/v1/file/find",
                "/api/v1/xref/spans",
            },
        )
        find_op = spec["paths"]["/api/v1/file/find"]["get"]
        find_params = {p["name"]: p for p in find_op["parameters"]}
        for required_param in ("snapshot_id", "path", "needle"):
            self.assertTrue(find_params[required_param].get("required"))
        self.assertEqual(find_params["limit"]["schema"]["minimum"], 1)
        self.assertEqual(find_params["limit"]["schema"]["maximum"], 200)
        self.assertEqual(find_params["limit"]["schema"]["default"], 20)

        def walk(value):
            if isinstance(value, dict):
                ref = value.get("$ref")
                if isinstance(ref, str) and ref.startswith("./"):
                    target = (OPENAPI.parent / ref).resolve()
                    self.assertTrue(target.is_file(), ref)
                    Draft202012Validator.check_schema(
                        json.loads(target.read_text(encoding="utf-8"))
                    )
                for item in value.values():
                    walk(item)
            elif isinstance(value, list):
                for item in value:
                    walk(item)

        walk(spec)

        # Request bounds are legal-input bounds; effective server limits are
        # separate (the handler clamps 0 and over-max instead of returning 400).
        search_params = {
            p["name"]: p for p in spec["paths"]["/api/v1/search"]["get"]["parameters"]
        }
        limit = search_params["limit"]
        self.assertEqual(limit["schema"]["minimum"], 0)
        self.assertNotIn("maximum", limit["schema"])
        self.assertEqual(limit["x-effective-minimum"], 1)
        self.assertEqual(limit["x-effective-maximum"], 200)
        self.assertIn("clamp", limit["description"])

        spans_op = spec["paths"]["/api/v1/xref/spans"]["get"]
        spans_params = {p["name"]: p for p in spans_op["parameters"]}
        cap = spans_params["cap"]
        self.assertEqual(cap["schema"]["minimum"], 0)
        self.assertNotIn("maximum", cap["schema"])
        self.assertEqual(cap["x-effective-minimum"], 1)
        self.assertEqual(cap["x-effective-maximum"], 20000)
        self.assertIn("clamp", cap["description"])
        # The spans handler truncates with a 200 JSON response; 413 belongs to
        # other endpoints (e.g. refs) and must not be documented on this path.
        self.assertNotIn("413", spans_op["responses"])
        self.assertNotIn("ResponseTooLarge", spec["components"]["responses"])

    def test_search_success_snapshot_and_typed_errors(self) -> None:
        status, _headers, payload = self.get("/api/v1/search?q=helper")
        self.assertEqual(status, 200)
        validate("search", payload)
        self.assertGreater(len(payload["hits"]), 0)
        self.assertEqual(payload["snapshot_id"], self.snapshot)

        status, _headers, pinned = self.get(
            f"/api/v1/search?q=helper&snapshot_id={urllib.parse.quote(self.snapshot)}"
        )
        self.assertEqual(status, 200)
        validate("search", pinned)

        status, _headers, mismatch = self.get(
            "/api/v1/search?q=helper&snapshot_id=wrong-snapshot"
        )
        self.assertEqual(status, 409)
        validate("error", mismatch)
        self.assertEqual(mismatch["code"], "snapshot_mismatch")
        self.assertFalse(mismatch["retryable"])

        status, _headers, bad_limit = self.get("/api/v1/search?q=helper&limit=abc")
        self.assertEqual(status, 400)
        validate("error", bad_limit)
        self.assertEqual(bad_limit["code"], "bad_request")
        self.assertFalse(bad_limit["retryable"])

        # Search limit is a clamp, not a validation error: 0 -> 1, 201 -> 200.
        status, _headers, zero = self.get("/api/v1/search?q=needle&limit=0")
        self.assertEqual(status, 200)
        validate("search", zero)
        self.assertEqual(len(zero["hits"]), 1)
        self.assertEqual(zero["next_offset"], 1)
        self.assertFalse(zero["complete"])

        status, _headers, over = self.get("/api/v1/search?q=needle&limit=201")
        self.assertEqual(status, 200)
        validate("search", over)
        self.assertEqual(len(over["hits"]), 200)
        self.assertEqual(over["next_offset"], 200)
        self.assertFalse(over["complete"])

    def test_file_success_empty_tail_and_typed_errors(self) -> None:
        status, _headers, payload = self.get(
            f"/api/v1/file?path=a.c&start_line=0&end_line=2&snapshot_id={urllib.parse.quote(self.snapshot)}"
        )
        self.assertEqual(status, 200)
        validate("file", payload)
        self.assertEqual(payload["path"], "a.c")
        self.assertEqual(payload["encoding"], "utf-8-lossy")
        self.assertEqual(len(payload["lines"]), 2)

        total = payload["total_lines"]
        status, _headers, empty_tail = self.get(
            f"/api/v1/file?path=a.c&start_line={total}"
        )
        self.assertEqual(status, 200)
        validate("file", empty_tail)
        self.assertEqual(empty_tail["lines"], [])
        self.assertEqual(empty_tail["start_line"], total)

        status, _headers, bad_range = self.get(
            f"/api/v1/file?path=a.c&start_line={total + 1}"
        )
        self.assertEqual(status, 400)
        validate("error", bad_range)
        self.assertEqual(bad_range["code"], "bad_request")

        status, _headers, missing = self.get("/api/v1/file?path=missing.c")
        self.assertEqual(status, 404)
        validate("error", missing)
        self.assertEqual(missing["code"], "not_found")

    def test_spans_success_partial_and_typed_errors(self) -> None:
        status, _headers, payload = self.get(
            f"/api/v1/xref/spans?path=a.c&start_line=0&end_line=5&snapshot_id={urllib.parse.quote(self.snapshot)}"
        )
        self.assertEqual(status, 200)
        validate("spans", payload)
        self.assertGreater(len(payload["spans"]), 0)
        self.assertTrue(payload["complete"])
        self.assertFalse(payload["truncated"])
        self.assertIsNone(payload["partial_reason"])

        status, _headers, partial = self.get(
            "/api/v1/xref/spans?path=a.c&start_line=0&end_line=5&cap=1"
        )
        self.assertEqual(status, 200)
        validate("spans", partial)
        self.assertFalse(partial["complete"])
        self.assertTrue(partial["truncated"])
        self.assertTrue(partial["spans_truncated"])
        self.assertIsInstance(partial["partial_reason"], str)
        self.assertLessEqual(len(partial["spans"]), 1)

        # Spans cap is also a clamp: cap=0 behaves as effective cap 1 and
        # still returns 200 truncated JSON, never 400/413.
        status, _headers, zero_cap = self.get(
            "/api/v1/xref/spans?path=a.c&start_line=0&end_line=5&cap=0"
        )
        self.assertEqual(status, 200)
        validate("spans", zero_cap)
        self.assertFalse(zero_cap["complete"])
        self.assertTrue(zero_cap["truncated"])
        self.assertTrue(zero_cap["spans_truncated"])
        self.assertIsInstance(zero_cap["partial_reason"], str)
        self.assertLessEqual(len(zero_cap["spans"]), 1)

        # Values above the hard cap clamp to 20000 rather than returning 400.
        status, _headers, over_cap = self.get(
            "/api/v1/xref/spans?path=a.c&start_line=0&end_line=5&cap=20001"
        )
        self.assertEqual(status, 200)
        validate("spans", over_cap)
        self.assertTrue(over_cap["complete"])
        self.assertFalse(over_cap["truncated"])

        status, _headers, bad_range = self.get(
            "/api/v1/xref/spans?path=a.c&start_line=9999"
        )
        self.assertEqual(status, 400)
        validate("error", bad_range)

        status, _headers, missing = self.get("/api/v1/xref/spans?path=missing.c")
        self.assertEqual(status, 404)
        validate("error", missing)

    def test_context_batch_real_http_parity_utf16_errors_limits_and_round_trips(self) -> None:
        snap = urllib.parse.quote(self.snapshot)
        before = self.request_count
        status, _headers, file_get = self.get(
            f"/api/v1/file?path=utf16.c&start_line=0&end_line=2&snapshot_id={snap}"
        )
        self.assertEqual(status, 200)
        status, _headers, xref_get = self.get(
            f"/api/v1/xref?path=utf16.c&line=0&character=13&origin=l1&snapshot_id={snap}"
        )
        self.assertEqual(status, 200)
        self.assertEqual(xref_get["targets"][0]["definition"]["start_character"], 13)
        single_round_trips = self.request_count - before
        self.assertEqual(single_round_trips, 2)

        before = self.request_count
        status, _headers, batch = self.post(
            "/api/v1/context",
            {
                "snapshot_id": self.snapshot,
                "items": [
                    {"kind": "file", "path": "utf16.c", "start_line": 0, "end_line": 2},
                    {
                        "kind": "xref",
                        "path": "utf16.c",
                        "line": 0,
                        "character": 13,
                        "origin": "l1",
                    },
                    {"kind": "file", "path": "missing.c"},
                ],
            },
        )
        batch_round_trips = self.request_count - before
        self.assertEqual(batch_round_trips, 1)
        print(
            f"context batch round trips: {single_round_trips} GET -> {batch_round_trips} POST "
            "(mixed file+xref, UTF-16)"
        )
        self.assertEqual(status, 200, batch)
        self.assertTrue(batch["complete"])
        self.assertFalse(batch["limit_status"]["hit"])
        self.assertEqual(batch["snapshot_id"], self.snapshot)
        self.assertEqual(len(batch["items"]), 3)
        self.assertEqual(batch["items"][0]["ok"], True)
        self.assertEqual(batch["items"][0]["data"], file_get)
        self.assertEqual(batch["items"][1]["ok"], True)
        self.assertEqual(batch["items"][1]["data"], xref_get)
        self.assertEqual(batch["items"][2]["ok"], False)
        self.assertEqual(batch["items"][2]["error"]["code"], "not_found")
        self.assertNotIn("data", batch["items"][2])
        self.assertEqual(batch["work"]["successful_items"], 2)
        self.assertEqual(batch["work"]["failed_items"], 1)
        self.assertEqual(batch["work"]["skipped_items"], 0)
        self.assertEqual(
            batch["work"]["successful_items"] + batch["work"]["failed_items"]
            + batch["work"]["skipped_items"],
            batch["work"]["items_requested"],
        )
        for item in batch["items"]:
            if item["ok"] is False:
                VALIDATORS["context_item_error"].validate(item["error"])

        # Real cross-file declaration/definition xref: work must charge the
        # input file plus the cross-file a.h/a.c source reads, not just input.
        caller_line = "int caller(void) { return helper() + missing_name; }"
        helper_char = caller_line.index("helper") + 1
        status, _headers, cross_get = self.get(
            f"/api/v1/xref?path=a.c&line=2&character={helper_char}&snapshot_id={snap}"
        )
        self.assertEqual(status, 200, cross_get)
        location_paths = {
            loc["path"] for loc in cross_get["targets"][0]["locations"]
        }
        self.assertEqual(location_paths, {"a.h", "a.c"})
        status, _headers, cross = self.post(
            "/api/v1/context",
            {
                "snapshot_id": self.snapshot,
                "items": [
                    {
                        "kind": "xref",
                        "path": "a.c",
                        "line": 2,
                        "character": helper_char,
                    }
                ],
            },
        )
        self.assertEqual(status, 200, cross)
        self.assertTrue(cross["complete"])
        self.assertEqual(cross["items"][0]["data"], cross_get)
        expected_work = (
            (self.corpus / "a.c").stat().st_size
            + (self.corpus / "a.h").stat().st_size
        )
        self.assertEqual(cross["work"]["file_bytes_read"], expected_work)
        self.assertGreater(
            expected_work, (self.corpus / "a.c").stat().st_size
        )

        status, _headers, mismatch = self.post(
            "/api/v1/context",
            {
                "snapshot_id": "gen-stale",
                "items": [{"kind": "file", "path": "utf16.c"}],
            },
        )
        self.assertEqual(status, 409)
        self.assertEqual(mismatch["code"], "snapshot_mismatch")
        too_many = [{"kind": "file", "path": "a.c"} for _ in range(17)]
        status, _headers, over = self.post(
            "/api/v1/context",
            {"snapshot_id": self.snapshot, "items": too_many},
        )
        self.assertEqual(status, 400)
        self.assertEqual(over["code"], "bad_request")
        huge_items = [
            {"kind": "file", "path": "huge.txt", "start_line": 0, "end_line": 5000}
            for _ in range(5)
        ]
        status, _headers, limited = self.post(
            "/api/v1/context",
            {"snapshot_id": self.snapshot, "items": huge_items},
        )
        self.assertEqual(status, 200, limited)
        self.assertFalse(limited["complete"])
        self.assertTrue(limited["limit_status"]["hit"])
        self.assertEqual(limited["limit_status"]["kind"], "response_bytes")
        self.assertTrue(
            any(
                item["ok"] is False and item["error"]["code"] == "batch_limit_exceeded"
                for item in limited["items"]
            )
        )
        for item in limited["items"]:
            if item["ok"] is False:
                VALIDATORS["context_item_error"].validate(item["error"])
        self.assertEqual(
            limited["work"]["successful_items"] + limited["work"]["failed_items"]
            + limited["work"]["skipped_items"],
            limited["work"]["items_requested"],
        )
        self.assertEqual(
            limited["work"]["items_processed"],
            limited["work"]["successful_items"] + limited["work"]["failed_items"],
        )

    def test_context_content_type_415_and_item_error_schema(self) -> None:
        payload = {
            "snapshot_id": self.snapshot,
            "items": [{"kind": "file", "path": "a.c"}],
        }
        url = f"http://127.0.0.1:{self.port}/api/v1/context"

        def post_raw(content_type: str | None) -> tuple[int, object]:
            headers = {}
            if content_type is not None:
                headers["Content-Type"] = content_type
            request = urllib.request.Request(
                url,
                data=json.dumps(payload).encode("utf-8"),
                headers=headers,
                method="POST",
            )
            try:
                with urllib.request.urlopen(request, timeout=10) as response:
                    return response.status, json.loads(response.read())
            except urllib.error.HTTPError as error:
                return error.code, json.loads(error.read())

        for content_type in (None, "", "text/plain", "application/json-patch+json"):
            status, error = post_raw(content_type)
            self.assertEqual(status, 415, (content_type, error))
            validate("error", error)
            self.assertEqual(error["code"], "unsupported_media_type")
            self.assertFalse(error["retryable"])
        status, accepted = post_raw("APPLICATION/JSON; charset=UTF-8")
        self.assertEqual(status, 200, accepted)
        self.assertEqual(accepted["items"][0]["ok"], True)

        # Item error schema accepts batch deadline errors and the #150 typed
        # exact-path unavailable code, and rejects wrong retryability/limit
        # kinds; top-level error schema stays closed.
        deadline_error = {
            "error": "context batch deadline exceeded",
            "code": "batch_deadline_exceeded",
            "retryable": True,
            "limit": {"kind": "deadline", "limit": 5000, "used": 12},
        }
        VALIDATORS["context_item_error"].validate(deadline_error)
        VALIDATORS["context_item_error"].validate(
            {
                "error": "lacks required materialized reference posting",
                "code": "refs_exact_path_unavailable",
                "retryable": False,
            }
        )
        bad = json.loads(json.dumps(deadline_error))
        bad["retryable"] = False
        with self.assertRaises(ValidationError):
            VALIDATORS["context_item_error"].validate(bad)
        bad = json.loads(json.dumps(deadline_error))
        bad["limit"]["kind"] = "response_bytes"
        with self.assertRaises(ValidationError):
            VALIDATORS["context_item_error"].validate(bad)
        with self.assertRaises(ValidationError):
            VALIDATORS["error"].validate(
                {"error": "x", "code": "batch_deadline_exceeded", "retryable": True}
            )

    def test_context_refs_exact_path_item_errors_real_http_match_schema(self) -> None:
        snap = urllib.parse.quote(self.snapshot)
        status, _headers, symbols = self.get(
            f"/api/v1/symbols?name=helper&role=definition&snapshot_id={snap}"
        )
        self.assertEqual(status, 200, symbols)
        symbol_id = symbols["symbols"][0]["symbol_id"]
        exact_query = urllib.parse.urlencode(
            {
                "snapshot_id": self.snapshot,
                "symbol_id": symbol_id,
                "limit": 1,
                "exact_path": "a.c",
            }
        )
        status, _headers, direct = self.get(f"/api/v1/refs?{exact_query}")
        self.assertEqual(status, 200, direct)
        self.assertEqual(direct["exact_path"], "a.c")
        self.assertEqual(direct["limit"], 1)
        self.assertIn("terminal", direct)
        self.assertIn("complete", direct)
        self.assertNotIn("next_offset", direct)

        legacy_query = urllib.parse.urlencode(
            {"snapshot_id": self.snapshot, "symbol_id": symbol_id, "limit": 1}
        )
        status, _headers, legacy_direct = self.get(f"/api/v1/refs?{legacy_query}")
        self.assertEqual(status, 200, legacy_direct)

        batch_items = [
            {"kind": "file", "path": "a.c", "start_line": 0, "end_line": 1},
            {
                "kind": "refs",
                "symbol_id": symbol_id,
                "limit": 1,
                "exact_path": "a.c",
            },
            {"kind": "refs", "symbol_id": symbol_id, "exact_path": None},
            {"kind": "refs", "symbol_id": symbol_id, "exact_path": 5},
            {"kind": "refs", "symbol_id": symbol_id, "exact_path": ""},
            {"kind": "refs", "symbol_id": symbol_id, "exact_path": "../a.c"},
            {
                "kind": "refs",
                "symbol_id": symbol_id,
                "limit": 0,
                "exact_path": "a.c",
            },
            {
                "kind": "refs",
                "symbol_id": symbol_id,
                "offset": 1,
                "exact_path": "a.c",
            },
            {"kind": "refs", "symbol_id": symbol_id, "limit": 1},
            {"kind": "file", "path": "a.c", "start_line": 0, "end_line": 1},
        ]
        status, _headers, batch = self.post(
            "/api/v1/context",
            {"snapshot_id": self.snapshot, "items": batch_items},
        )
        self.assertEqual(status, 200, batch)
        self.assertTrue(batch["complete"], batch)
        self.assertFalse(batch["limit_status"]["hit"])
        out = batch["items"]
        self.assertEqual(len(out), len(batch_items))
        self.assertTrue(out[0]["ok"], out[0])
        self.assertTrue(out[1]["ok"], out[1])
        self.assertEqual(out[1]["data"], direct)
        self.assertNotIn("next_offset", out[1]["data"])
        for index in range(2, 8):
            item = out[index]
            self.assertEqual(item["index"], index)
            self.assertEqual(item["kind"], "refs")
            self.assertFalse(item["ok"], item)
            self.assertNotIn("data", item)
            VALIDATORS["context_item_error"].validate(item["error"])
            self.assertFalse(item["error"]["retryable"])
            self.assertEqual(item["error"]["code"], "bad_request")
        self.assertTrue(out[8]["ok"], out[8])
        self.assertEqual(out[8]["data"], legacy_direct)
        self.assertNotIn("exact_path", out[8]["data"])
        self.assertNotIn("terminal", out[8]["data"])
        self.assertTrue(out[9]["ok"], out[9])
        self.assertEqual(batch["work"]["successful_items"], 4)
        self.assertEqual(batch["work"]["failed_items"], 6)
        self.assertEqual(batch["work"]["skipped_items"], 0)
        self.assertEqual(batch["work"]["refs_items_ok"], 2)
        self.assertEqual(
            batch["work"]["successful_items"] + batch["work"]["failed_items"]
            + batch["work"]["skipped_items"],
            batch["work"]["items_requested"],
        )

    def test_context_batch_real_http_does_not_cross_generations(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            corpus = root / "corpus"
            corpus.mkdir()
            write_lf(corpus / "a.c", "int a(void) { return 1; }\n")
            index = root / "index"
            subprocess.run(
                [str(BINARY), "index", str(corpus), "-o", str(index)],
                check=True,
                capture_output=True,
                text=True,
            )
            gen_a = (index / "CURRENT").read_text().strip()
            write_lf(corpus / "a.c", "int a(void) { return 2; }\n")
            subprocess.run(
                [str(BINARY), "index", str(corpus), "-o", str(index)],
                check=True,
                capture_output=True,
                text=True,
            )
            gen_b = (index / "CURRENT").read_text().strip()
            self.assertNotEqual(gen_a, gen_b)
            port = free_port()
            server = subprocess.Popen(
                [
                    str(BINARY),
                    "serve",
                    "-i",
                    str(index),
                    "-r",
                    str(corpus),
                    "-p",
                    str(port),
                    "--bind",
                    "127.0.0.1",
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            try:
                deadline = time.time() + 10
                while time.time() < deadline:
                    try:
                        with urllib.request.urlopen(
                            f"http://127.0.0.1:{port}/api/v1/health", timeout=1
                        ) as response:
                            if response.status == 200:
                                break
                    except OSError:
                        time.sleep(0.05)
                else:
                    raise RuntimeError("temporary server did not become healthy")

                def post(payload: dict) -> tuple[int, object]:
                    request = urllib.request.Request(
                        f"http://127.0.0.1:{port}/api/v1/context",
                        data=json.dumps(payload).encode("utf-8"),
                        headers={"Content-Type": "application/json"},
                        method="POST",
                    )
                    try:
                        with urllib.request.urlopen(request, timeout=10) as response:
                            return response.status, json.loads(response.read())
                    except urllib.error.HTTPError as error:
                        return error.code, json.loads(error.read())

                status, stale = post(
                    {
                        "snapshot_id": gen_a,
                        "items": [{"kind": "file", "path": "a.c"}],
                    }
                )
                self.assertEqual(status, 409, stale)
                self.assertEqual(stale["code"], "snapshot_mismatch")
                status, current = post(
                    {
                        "snapshot_id": gen_b,
                        "items": [{"kind": "file", "path": "a.c"}],
                    }
                )
                self.assertEqual(status, 200, current)
                self.assertEqual(current["snapshot_id"], gen_b)
                self.assertEqual(
                    current["items"][0]["data"]["lines"],
                    ["int a(void) { return 2; }", ""],
                )
            finally:
                server.terminate()
                try:
                    server.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait(timeout=5)

    def test_context_real_http_crlf_negative_control_keeps_cr_and_generation(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            corpus = root / "corpus"
            corpus.mkdir()
            write_lf(corpus / "a.c", "int a(void) { return 1; }\n")
            # Exact raw CRLF bytes: LF-only splitting must keep the trailing
            # CR as part of the line, never stripped to fit an assertion.
            (corpus / "crlf.c").write_bytes(b"int c(void) { return 3; }\r\n")
            index = root / "index"
            subprocess.run(
                [str(BINARY), "index", str(corpus), "-o", str(index)],
                check=True,
                capture_output=True,
                text=True,
            )
            gen_a = (index / "CURRENT").read_text(encoding="utf-8").strip()
            write_lf(corpus / "a.c", "int a(void) { return 2; }\n")
            subprocess.run(
                [str(BINARY), "index", str(corpus), "-o", str(index)],
                check=True,
                capture_output=True,
                text=True,
            )
            gen_b = (index / "CURRENT").read_text(encoding="utf-8").strip()
            self.assertNotEqual(gen_a, gen_b)
            port = free_port()
            server = subprocess.Popen(
                [
                    str(BINARY),
                    "serve",
                    "-i",
                    str(index),
                    "-r",
                    str(corpus),
                    "-p",
                    str(port),
                    "--bind",
                    "127.0.0.1",
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            try:
                deadline = time.time() + 10
                while time.time() < deadline:
                    try:
                        with urllib.request.urlopen(
                            f"http://127.0.0.1:{port}/api/v1/health", timeout=1
                        ) as response:
                            if response.status == 200:
                                break
                    except OSError:
                        time.sleep(0.05)
                else:
                    self.fail("temporary CRLF fixture server did not become healthy")

                def post(payload: dict) -> tuple[int, object]:
                    request = urllib.request.Request(
                        f"http://127.0.0.1:{port}/api/v1/context",
                        data=json.dumps(payload).encode("utf-8"),
                        headers={"Content-Type": "application/json"},
                        method="POST",
                    )
                    try:
                        with urllib.request.urlopen(request, timeout=10) as response:
                            return response.status, json.loads(response.read())
                    except urllib.error.HTTPError as error:
                        return error.code, json.loads(error.read())

                # Cross-generation pin is typed 409, never a silent pin switch.
                status, stale = post(
                    {
                        "snapshot_id": gen_a,
                        "items": [{"kind": "file", "path": "crlf.c"}],
                    }
                )
                self.assertEqual(status, 409, stale)
                self.assertEqual(stale["code"], "snapshot_mismatch")
                self.assertFalse(stale["retryable"])

                # New generation content is exact LF; the CRLF fixture keeps its
                # raw trailing CR in both context file items and direct /file.
                status, current = post(
                    {
                        "snapshot_id": gen_b,
                        "items": [
                            {"kind": "file", "path": "a.c"},
                            {"kind": "file", "path": "crlf.c"},
                        ],
                    }
                )
                self.assertEqual(status, 200, current)
                self.assertEqual(current["snapshot_id"], gen_b)
                self.assertEqual(
                    current["items"][0]["data"]["lines"],
                    ["int a(void) { return 2; }", ""],
                )
                self.assertEqual(
                    current["items"][1]["data"]["lines"],
                    ["int c(void) { return 3; }\r", ""],
                )
                with urllib.request.urlopen(
                    f"http://127.0.0.1:{port}/api/v1/file?path=crlf.c"
                    f"&snapshot_id={urllib.parse.quote(gen_b)}",
                    timeout=10,
                ) as response:
                    self.assertEqual(response.status, 200)
                    direct = json.load(response)
                self.assertEqual(direct["path"], "crlf.c")
                self.assertEqual(
                    direct["lines"], ["int c(void) { return 3; }\r", ""]
                )
            finally:
                server.terminate()
                try:
                    server.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait(timeout=5)

    def test_file_find_real_http_schema_states_literal_and_errors(self) -> None:
        def request_find(path: str, needle: str, limit: str | None = None, snapshot: str | None = None):
            params = {
                "snapshot_id": self.snapshot if snapshot is None else snapshot,
                "path": path,
                "needle": needle,
            }
            if limit is not None:
                params["limit"] = limit
            return self.get("/api/v1/file/find?" + urllib.parse.urlencode(params))

        def raw_request(method: str, target: str):
            connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
            try:
                connection.request(method, target)
                response = connection.getresponse()
                headers = {key.lower(): value for key, value in response.getheaders()}
                body = response.read()
                return response.status, headers, body
            finally:
                connection.close()

        # Truncated (K+1) and complete/no-hit literal responses validate.
        status, _headers, truncated = request_find("many.c", "needle", "1")
        self.assertEqual(status, 200, truncated)
        validate("file_find", truncated)
        self.assertEqual(truncated["snapshot_id"], self.snapshot)
        self.assertEqual(truncated["path"], "many.c")
        self.assertEqual(truncated["needle"], "needle")
        self.assertEqual(truncated["limit"], 1)
        self.assertEqual(truncated["outcome"], "truncated")
        self.assertEqual(len(truncated["entries"]), 1)
        self.assertEqual(truncated["work"]["entries_returned"], 1)
        self.assertEqual(truncated["work"]["matches_seen"], 2)
        self.assertEqual(truncated["work"]["scan_budget_bytes"], 8388608)
        self.assertEqual(truncated["work"]["files_read"], 1)
        self.assertEqual(truncated["work"]["files_scanned"], 1)
        self.assertLessEqual(truncated["work"]["bytes_scanned"], truncated["work"]["bytes_read"])
        first = truncated["entries"][0]
        self.assertEqual(first["byte_end"] - first["byte_start"], len("needle"))
        self.assertGreaterEqual(first["character"], 0)

        status, _headers, complete = request_find("a.c", "helper")
        self.assertEqual(status, 200, complete)
        validate("file_find", complete)
        self.assertEqual(complete["outcome"], "complete")
        self.assertGreaterEqual(len(complete["entries"]), 1)
        self.assertEqual(complete["work"]["entries_returned"], len(complete["entries"]))
        self.assertEqual(complete["work"]["matches_seen"], len(complete["entries"]))
        self.assertEqual(complete["work"]["bytes_scanned"], complete["work"]["bytes_read"])

        status, _headers, no_hit = request_find("a.c", "absent_token_xyz_123")
        self.assertEqual(status, 200, no_hit)
        validate("file_find", no_hit)
        self.assertEqual(no_hit["outcome"], "complete")
        self.assertEqual(no_hit["entries"], [])
        self.assertEqual(no_hit["work"]["matches_seen"], 0)

        # Default limit 20 and strict decimal rejection (never clamped).
        status, _headers, default_limit = request_find("many.c", "needle")
        self.assertEqual(status, 200, default_limit)
        validate("file_find", default_limit)
        self.assertEqual(default_limit["limit"], 20)
        self.assertEqual(default_limit["outcome"], "truncated")
        self.assertEqual(len(default_limit["entries"]), 20)
        for bad_limit in ("0", "201", "-1", "abc", "1.0", ""):
            status, _headers, error = request_find("a.c", "helper", bad_limit)
            self.assertEqual(status, 400, (bad_limit, error))
            validate("error", error)
            self.assertEqual(error["code"], "bad_request")
            self.assertFalse(error["retryable"])

        # Literal %/+/space and NFC/NFD needles, case-sensitive no conversion.
        status, _headers, literal_nfc = request_find("find_literal.txt", "lit %+ caf\u00e9")
        self.assertEqual(status, 200, literal_nfc)
        validate("file_find", literal_nfc)
        self.assertEqual(literal_nfc["needle"], "lit %+ caf\u00e9")
        self.assertEqual(len(literal_nfc["entries"]), 1)
        self.assertEqual(literal_nfc["entries"][0]["line"], 0)
        status, _headers, literal_nfd = request_find("find_literal.txt", "Cafe\u0301 lit %+")
        self.assertEqual(status, 200, literal_nfd)
        validate("file_find", literal_nfd)
        self.assertEqual(len(literal_nfd["entries"]), 1)
        self.assertEqual(literal_nfd["entries"][0]["line"], 1)
        status, _headers, literal_both = request_find("find_literal.txt", "lit %+")
        self.assertEqual(status, 200, literal_both)
        validate("file_find", literal_both)
        self.assertEqual(len(literal_both["entries"]), 2)

        # Strict query whitelist, duplicate/unknown/malformed/UTF-8 errors.
        base = urllib.parse.urlencode(
            {"snapshot_id": self.snapshot, "path": "a.c", "needle": "helper"}
        )
        for target in (
            "/api/v1/file/find?path=a.c&needle=helper",
            f"/api/v1/file/find?snapshot_id={urllib.parse.quote(self.snapshot)}&needle=helper",
            f"/api/v1/file/find?{base}&offset=1",
            f"/api/v1/file/find?{urllib.parse.urlencode({'snapshot_id': self.snapshot, 'path': 'a.c', 'needle': 'helper'})}&path=a.c",
            f"/api/v1/file/find?snapshot_id={urllib.parse.quote(self.snapshot)}&path=%ZZ&needle=x",
            f"/api/v1/file/find?snapshot_id={urllib.parse.quote(self.snapshot)}&path=%FF&needle=x",
        ):
            status, _headers, raw = raw_request("GET", target)
            self.assertEqual(status, 400, (target, raw))
            error = json.loads(raw)
            validate("error", error)
            self.assertEqual(error["code"], "bad_request")
            self.assertFalse(error["retryable"])

        # Missing/uncaught file 404; wrong pin priority 409.
        status, _headers, missing = request_find("missing.c", "x")
        self.assertEqual(status, 404, missing)
        validate("error", missing)
        self.assertEqual(missing["code"], "not_found")
        self.assertFalse(missing["retryable"])
        status, _headers, wrong_pin = request_find("missing.c", "x", "0", snapshot="wrong-pin")
        self.assertEqual(status, 409, wrong_pin)
        validate("error", wrong_pin)
        self.assertEqual(wrong_pin["code"], "snapshot_mismatch")
        self.assertFalse(wrong_pin["retryable"])
        status, _headers, raw = raw_request(
            "GET", "/api/v1/file/find?snapshot_id=wrong-pin"
        )
        self.assertEqual(status, 409, raw)
        raw_error = json.loads(raw)
        validate("error", raw_error)
        self.assertEqual(raw_error["code"], "snapshot_mismatch")

        # Corrupted pack content -> fixed sanitized 409 file_content_unavailable.
        for probe, expected_reason in (
            ("find_probe_binary.txt", "binary"),
            ("find_probe_encoding.txt", "UTF-8"),
        ):
            status, _headers, unavailable = request_find(probe, "probe")
            self.assertEqual(status, 409, unavailable)
            validate("error", unavailable)
            self.assertEqual(unavailable["code"], "file_content_unavailable")
            self.assertFalse(unavailable["retryable"])
            self.assertIn(expected_reason, unavailable["error"])
            message = unavailable["error"]
            self.assertNotIn("find_probe", message)
            self.assertNotIn("SELECT", message)
            self.assertNotIn(str(self.tmp.name), message)
            self.assertNotIn("entries", unavailable)
            self.assertNotIn("outcome", unavailable)
            self.assertNotIn("work", unavailable)

        # HEAD 405 + Allow: GET empty body with zero side effects; GET works.
        status, headers, body = raw_request(
            "HEAD",
            "/api/v1/file/find?" + urllib.parse.urlencode(
                {"snapshot_id": self.snapshot, "path": "a.c", "needle": "helper"}
            ),
        )
        self.assertEqual(status, 405)
        self.assertEqual(headers.get("allow"), "GET")
        self.assertEqual(body, b"")
        status, _headers, after_head = request_find("a.c", "helper")
        self.assertEqual(status, 200, after_head)
        validate("file_find", after_head)

        # Synthetic budget_exhausted empty partial validates against the closed
        # schema; unknown outcome/extra total/wrong budget are rejected.
        synthetic = {
            "snapshot_id": self.snapshot,
            "path": "over.txt",
            "needle": "absent",
            "limit": 20,
            "entries": [],
            "outcome": "budget_exhausted",
            "work": {
                "algorithm": "content_pack_bytes_kmp_utf16_lines",
                "scan_budget_bytes": 8388608,
                "bytes_read": 8388608,
                "bytes_scanned": 8388608,
                "files_read": 1,
                "files_scanned": 1,
                "matches_seen": 0,
                "entries_returned": 0,
            },
        }
        validate("file_find", synthetic)
        for bad in (
            {**synthetic, "outcome": "partial"},
            {**synthetic, "total": 0},
            {**synthetic, "work": {**synthetic["work"], "scan_budget_bytes": 999}},
        ):
            with self.assertRaises(AssertionError):
                validate("file_find", bad)

    def test_deliberately_mismatched_payload_fails_validation(self) -> None:
        status, _headers, payload = self.get("/api/v1/search?q=helper")
        self.assertEqual(status, 200)
        mutate = dict(payload)
        mutate.pop("hits")
        with self.assertRaises(ValidationError):
            VALIDATORS["search"].validate(mutate)

        mutate = json.loads(json.dumps(payload))
        mutate["hits"][0]["start_line"] = "not-an-integer"
        with self.assertRaises(ValidationError):
            VALIDATORS["search"].validate(mutate)

        status, _headers, spans = self.get(
            "/api/v1/xref/spans?path=a.c&start_line=0&end_line=5"
        )
        self.assertEqual(status, 200)
        spans["spans"][0]["status"] = "made-up-status"
        with self.assertRaises(ValidationError):
            VALIDATORS["spans"].validate(spans)

    def test_spans_invariants_reject_contradictory_completeness_flags(self) -> None:
        status, _headers, partial = self.get(
            "/api/v1/xref/spans?path=a.c&start_line=0&end_line=5&cap=1"
        )
        self.assertEqual(status, 200)
        validate("spans", partial)

        # Reviewer case: claim complete while truncated/spans_truncated remain
        # true. The schema must reject losing evidence as "complete".
        contradiction = json.loads(json.dumps(partial))
        contradiction["complete"] = True
        contradiction["partial_reason"] = None
        self.assertTrue(contradiction["truncated"])
        self.assertTrue(contradiction["spans_truncated"])
        with self.assertRaises(ValidationError):
            VALIDATORS["spans"].validate(contradiction)

        contradiction = json.loads(json.dumps(partial))
        contradiction["truncated"] = False
        contradiction["spans_truncated"] = False
        contradiction["includes_truncated"] = False
        with self.assertRaises(ValidationError):
            VALIDATORS["spans"].validate(contradiction)

        contradiction = json.loads(json.dumps(partial))
        contradiction["includes_truncated"] = False
        contradiction["spans_truncated"] = False
        with self.assertRaises(ValidationError):
            VALIDATORS["spans"].validate(contradiction)

        contradiction = json.loads(json.dumps(partial))
        contradiction["partial_reason"] = None
        with self.assertRaises(ValidationError):
            VALIDATORS["spans"].validate(contradiction)

        status, _headers, complete = self.get(
            "/api/v1/xref/spans?path=a.c&start_line=0&end_line=5"
        )
        self.assertEqual(status, 200)
        contradiction = json.loads(json.dumps(complete))
        contradiction["partial_reason"] = "unexpected"
        with self.assertRaises(ValidationError):
            VALIDATORS["spans"].validate(contradiction)

    def test_health_readiness_and_admission_telemetry_schema(self) -> None:
        status, _headers, health = self.get("/api/v1/health")
        self.assertEqual(status, 200)
        validate("health", health)
        self.assertIn(health["status"], ("ok", "degraded"))
        self.assertEqual(health["liveness"], "ok")
        self.assertEqual(health["ready"], health["status"] == "ok")
        self.assertEqual(health["ready"], health["readiness"] == "loaded_snapshot")
        self.assertEqual(health["ready"], len(health["failed_checks"]) == 0)
        admission = health["admission"]
        self.assertEqual(
            admission["executions_finished_total"],
            admission["executions_succeeded_total"]
            + admission["executions_errored_total"]
            + admission["executions_panicked_total"],
        )
        # The closed health schema must reject a degraded response claiming ready.
        contradiction = json.loads(json.dumps(health))
        contradiction.update(
            status="degraded",
            readiness="degraded",
            ready=False,
            failed_checks=["static:index.html"],
        )
        validate("health", contradiction)
        contradiction["ready"] = True
        with self.assertRaises(ValidationError):
            VALIDATORS["health"].validate(contradiction)

    def test_spans_budget_flag_matrix_and_unified_known_counts(self) -> None:
        status, _headers, complete = self.get(
            "/api/v1/xref/spans?path=a.c&start_line=0&end_line=5"
        )
        self.assertEqual(status, 200)
        validate("spans", complete)
        self.assertTrue(complete["complete"])
        self.assertFalse(complete["truncated"])
        self.assertFalse(complete["spans_truncated"])
        self.assertFalse(complete["includes_truncated"])
        self.assertIsNone(complete["partial_reason"])
        helper_defs = [
            span
            for span in complete["spans"]
            if span["name"] == "helper" and span["role"] == "definition"
        ]
        self.assertTrue(helper_defs, complete)
        for span in helper_defs:
            self.assertEqual(span["candidate_count"], 1, span)
            self.assertEqual(span["candidate_count_raw"], 1, span)

        # Every legal combination of the three truncation flags validates
        # against the closed schema and preserves the allOf invariants.
        for includes_truncated, spans_truncated, reason in (
            (True, False, "includes_budget: include row/byte budget reached"),
            (False, True, "spans_budget: response byte budget reached while serializing spans"),
            (
                True,
                True,
                "spans_budget: span cap; includes_budget: include row/byte budget reached",
            ),
        ):
            case = json.loads(json.dumps(complete))
            case.update(
                complete=False,
                truncated=True,
                includes_truncated=includes_truncated,
                spans_truncated=spans_truncated,
                partial_reason=reason,
            )
            validate("spans", case)

    def test_refs_exact_path_unavailable_real_http_matches_error_schema(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            corpus = root / "corpus"
            corpus.mkdir()
            write_lf(
                corpus / "a.c",
                "int exact_helper(void) { return exact_helper(); }\n",
            )
            index = root / "index"
            subprocess.run(
                [str(BINARY), "index", str(corpus), "-o", str(index)],
                check=True,
                capture_output=True,
                text=True,
            )
            current = (index / "CURRENT").read_text(encoding="utf-8").strip()
            db = index / "generations" / current / "index.sqlite"
            con = sqlite3.connect(db)
            try:
                row = con.execute(
                    "SELECT id FROM symbols ORDER BY id LIMIT 1"
                ).fetchone()
                self.assertIsNotNone(row, "fixture must contain at least one symbol")
                symbol_id = row[0]
                con.execute(
                    "DELETE FROM meta WHERE key='ref_origin_occurrence_keys'"
                )
                con.execute("DROP TABLE ref_origin_occurrence_keys")
                con.commit()
            finally:
                con.close()
            port = free_port()
            server = subprocess.Popen(
                [
                    str(BINARY),
                    "serve",
                    "-i",
                    str(index),
                    "-r",
                    str(corpus),
                    "-p",
                    str(port),
                    "--bind",
                    "127.0.0.1",
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            try:
                deadline = time.time() + 10
                while time.time() < deadline:
                    if server.poll() is not None:
                        self.fail("legacy fixture xref serve exited early")
                    try:
                        with urllib.request.urlopen(
                            f"http://127.0.0.1:{port}/api/v1/health", timeout=1
                        ) as response:
                            if response.status == 200:
                                break
                    except (urllib.error.URLError, OSError):
                        pass
                    time.sleep(0.05)
                else:
                    self.fail("legacy fixture xref serve did not become healthy")
                with urllib.request.urlopen(
                    f"http://127.0.0.1:{port}/api/v1/stats", timeout=10
                ) as response:
                    snapshot = json.load(response)["snapshot_id"]
                query = urllib.parse.urlencode(
                    {
                        "snapshot_id": snapshot,
                        "symbol_id": symbol_id,
                        "origin": "ctx-a",
                        "exact_path": "a.c",
                    }
                )
                url = f"http://127.0.0.1:{port}/api/v1/refs?{query}"
                with self.assertRaises(urllib.error.HTTPError) as caught:
                    urllib.request.urlopen(url, timeout=10)
                error = caught.exception
                try:
                    status = error.code
                    payload = json.loads(error.read())
                finally:
                    error.close()
                self.assertEqual(status, 409, payload)
                validate("error", payload)
                self.assertEqual(payload["code"], "refs_exact_path_unavailable")
                self.assertFalse(payload["retryable"])

                # Context refs item reuses the same typed unavailable code and
                # isolates it from sibling items; validate the closed item
                # error schema against the real HTTP error object.
                context_request = urllib.request.Request(
                    f"http://127.0.0.1:{port}/api/v1/context",
                    data=json.dumps(
                        {
                            "snapshot_id": snapshot,
                            "items": [
                                {
                                    "kind": "file",
                                    "path": "a.c",
                                    "start_line": 0,
                                    "end_line": 1,
                                },
                                {
                                    "kind": "refs",
                                    "symbol_id": symbol_id,
                                    "origin": "ctx-a",
                                    "exact_path": "a.c",
                                },
                                {
                                    "kind": "refs",
                                    "symbol_id": symbol_id,
                                    "origin": "ctx-a",
                                    "limit": 5,
                                },
                                {
                                    "kind": "file",
                                    "path": "a.c",
                                    "start_line": 0,
                                    "end_line": 1,
                                },
                            ],
                        }
                    ).encode("utf-8"),
                    headers={"Content-Type": "application/json"},
                    method="POST",
                )
                with urllib.request.urlopen(context_request, timeout=10) as response:
                    self.assertEqual(response.status, 200)
                    context = json.load(response)
                self.assertTrue(context["complete"], context)
                context_items = context["items"]
                self.assertEqual(len(context_items), 4)
                self.assertTrue(context_items[0]["ok"], context_items[0])
                self.assertFalse(context_items[1]["ok"], context_items[1])
                self.assertNotIn("data", context_items[1])
                VALIDATORS["context_item_error"].validate(
                    context_items[1]["error"]
                )
                self.assertEqual(
                    context_items[1]["error"]["code"],
                    "refs_exact_path_unavailable",
                )
                self.assertEqual(
                    context_items[1]["error"]["error"], payload["error"]
                )
                self.assertFalse(context_items[1]["error"]["retryable"])
                self.assertTrue(context_items[2]["ok"], context_items[2])
                self.assertTrue(context_items[3]["ok"], context_items[3])
            finally:
                server.terminate()
                try:
                    server.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait(timeout=5)

    def test_search_invariants_keep_legal_null_continuation_incomplete(self) -> None:
        status, _headers, payload = self.get("/api/v1/search?q=helper")
        self.assertEqual(status, 200)
        validate("search", payload)

        # Legal incomplete result with no continuation (hard cap / max offset).
        legal = json.loads(json.dumps(payload))
        legal.update(
            next_offset=None,
            complete=False,
            truncated=True,
        )
        VALIDATORS["search"].validate(legal)
        legal_no_truncation = json.loads(json.dumps(payload))
        legal_no_truncation.update(
            next_offset=None,
            complete=False,
            truncated=False,
        )
        VALIDATORS["search"].validate(legal_no_truncation)

        # Legal page continuation with more hits.
        legal_page = json.loads(json.dumps(payload))
        legal_page.update(
            next_offset=5,
            complete=False,
            truncated=False,
        )
        VALIDATORS["search"].validate(legal_page)

        for update in (
            {"complete": True, "truncated": True, "next_offset": None},
            {"complete": True, "truncated": False, "next_offset": 5},
            {"complete": True, "truncated": True, "next_offset": 5},
        ):
            bad = json.loads(json.dumps(payload))
            bad.update(update)
            with self.assertRaises(ValidationError):
                VALIDATORS["search"].validate(bad)


if __name__ == "__main__":
    unittest.main(verbosity=2)
