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


if __name__ == "__main__":
    unittest.main(verbosity=2)
