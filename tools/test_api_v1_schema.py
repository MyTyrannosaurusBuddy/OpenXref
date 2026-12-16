#!/usr/bin/env python3
"""Validate actual HTTP v1 search/file/spans responses against the contract."""

import json
import os
import socket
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


SCHEMAS = {
    "error": load_schema("error.schema.json"),
    "search": load_schema("search-response.schema.json"),
    "file": load_schema("file-response.schema.json"),
    "spans": load_schema("spans-response.schema.json"),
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
        (cls.corpus / "a.h").write_text("int helper(void);\n", encoding="utf-8")
        (cls.corpus / "a.c").write_text(
            '#include "a.h"\n'
            "int helper(void) { return 1; }\n"
            "int caller(void) { return helper() + missing_name; }\n",
            encoding="utf-8",
        )
        # 205 one-hit lines let the tests observe search limit clamping:
        # limit=0 -> effective 1 hit; limit=201 -> effective 200 hits.
        (cls.corpus / "many.c").write_text(
            "".join(f"int m{i}(void) {{ return needle; }}\n" for i in range(205)),
            encoding="utf-8",
        )
        cls.index = root / "index"
        subprocess.run(
            [str(BINARY), "index", str(cls.corpus), "-o", str(cls.index)],
            check=True,
            capture_output=True,
            text=True,
        )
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
    def get(cls, path: str) -> tuple[int, dict, object]:
        url = f"http://127.0.0.1:{cls.port}{path}"
        try:
            with urllib.request.urlopen(url, timeout=10) as response:
                body = response.read()
                headers = dict(response.headers.items())
                status = response.status
        except urllib.error.HTTPError as error:
            body = error.read()
            headers = dict(error.headers.items())
            status = error.code
        content_type = next(
            (value for key, value in headers.items() if key.lower() == "content-type"), ""
        )
        if not content_type.startswith("application/json"):
            raise AssertionError(f"{path}: expected application/json, got {content_type!r}")
        return status, headers, json.loads(body)

    def test_openapi_slice_and_schema_refs(self) -> None:
        spec = yaml.safe_load(OPENAPI.read_text(encoding="utf-8"))
        self.assertTrue(str(spec.get("openapi", "")).startswith("3.1"))
        self.assertEqual(
            set(spec["paths"]), {"/api/v1/search", "/api/v1/file", "/api/v1/xref/spans"}
        )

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
