#!/usr/bin/env python3
"""Validate actual HTTP v1 search/file/spans responses against the contract."""

import copy
import functools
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
from referencing import Registry, Resource
from referencing.jsonschema import DRAFT202012

ROOT = Path(__file__).resolve().parent.parent
SCHEMA_DIR = ROOT / "docs" / "api" / "schemas"
OPENAPI = ROOT / "docs" / "api" / "openapi-v1.yaml"
BINARY = Path(os.environ.get("XREF_BIN", ROOT / "target" / "release" / "xref")).resolve()

HISTORY_FILE_ROUTE = "/api/v1/file/history/pages"
HISTORY_DIRECTORY_ROUTE = "/api/v1/directory/history/pages"
HISTORY_DIR = "src/历史 目标%目录"
HISTORY_FILE = HISTORY_DIR + "/file.c"
HISTORY_RENAMES = {
    "file": "file history is for this literal repo-relative path only; renames are not followed, so earlier commits may exist under a different path",
    "directory": "directory history is for this literal repo-relative directory path only; directory renames are not followed and appear as a same-path deletion plus an addition at the new path",
}
HISTORY_INCOMPLETE_REASONS = [
    "commit_scan_limit_reached",
    "output_byte_limit_reached",
    "shallow_repository",
]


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


ALL_SCHEMAS = {
    path.name: load_schema(path.name)
    for path in sorted(SCHEMA_DIR.glob("*.schema.json"))
}
SCHEMA_REGISTRY = Registry().with_resources(
    [
        (
            schema["$id"],
            Resource.from_contents(schema, default_specification=DRAFT202012),
        )
        for schema in ALL_SCHEMAS.values()
        if "$id" in schema
    ]
)
SCHEMAS = {
    "error": load_schema("error.schema.json"),
    "search": load_schema("search-response.schema.json"),
    "file": load_schema("file-response.schema.json"),
    "file_find": load_schema("file-find-response.schema.json"),
    "spans": load_schema("spans-response.schema.json"),
    "health": load_schema("health-response.schema.json"),
    "context_item_error": load_schema("context-item-error.schema.json"),
    "history_pages": load_schema("history-pages-response.schema.json"),
    "history_pages_entry": load_schema("history-pages-entry.schema.json"),
    "history_pages_query": load_schema("history-pages-query.schema.json"),
}
VALIDATORS = {
    name: Draft202012Validator(schema, registry=SCHEMA_REGISTRY)
    for name, schema in SCHEMAS.items()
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


@functools.lru_cache(maxsize=None)
def openapi_spec() -> dict:
    return yaml.safe_load(OPENAPI.read_text(encoding="utf-8"))


def resolve_local_ref(doc: dict, node: dict) -> dict:
    while isinstance(node, dict) and isinstance(node.get("$ref"), str):
        ref = node["$ref"]
        if not ref.startswith("#/"):
            break
        target = doc
        for part in ref[2:].split("/"):
            target = target[part.replace("~1", "/").replace("~0", "~")]
        node = target
    return node


@functools.lru_cache(maxsize=None)
def openapi_route_error_contract(route: str, status: int) -> tuple[frozenset[str], bool]:
    """Read the documented route/status code enum and retryable const from OpenAPI."""
    spec = openapi_spec()
    op = spec["paths"][f"/api/v1/{route}/history/pages"]["get"]
    response = resolve_local_ref(spec, op["responses"][str(status)])
    schema = response["content"]["application/json"]["schema"]
    for part in schema.get("allOf", []):
        props = part.get("properties", {})
        if "code" in props and "retryable" in props:
            code_spec = props["code"]
            codes = (
                frozenset(code_spec["enum"])
                if "enum" in code_spec
                else frozenset([code_spec["const"]])
            )
            return codes, props["retryable"]["const"]
    raise AssertionError(f"no typed error code contract for {route} {status}: {schema}")


def git_run(root: Path, *args: str, input_bytes: bytes | None = None) -> str:
    command = ["git", *args]
    if input_bytes is None:
        result = subprocess.run(
            command,
            cwd=root,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
    else:
        result = subprocess.run(command, cwd=root, capture_output=True, input=input_bytes)
    if result.returncode != 0:
        stderr = result.stderr
        if isinstance(stderr, bytes):
            stderr = stderr.decode("utf-8", errors="replace")
        raise AssertionError(f"git {args!r} failed in {root}: {stderr}")
    stdout = result.stdout
    if isinstance(stdout, bytes):
        return stdout.decode("utf-8", errors="replace").strip()
    return stdout.strip()


def init_git_repo(root: Path) -> str:
    root.mkdir(parents=True, exist_ok=True)
    git_run(root, "init", "-q")
    git_run(root, "config", "user.email", "schema-pages@example.com")
    git_run(root, "config", "user.name", "Schema Pages Test")
    git_run(root, "config", "core.autocrlf", "false")
    git_run(root, "config", "commit.gpgsign", "false")
    return git_run(root, "symbolic-ref", "--short", "HEAD")


def build_xref_index(corpus: Path, index: Path) -> str:
    result = subprocess.run(
        [str(BINARY), "index", str(corpus), "-o", str(index)],
        capture_output=True,
        text=True,
        timeout=60,
    )
    if result.returncode != 0:
        raise AssertionError(f"xref index failed: {result.stdout}\n{result.stderr}")
    return (index / "CURRENT").read_text(encoding="utf-8").strip()


def fast_import_commits(
    repo: Path, branch: str, commits: list[dict]
) -> dict[int, str]:
    """Build real Git commits quickly through fast-import (returns mark->SHA).

    Each commit dict supports: message, parent (mark), merge (mark), branch,
    files (list of (repo-relative path, text)), and optional timestamp.
    """
    chunks: list[bytes] = []
    for index, commit in enumerate(commits, start=1):
        message = commit["message"]
        if isinstance(message, str):
            message = message.encode("utf-8")
        timestamp = commit.get("timestamp", 1_700_000_000 + index)
        target_branch = commit.get("branch", branch)
        header = (
            f"commit refs/heads/{target_branch}\n"
            f"mark :{index}\n"
            f"author Schema Pages Test <schema-pages@example.com> {timestamp} +0000\n"
            f"committer Schema Pages Test <schema-pages@example.com> {timestamp} +0000\n"
            f"data {len(message)}\n"
        ).encode("utf-8")
        chunks.append(header + message + b"\n")
        if commit.get("parent") is not None:
            chunks.append(f"from :{commit['parent']}\n".encode("utf-8"))
        if commit.get("merge") is not None:
            chunks.append(f"merge :{commit['merge']}\n".encode("utf-8"))
        for rel, content in commit.get("files", []):
            if isinstance(content, str):
                content = content.encode("utf-8")
            chunks.append(
                f"M 100644 inline {rel}\ndata {len(content)}\n".encode("utf-8")
                + content
                + b"\n"
            )
        chunks.append(b"\n")
    marks_file = repo.parent / f"{repo.name}-marks.txt"
    result = subprocess.run(
        ["git", "fast-import", "--quiet", f"--export-marks={marks_file}"],
        cwd=repo,
        input=b"".join(chunks),
        capture_output=True,
    )
    if result.returncode != 0:
        raise AssertionError(
            f"git fast-import failed: {result.stderr.decode('utf-8', errors='replace')}"
        )
    marks = {}
    for line in marks_file.read_text(encoding="utf-8").splitlines():
        if line.startswith(":"):
            raw_mark, sha = line.split(" ", 1)
            marks[int(raw_mark[1:])] = sha.strip()
    marks_file.unlink(missing_ok=True)
    git_run(repo, "checkout", "-f", branch)
    return marks


def query_encode(raw: str) -> str:
    return urllib.parse.quote(raw, safe="")


def history_initial_uri(
    route: str, snapshot: str, path: str, page_size: int | str | None = None
) -> str:
    base = f"/api/v1/{route}/history/pages"
    query = f"snapshot_id={query_encode(snapshot)}&path={query_encode(path)}"
    if page_size is not None:
        query += f"&page_size={page_size}"
    return base + "?" + query


def history_token_uri(route: str, token: str) -> str:
    return f"/api/v1/{route}/history/pages?page_token={query_encode(token)}"


def http_raw(
    port: int, method: str, target: str, timeout: float = 20.0
) -> tuple[int, dict[str, str], bytes]:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        connection.request(method, target)
        response = connection.getresponse()
        headers = {key.lower(): value for key, value in response.getheaders()}
        body = response.read()
        return response.status, headers, body
    finally:
        connection.close()


class XrefServe:
    def __init__(self, index: Path, root: Path, flags: tuple[str, ...] = ()):
        self.port = free_port()
        self.proc = subprocess.Popen(
            [
                str(BINARY),
                "serve",
                "-i",
                str(index),
                "-r",
                str(root),
                "-p",
                str(self.port),
                "--bind",
                "127.0.0.1",
                *flags,
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        deadline = time.time() + 20
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise AssertionError(f"xref serve exited early with {self.proc.returncode}")
            try:
                status, _headers, _body = http_raw(self.port, "GET", "/api/v1/health")
                if status == 200:
                    return
            except OSError:
                pass
            time.sleep(0.05)
        self.close()
        raise AssertionError("xref serve did not become healthy")

    def close(self) -> None:
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)

    def __enter__(self) -> "XrefServe":
        return self

    def __exit__(self, *_exc: object) -> None:
        self.close()

    def raw(
        self, method: str, target: str, timeout: float = 20.0
    ) -> tuple[int, dict[str, str], bytes]:
        return http_raw(self.port, method, target, timeout=timeout)

    def get(
        self, target: str, timeout: float = 20.0
    ) -> tuple[int, dict[str, str], object]:
        status, headers, body = http_raw(self.port, "GET", target, timeout=timeout)
        return status, headers, json.loads(body) if body else None

    def snapshot_id(self) -> str:
        status, _headers, body = http_raw(self.port, "GET", "/api/v1/stats")
        assert status == 200, (status, body[:200])
        return json.loads(body)["snapshot_id"]


def write_repo_file(root: Path, rel: str, text: str) -> None:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(text.encode("utf-8"))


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
                "/api/v1/file/history/pages",
                "/api/v1/directory/history/pages",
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


class HistoryPagesContractTest(unittest.TestCase):
    def test_openapi_history_pages_contract_query_oneof_and_route_errors(self) -> None:
        spec = openapi_spec()
        expected_paths = {
            "/api/v1/search",
            "/api/v1/file",
            "/api/v1/file/find",
            "/api/v1/xref/spans",
            "/api/v1/file/history/pages",
            "/api/v1/directory/history/pages",
        }
        self.assertEqual(set(spec["paths"]), expected_paths)

        response_schema = SCHEMAS["history_pages"]
        entry_schema = SCHEMAS["history_pages_entry"]
        query_schema = SCHEMAS["history_pages_query"]
        expected_fields = {
            "snapshot_id",
            "recorded_commit",
            "path",
            "page_size",
            "max_commits_scanned",
            "max_output_bytes",
            "entries",
            "commits_scanned",
            "output_bytes",
            "has_next",
            "range_exhausted",
            "complete",
            "truncated",
            "shallow",
            "renames_followed",
            "rename_boundary_note",
            "incomplete_reasons",
            "next_page_token",
        }
        self.assertEqual(set(response_schema["properties"]), expected_fields)
        self.assertEqual(set(response_schema["required"]), expected_fields)
        self.assertFalse(response_schema["additionalProperties"])
        self.assertEqual(response_schema["properties"]["page_size"]["minimum"], 1)
        self.assertEqual(response_schema["properties"]["page_size"]["maximum"], 100)
        oid_pattern = r"^(?:[0-9a-f]{40}|[0-9a-f]{64})(?![\s\S])"
        self.assertEqual(response_schema["properties"]["recorded_commit"]["pattern"], oid_pattern)
        self.assertEqual(response_schema["properties"]["max_commits_scanned"]["maximum"], 256)
        self.assertEqual(response_schema["properties"]["max_output_bytes"]["maximum"], 262144)
        self.assertEqual(response_schema["properties"]["commits_scanned"]["maximum"], 256)
        self.assertEqual(response_schema["properties"]["output_bytes"]["maximum"], 262144)
        self.assertEqual(response_schema["properties"]["max_commits_scanned"]["minimum"], 1)
        self.assertEqual(response_schema["properties"]["max_output_bytes"]["minimum"], 1)
        self.assertEqual(response_schema["properties"]["renames_followed"]["const"], False)
        self.assertEqual(
            response_schema["properties"]["next_page_token"]["type"], ["string", "null"]
        )

        expected_entry_fields = {
            "commit",
            "parents",
            "author_name",
            "author_email",
            "author_time",
            "committer_time",
            "subject",
        }
        self.assertEqual(set(entry_schema["properties"]), expected_entry_fields)
        self.assertEqual(set(entry_schema["required"]), expected_entry_fields)
        self.assertFalse(entry_schema["additionalProperties"])
        self.assertEqual(entry_schema["properties"]["commit"]["pattern"], oid_pattern)
        self.assertEqual(
            entry_schema["properties"]["parents"]["items"]["pattern"], oid_pattern
        )
        # Pure schema control: 40/64 lowercase hex pass, but an actual trailing
        # LF must not slip past the `$` pre-newline match in Python's regex.
        oid_validator = Draft202012Validator({"type": "string", "pattern": oid_pattern})
        for length in (40, 64):
            oid_validator.validate("a" * length)
            with self.assertRaises(ValidationError, msg=f"{length} hex + LF"):
                oid_validator.validate("a" * length + "\n")
        self.assertEqual(entry_schema["properties"]["author_time"]["type"], "integer")
        self.assertEqual(entry_schema["properties"]["committer_time"]["type"], "integer")
        self.assertNotIn("minimum", entry_schema["properties"]["author_time"])
        self.assertNotIn("minimum", entry_schema["properties"]["committer_time"])

        # Entry ref in the shared response resolves to the closed entry schema.
        entry_ref = response_schema["properties"]["entries"]["items"]["$ref"]
        target = (SCHEMA_DIR / "history-pages-response.schema.json").parent / entry_ref
        self.assertEqual(target.resolve(), (SCHEMA_DIR / "history-pages-entry.schema.json").resolve())
        self.assertEqual(json.loads(target.read_text(encoding="utf-8")), entry_schema)

        # Query schema is an explicit closed oneOf initial XOR continuation.
        self.assertEqual(len(query_schema["oneOf"]), 2)
        initial = query_schema["$defs"]["initialRequest"]
        continuation = query_schema["$defs"]["continuationRequest"]
        self.assertFalse(initial["additionalProperties"])
        self.assertFalse(continuation["additionalProperties"])
        self.assertEqual(set(initial["required"]), {"snapshot_id", "path"})
        self.assertEqual(initial["properties"]["page_size"]["minimum"], 1)
        self.assertEqual(initial["properties"]["page_size"]["maximum"], 100)
        self.assertEqual(initial["properties"]["page_size"]["default"], 20)
        self.assertEqual(set(continuation["required"]), {"page_token"})
        query_validator = VALIDATORS["history_pages_query"]
        query_validator.validate({"snapshot_id": "gen-sample", "path": "src/a.c"})
        query_validator.validate(
            {"snapshot_id": "gen-sample", "path": HISTORY_FILE, "page_size": 100}
        )
        query_validator.validate({"page_token": "example-token-not-live"})
        # JSON Schema maxLength counts code points, not UTF-8 bytes: a 2000-CJK
        # path passes maxLength yet the server rejects its 6000-byte length.
        query_validator.validate({"snapshot_id": "gen-sample", "path": "目" * 2000})
        for bad_query in (
            {},
            {"snapshot_id": "gen-sample"},
            {"path": "src/a.c"},
            {"snapshot_id": "", "path": "src/a.c"},
            {"snapshot_id": " \t", "path": "src/a.c"},
            {"snapshot_id": "gen", "path": ""},
            {"snapshot_id": "gen", "path": "/abs"},
            {"snapshot_id": "gen", "path": "a//b"},
            {"snapshot_id": "gen", "path": "a/./b"},
            {"snapshot_id": "gen", "path": "a/../b"},
            {"snapshot_id": "gen", "path": "a\\b"},
            {"snapshot_id": "gen", "path": "a\x00b"},
            {"snapshot_id": "gen", "path": "a" * 4097},
            {"snapshot_id": "gen", "path": "src/a.c", "page_size": 0},
            {"snapshot_id": "gen", "path": "src/a.c", "page_size": 101},
            {"snapshot_id": "gen", "path": "src/a.c", "page_size": 1.5},
            {"snapshot_id": "gen", "path": "src/a.c", "page_size": "20"},
            {"snapshot_id": "gen", "path": "src/a.c", "page_size": True},
            {"page_token": ""},
            {"page_token": "x", "snapshot_id": "gen", "path": "src/a.c"},
            {"page_token": "x", "path": "src/a.c"},
            {"page_token": "x", "page_size": 20},
            {"snapshot_id": "gen", "path": "src/a.c", "extra": 1},
            {"page_token": "example-token-not-live", "extra": 1},
        ):
            with self.assertRaises(ValidationError, msg=repr(bad_query)):
                query_validator.validate(bad_query)

        for route, code_unavailable in (
            ("file", "file_history_pages_unavailable"),
            ("directory", "directory_history_pages_unavailable"),
        ):
            path_item = spec["paths"][f"/api/v1/{route}/history/pages"]
            get_op = path_item["get"]
            head_op = path_item["head"]
            self.assertEqual(
                {p["name"] for p in get_op["parameters"]},
                {"snapshot_id", "path", "page_size", "page_token"},
            )
            for parameter in get_op["parameters"]:
                self.assertIs(parameter["required"], False)
            page_size = next(
                p for p in get_op["parameters"] if p["name"] == "page_size"
            )
            self.assertEqual(page_size["schema"]["minimum"], 1)
            self.assertEqual(page_size["schema"]["maximum"], 100)
            self.assertEqual(page_size["schema"]["default"], 20)
            self.assertEqual(
                get_op["x-query-schema"]["$ref"], "./schemas/history-pages-query.schema.json"
            )
            self.assertEqual(
                spec["components"]["schemas"]["HistoryPagesQuery"]["$ref"],
                "./schemas/history-pages-query.schema.json",
            )

            self.assertEqual(
                set(get_op["responses"]),
                {"200", "400", "404", "409", "410", "429", "500", "503"},
            )
            self.assertNotIn("413", get_op["responses"])
            response_component = get_op["responses"]["200"]["content"]["application/json"]["schema"]
            route_schema = resolve_local_ref(
                spec, {"$ref": response_component["$ref"]}
            )
            self.assertIn(
                {"$ref": "./schemas/history-pages-response.schema.json"},
                route_schema["allOf"],
            )
            route_override = next(
                part for part in route_schema["allOf"] if "properties" in part
            )
            self.assertEqual(
                route_override["properties"]["rename_boundary_note"]["const"],
                HISTORY_RENAMES[route],
            )
            self.assertEqual(
                route_schema["allOf"][0]["$ref"], "./schemas/history-pages-response.schema.json"
            )

            self.assertEqual(
                openapi_route_error_contract(route, 400),
                (frozenset({"bad_request", "invalid_page_token"}), False),
            )
            self.assertEqual(
                openapi_route_error_contract(route, 404),
                (frozenset({"not_found"}), False),
            )
            self.assertEqual(
                openapi_route_error_contract(route, 409),
                (
                    frozenset(
                        {
                            "snapshot_mismatch",
                            f"{route}_history_pages_unavailable",
                            f"{route}_history_page_mismatch",
                            f"{route}_history_page_conflict",
                            "snapshot_revision_unavailable",
                            "history_repository_unavailable",
                            "history_repository_unsupported",
                            "history_object_missing",
                        }
                    ),
                    False,
                ),
            )
            self.assertEqual(
                openapi_route_error_contract(route, 410),
                (frozenset({f"{route}_history_page_unavailable"}), False),
            )
            self.assertEqual(
                openapi_route_error_contract(route, 429),
                (frozenset({f"{route}_history_pages_capacity_reached"}), False),
            )
            self.assertEqual(
                openapi_route_error_contract(route, 500),
                (frozenset({"history_git_unsupported", "internal"}), False),
            )
            self.assertEqual(
                openapi_route_error_contract(route, 503),
                (frozenset({"busy"}), True),
            )
            unavailable_response = resolve_local_ref(
                spec, get_op["responses"]["409"]
            )
            self.assertIn(code_unavailable, unavailable_response["description"])
            internal_codes, _internal_retryable = openapi_route_error_contract(
                route, 500
            )
            self.assertNotIn("busy", internal_codes)
            self.assertIn("Retry-After", spec["components"]["responses"]["HistoryPagesServiceUnavailable"]["headers"])

            self.assertEqual(set(head_op["responses"]), {"405"})
            head_405 = resolve_local_ref(spec, head_op["responses"]["405"])
            self.assertNotIn("content", head_405)
            self.assertEqual(
                head_405["headers"]["Allow"]["schema"]["const"], "GET"
            )
            self.assertIn("not a typed JSON error envelope", head_405["description"])

        # Public contract samples must use fictitious unusable tokens only.
        public_files = [
            OPENAPI,
            ROOT / "docs" / "api" / "schema-contract.md",
            ROOT / "docs" / "api-v1.md",
            *SCHEMA_DIR.glob("*.schema.json"),
        ]
        for path in public_files:
            text = path.read_text(encoding="utf-8")
            self.assertNotRegex(text, r"(?:fhp1|dhp1):[0-9a-f]{32}")
        self.assertIn("example-token-not-live", (SCHEMA_DIR / "history-pages-query.schema.json").read_text(encoding="utf-8"))

    def test_history_pages_route_error_schema_negative_controls(self) -> None:
        for route in ("file", "directory"):
            for status in (400, 404, 409, 410, 429, 500, 503):
                codes, retryable = openapi_route_error_contract(route, status)
                for code in codes:
                    # Every documented route/status code must exist unchanged in
                    # the generic closed error schema with the documented retryable.
                    VALIDATORS["error"].validate(
                        {"error": "sample", "code": code, "retryable": retryable}
                    )
            codes, retryable = openapi_route_error_contract(route, 409)
            self.assertIn("snapshot_mismatch", codes)
            contract_error = {
                "error": "x",
                "code": "snapshot_mismatch",
                "retryable": retryable,
            }
            VALIDATORS["error"].validate(contract_error)
            unknown = {
                "error": "x",
                "code": "made_up_history_code",
                "retryable": False,
            }
            with self.assertRaises(ValidationError):
                VALIDATORS["error"].validate(unknown)
            self.assertNotIn("made_up_history_code", codes)
            busy_error = {"error": "queue timeout", "code": "busy", "retryable": True}
            VALIDATORS["error"].validate(busy_error)
            self.assertEqual(
                openapi_route_error_contract(route, 503),
                (frozenset({"busy"}), True),
            )
            with self.assertRaises(ValidationError):
                VALIDATORS["error"].validate(
                    {"error": "wrong retryable", "code": "busy", "retryable": False}
                )


@unittest.skipUnless(BINARY.exists(), f"missing xref binary: {BINARY}")
class HistoryPagesHttpSchemaTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.tmp = tempfile.TemporaryDirectory()
        root = Path(cls.tmp.name)
        cls.repo = root / "repo"
        cls.index = root / "index"
        branch = init_git_repo(cls.repo)
        # Small real Git A/B/merge fixture: side commit S and merge M are in
        # file rev-list/diff-tree history, while first-parent directory history
        # keeps only mainline directory changes (merge tree equals first parent).
        # Both routes have exactly three entries so page_size 1/2/100/default
        # exercise multi/single pages quickly.
        marks = fast_import_commits(
            cls.repo,
            branch,
            [
                {
                    "message": "A add target",
                    "files": [(HISTORY_FILE, "v0\n")],
                },
                {
                    "message": "B other only",
                    "parent": 1,
                    "files": [("other.txt", "b\n")],
                },
                {
                    "message": "D1 add dir-only extra1",
                    "parent": 2,
                    "files": [(HISTORY_DIR + "/extra1.txt", "extra1\n")],
                },
                {
                    "message": "D2 add dir-only extra2",
                    "parent": 3,
                    "files": [(HISTORY_DIR + "/extra2.txt", "extra2\n")],
                },
                {
                    "message": "S side edit target file",
                    "branch": "side",
                    "parent": 1,
                    "files": [(HISTORY_FILE, "side\n")],
                },
                {
                    "message": "M merge side ours",
                    "parent": 4,
                    "merge": 5,
                },
            ],
        )
        cls.a_commit = marks[1]
        cls.head = marks[6]
        assert git_run(cls.repo, "show", "-s", "--format=%P", "HEAD").count(" ") == 1
        assert git_run(cls.repo, "status", "--porcelain") == ""
        cls.snapshot = build_xref_index(cls.repo, cls.index)

    @classmethod
    def tearDownClass(cls) -> None:
        cls.tmp.cleanup()

    def assert_history_page(
        self,
        route: str,
        payload: dict,
        snapshot: str,
        path: str,
        page_size: int | None = None,
    ) -> None:
        validate("history_pages", payload)
        self.assertEqual(
            set(payload),
            {
                "snapshot_id",
                "recorded_commit",
                "path",
                "page_size",
                "max_commits_scanned",
                "max_output_bytes",
                "entries",
                "commits_scanned",
                "output_bytes",
                "has_next",
                "range_exhausted",
                "complete",
                "truncated",
                "shallow",
                "renames_followed",
                "rename_boundary_note",
                "incomplete_reasons",
                "next_page_token",
            },
        )
        self.assertEqual(payload["snapshot_id"], snapshot)
        self.assertEqual(payload["path"], path)
        self.assertIs(payload["renames_followed"], False)
        self.assertEqual(payload["rename_boundary_note"], HISTORY_RENAMES[route])
        self.assertEqual(payload["max_commits_scanned"], 256)
        self.assertEqual(payload["max_output_bytes"], 262144)
        if page_size is not None:
            self.assertEqual(payload["page_size"], page_size)
        self.assertIsInstance(payload["entries"], list)
        for entry in payload["entries"]:
            self.assertEqual(
                set(entry),
                {
                    "commit",
                    "parents",
                    "author_name",
                    "author_email",
                    "author_time",
                    "committer_time",
                    "subject",
                },
            )
            self.assertIsInstance(entry["commit"], str)
            self.assertIsInstance(entry["parents"], list)
            self.assertIs(type(entry["author_time"]), int)
            self.assertIs(type(entry["committer_time"]), int)
            self.assertIsInstance(entry["subject"], str)
        if payload["has_next"]:
            self.assertIsInstance(payload["next_page_token"], str)
            self.assertGreater(len(payload["next_page_token"]), 0)
        else:
            self.assertIsNone(payload["next_page_token"])
        self.assertLessEqual(payload["commits_scanned"], payload["max_commits_scanned"])
        self.assertLessEqual(payload["output_bytes"], payload["max_output_bytes"])
        self.assertLessEqual(len(payload["entries"]), payload["page_size"])

    def assert_history_error(
        self, route: str, status: int, payload: object, code: str
    ) -> None:
        self.assertIsInstance(payload, dict)
        validate("error", payload)
        codes, retryable = openapi_route_error_contract(route, status)
        self.assertIn(code, codes)
        self.assertEqual(payload["code"], code)
        self.assertIs(payload["retryable"], retryable)
        self.assertNotIn("entries", payload)
        self.assertNotIn("complete", payload)

    def fetch_history_pages(
        self,
        server: XrefServe,
        route: str,
        snapshot: str,
        path: str,
        page_size: int | None = None,
        timeout: float = 20.0,
    ) -> list[dict]:
        pages: list[dict] = []
        token: str | None = None
        seen_tokens: set[str] = set()
        for _ in range(200):
            uri = (
                history_initial_uri(route, snapshot, path, page_size)
                if token is None
                else history_token_uri(route, token)
            )
            status, _headers, payload = server.get(uri, timeout=timeout)
            self.assertEqual(status, 200, payload)
            self.assert_history_page(route, payload, snapshot, path, page_size)
            pages.append(payload)
            if payload["next_page_token"] is None:
                return pages
            next_token = payload["next_page_token"]
            self.assertNotIn(next_token, seen_tokens)
            seen_tokens.add(next_token)
            token = next_token
        self.fail("pagination did not terminate")

    def test_history_pages_real_git_single_multi_default_and_semantics(self) -> None:
        flags = ("--file-history-pages", "--directory-history-pages")
        with XrefServe(self.index, self.repo, flags) as server:
            snapshot = server.snapshot_id()
            self.assertEqual(snapshot, self.snapshot)
            status, _headers, caps = server.get("/api/v1/capabilities")
            self.assertEqual(status, 200, caps)
            self.assertIs(caps["features"]["file_history_pages"], True)
            self.assertIs(caps["features"]["directory_history_pages"], True)
            self.assertIn(HISTORY_FILE_ROUTE, caps["endpoints"])
            self.assertIn(HISTORY_DIRECTORY_ROUTE, caps["endpoints"])
            self.assertEqual(caps["limits"]["history_pages_page_size_default"], 20)
            self.assertEqual(caps["limits"]["history_pages_page_size_max"], 100)
            self.assertEqual(caps["limits"]["history_pages_commit_scan_limit"], 256)
            self.assertEqual(caps["limits"]["history_pages_output_bytes_limit"], 262144)
            self.assertEqual(caps["limits"]["directory_history_pages_page_size_default"], 20)
            self.assertEqual(caps["limits"]["directory_history_pages_page_size_max"], 100)
            self.assertEqual(caps["limits"]["directory_history_pages_commit_scan_limit"], 256)
            self.assertEqual(caps["limits"]["directory_history_pages_output_bytes_limit"], 262144)

            for route, path in (("file", HISTORY_FILE), ("directory", HISTORY_DIR)):
                status, _headers, single = server.get(
                    history_initial_uri(route, snapshot, path, 100)
                )
                self.assertEqual(status, 200, single)
                self.assert_history_page(route, single, snapshot, path, 100)
                self.assertEqual(single["recorded_commit"], self.head)
                self.assertTrue(single["complete"])
                self.assertTrue(single["range_exhausted"])
                self.assertFalse(single["truncated"])
                self.assertFalse(single["shallow"])
                self.assertFalse(single["has_next"])
                self.assertIsNone(single["next_page_token"])
                self.assertEqual(single["incomplete_reasons"], [])
                self.assertEqual(len(single["entries"]), 3)
                subjects = [entry["subject"] for entry in single["entries"]]
                if route == "file":
                    self.assertIn("S side edit target file", subjects)
                    self.assertIn("M merge side ours", subjects)
                    merge_entries = [
                        entry for entry in single["entries"] if entry["subject"] == "M merge side ours"
                    ]
                    self.assertEqual(len(merge_entries[0]["parents"]), 2)
                else:
                    self.assertNotIn("S side edit target file", subjects)

                for page_size in (2, 1):
                    pages = self.fetch_history_pages(
                        server, route, snapshot, path, page_size
                    )
                    self.assertGreater(len(pages), 1)
                    self.assertGreater(len(pages[0]["entries"]), 0)
                    self.assertTrue(any(page["has_next"] for page in pages))
                    flat_entries = [
                        entry for page in pages for entry in page["entries"]
                    ]
                    self.assertEqual(flat_entries, single["entries"])
                    self.assertEqual(
                        pages[-1]["complete"], True, f"{route} page_size={page_size}"
                    )
                    self.assertIsNone(pages[-1]["next_page_token"])

                # Omitted page_size uses the server default 20 (single page
                # here; the many-commit fixture below covers default multi-page).
                status, _headers, default_page = server.get(
                    history_initial_uri(route, snapshot, path)
                )
                self.assertEqual(status, 200, default_page)
                self.assert_history_page(route, default_page, snapshot, path, 20)
                self.assertTrue(default_page["complete"])
                self.assertFalse(default_page["has_next"])
                self.assertIsNone(default_page["next_page_token"])
                self.assertEqual(default_page["entries"], single["entries"])

                # Real tokens must never appear in public docs/schemas.
                real_token = next(
                    page["next_page_token"]
                    for page in pages
                    if page["next_page_token"] is not None
                )
                for public in (
                    OPENAPI,
                    ROOT / "docs" / "api" / "schema-contract.md",
                    *SCHEMA_DIR.glob("*.schema.json"),
                ):
                    self.assertNotIn(
                        real_token, public.read_text(encoding="utf-8")
                    )

    def test_history_pages_http_query_edges_errors_and_tokens(self) -> None:
        flags = ("--file-history-pages", "--directory-history-pages")
        with XrefServe(self.index, self.repo, flags) as server:
            snapshot = server.snapshot_id()
            paths = {"file": HISTORY_FILE, "directory": HISTORY_DIR}
            first_tokens: dict[str, str] = {}
            for route in ("file", "directory"):
                path = paths[route]
                status, _headers, page1 = server.get(
                    history_initial_uri(route, snapshot, path, 1)
                )
                self.assertEqual(status, 200, page1)
                self.assert_history_page(route, page1, snapshot, path, 1)
                token = page1["next_page_token"]
                self.assertIsInstance(token, str)
                first_tokens[route] = token

            for route in ("file", "directory"):
                path = paths[route]
                token1 = first_tokens[route]
                # Mixed/duplicate/unknown shapes and malformed encoding/key/
                # value errors are all typed 400 bad_request.
                bad_uris = [
                    history_initial_uri(route, snapshot, path, 1)
                    + f"&page_token={query_encode(token1)}",
                    history_token_uri(route, token1)
                    + f"&snapshot_id={query_encode(snapshot)}",
                    history_token_uri(route, token1) + f"&path={query_encode(path)}",
                    history_token_uri(route, token1) + "&page_size=1",
                    history_token_uri(route, token1) + "&limit=1",
                    f"/api/v1/{route}/history/pages?page_token=x&page_token=y",
                    history_initial_uri(route, snapshot, path)
                    + "&page_size=1&page_size=2",
                    history_initial_uri(route, snapshot, path)
                    + f"&path={query_encode('other.txt')}",
                    history_initial_uri(route, snapshot, path)
                    + "&%70age_size=1&page_size=2",
                    history_initial_uri(route, snapshot, path) + "&%6cimit=1",
                    history_initial_uri(route, snapshot, path) + "&cursor=abc",
                    history_initial_uri(route, snapshot, path)
                    + "&max_commits_scanned=1",
                    history_initial_uri(route, snapshot, path)
                    + "&max_output_bytes=1",
                    history_initial_uri(route, snapshot, path) + "&root=%2Ftmp",
                    history_initial_uri(route, snapshot, path) + "&commit=HEAD",
                    history_initial_uri(route, snapshot, path) + "&revision=HEAD",
                    history_initial_uri(route, snapshot, path) + "&path=%ZZ",
                    history_initial_uri(route, snapshot, path) + "&path=%FF",
                    f"/api/v1/{route}/history/pages?snapshot_id={snapshot}"
                    f"&path={query_encode(path)}&bad=%ZZ",
                    f"/api/v1/{route}/history/pages?snapshot_id={snapshot}"
                    f"&path={query_encode(path)}&%ZZ=1",
                    f"/api/v1/{route}/history/pages",
                    f"/api/v1/{route}/history/pages?path={query_encode(path)}",
                    f"/api/v1/{route}/history/pages?snapshot_id={snapshot}",
                    f"/api/v1/{route}/history/pages?snapshot_id=%20%09"
                    f"&path={query_encode(path)}",
                    f"/api/v1/{route}/history/pages?snapshot_id={snapshot}&path=",
                ]
                for uri in bad_uris:
                    status, _headers, payload = server.get(uri)
                    self.assertEqual(status, 400, (route, uri[:100], payload))
                    self.assert_history_error(route, 400, payload, "bad_request")

                # Invalid page_size values are strict 400 bad_request, no clamp.
                for bad_size in ("0", "101", "abc", "-1", "%2B1", "1.0", "", "2%20"):
                    uri = (
                        history_initial_uri(route, snapshot, path)
                        + f"&page_size={bad_size}"
                    )
                    status, _headers, payload = server.get(uri)
                    self.assertEqual(status, 400, (route, bad_size, payload))
                    self.assert_history_error(route, 400, payload, "bad_request")

                # Raw pin and path validation/priority.
                for wrapped in (
                    f" {snapshot}",
                    f"{snapshot} ",
                    f"\t{snapshot}\t",
                    self.a_commit,
                ):
                    uri = history_initial_uri(route, wrapped, path, 1)
                    status, _headers, payload = server.get(uri)
                    self.assertEqual(status, 409, (route, wrapped, payload))
                    self.assert_history_error(route, 409, payload, "snapshot_mismatch")
                for bad_path in (
                    "../escape",
                    "/abs",
                    "src//double",
                    "src/./dot",
                    "src/../up",
                    "src\\backslash",
                    ".",
                ):
                    status, _headers, payload = server.get(
                        history_initial_uri(route, snapshot, bad_path, 1)
                    )
                    self.assertEqual(status, 400, (route, bad_path, payload))
                    self.assert_history_error(route, 400, payload, "bad_request")
                with self.assertRaises(ValidationError):
                    VALIDATORS["history_pages_query"].validate(
                        {"snapshot_id": snapshot, "path": "a" * 4097}
                    )
                # 2000 code points pass maxLength but 6000 UTF-8 bytes exceed
                # the server byte limit: real HTTP still returns 400.
                VALIDATORS["history_pages_query"].validate(
                    {"snapshot_id": snapshot, "path": "目" * 2000}
                )
                for bad_path in ("a" * 4097, "目" * 2000):
                    status, _headers, payload = server.get(
                        history_initial_uri(route, snapshot, bad_path, 1)
                    )
                    self.assertEqual(status, 400, (route, len(bad_path), payload))
                    self.assert_history_error(route, 400, payload, "bad_request")
                status, _headers, payload = server.get(
                    history_initial_uri(route, "wrong-pin", "src/missing-path", 1)
                )
                self.assertEqual(status, 409, payload)
                self.assert_history_error(route, 409, payload, "snapshot_mismatch")
                status, _headers, payload = server.get(
                    history_initial_uri(route, snapshot, "src/missing-path", 1)
                )
                self.assertEqual(status, 404, payload)
                self.assert_history_error(route, 404, payload, "not_found")

                # Continuation token syntax/encoding errors (never consume).
                for bad_token_uri in (
                    f"/api/v1/{route}/history/pages?page_token=",
                    f"/api/v1/{route}/history/pages?page_token",
                    f"/api/v1/{route}/history/pages?page_token=%20%20%20",
                    history_token_uri(route, "not-a-token"),
                    history_token_uri(route, f"{route[0]}hp1:bad:1:0000"),
                    history_token_uri(route, "x" * 4097),
                    f"/api/v1/{route}/history/pages?page_token="
                    + query_encode(" " + token1),
                    history_token_uri(route, token1 + " "),
                    # passing an already percent-encoded token encodes its '%'
                    # again: double encoding is invalid_page_token.
                    history_token_uri(route, urllib.parse.quote(token1, safe="")),
                    history_token_uri(route, token1 + "\n"),
                ):
                    status, _headers, payload = server.get(bad_token_uri)
                    self.assertEqual(status, 400, (route, bad_token_uri[:80], payload))
                    self.assert_history_error(route, 400, payload, "invalid_page_token")

            # Directory route also rejects a file path as non-tree 404.
            status, _headers, payload = server.get(
                history_initial_uri("directory", snapshot, HISTORY_FILE, 1)
            )
            self.assertEqual(status, 404, payload)
            self.assert_history_error("directory", 404, payload, "not_found")

            # Good page_size encodings decode once: leading zero (file route)
            # and percent-encoded digit (directory route).
            for route, good_size, expected in (
                ("file", "020", 20),
                ("directory", "%32", 2),
            ):
                path = paths[route]
                status, _headers, payload = server.get(
                    history_initial_uri(route, snapshot, path)
                    + f"&page_size={good_size}"
                )
                self.assertEqual(status, 200, (route, good_size, payload))
                self.assert_history_page(route, payload, snapshot, path, expected)

            # Cross-type token is 409 mismatch without consuming; original token
            # still advances, then replay of consumed non-terminal token is 409
            # conflict. The new token2 stays active for encoding/terminal checks.
            page2_tokens: dict[str, str] = {}
            for route in ("file", "directory"):
                path = paths[route]
                other = "directory" if route == "file" else "file"
                status, _headers, payload = server.get(
                    history_token_uri(route, first_tokens[other])
                )
                self.assertEqual(status, 409, payload)
                self.assert_history_error(
                    route, 409, payload, f"{route}_history_page_mismatch"
                )
                status, _headers, page2 = server.get(
                    history_token_uri(route, first_tokens[route])
                )
                self.assertEqual(status, 200, page2)
                self.assert_history_page(route, page2, snapshot, path, 1)
                token2 = page2["next_page_token"]
                self.assertIsInstance(token2, str)
                page2_tokens[route] = token2
                status, _headers, payload = server.get(
                    history_token_uri(route, first_tokens[route])
                )
                self.assertEqual(status, 409, payload)
                self.assert_history_error(
                    route, 409, payload, f"{route}_history_page_conflict"
                )

            # Continue each active page2 token: unknown sid 410, altered MAC
            # 409, percent-encoded key + colons decode once to the terminal page,
            # terminal replay 410, then explicit fresh first page recovers.
            for route in ("file", "directory"):
                path = paths[route]
                token2 = page2_tokens[route]
                parts = token2.split(":")
                self.assertEqual(len(parts), 4)
                unknown_token = ":".join([parts[0], "0" * 32, parts[2], parts[3]])
                status, _headers, payload = server.get(
                    history_token_uri(route, unknown_token)
                )
                self.assertEqual(status, 410, payload)
                self.assert_history_error(
                    route, 410, payload, f"{route}_history_page_unavailable"
                )
                alt_mac = parts[3][:-1] + ("1" if parts[3][-1] == "0" else "0")
                alt_token = ":".join([parts[0], parts[1], parts[2], alt_mac])
                status, _headers, payload = server.get(
                    history_token_uri(route, alt_token)
                )
                self.assertEqual(status, 409, payload)
                self.assert_history_error(
                    route, 409, payload, f"{route}_history_page_mismatch"
                )
                encoded_colons = token2.replace(":", "%3A")
                status, _headers, page3 = server.get(
                    f"/api/v1/{route}/history/pages?%70age_token={encoded_colons}"
                )
                self.assertEqual(status, 200, page3)
                self.assert_history_page(route, page3, snapshot, path, 1)
                self.assertIsNone(page3["next_page_token"])
                self.assertTrue(page3["complete"])
                status, _headers, payload = server.get(history_token_uri(route, token2))
                self.assertEqual(status, 410, payload)
                self.assert_history_error(
                    route, 410, payload, f"{route}_history_page_unavailable"
                )
                status, _headers, recovered = server.get(
                    history_initial_uri(route, snapshot, path, 100)
                )
                self.assertEqual(status, 200, recovered)
                self.assert_history_page(route, recovered, snapshot, path, 100)
                self.assertTrue(recovered["complete"])

    def test_history_pages_head_405_zero_side_effects_and_default_disabled(self) -> None:
        flags = ("--file-history-pages", "--directory-history-pages")
        with XrefServe(self.index, self.repo, flags) as server:
            snapshot = server.snapshot_id()
            for route, path in (("file", HISTORY_FILE), ("directory", HISTORY_DIR)):
                initial_uri = history_initial_uri(route, snapshot, path, 1)
                # HEAD on initial/no-query/malformed positions is always 405
                # Allow GET with empty non-JSON body and zero side effects.
                for target in (
                    initial_uri,
                    history_initial_uri(route, snapshot, path) + "&bad=%ZZ",
                    f"/api/v1/{route}/history/pages",
                ):
                    status, headers, body = server.raw("HEAD", target)
                    self.assertEqual(status, 405, (route, target, headers, body[:80]))
                    self.assertEqual(headers.get("allow"), "GET")
                    self.assertEqual(body, b"")
                    self.assertNotIn("application/json", headers.get("content-type", ""))
                # HEAD initial did not create/consume a page session: the next
                # GET first page still works fresh.
                status, _headers, page1 = server.get(initial_uri)
                self.assertEqual(status, 200, page1)
                self.assert_history_page(route, page1, snapshot, path, 1)
                token = page1["next_page_token"]
                self.assertIsInstance(token, str)
                # HEAD at active-token position: 405 Allow GET, zero body and
                # does not consume the token.
                status, headers, body = server.raw(
                    "HEAD", history_token_uri(route, token)
                )
                self.assertEqual(status, 405, (route, headers, body[:80]))
                self.assertEqual(headers.get("allow"), "GET")
                self.assertEqual(body, b"")
                self.assertNotIn("application/json", headers.get("content-type", ""))
                status, _headers, page2 = server.get(history_token_uri(route, token))
                self.assertEqual(status, 200, page2)
                self.assert_history_page(route, page2, snapshot, path, 1)

        # Disabled by default (no opt-in flags) for both routes.
        with XrefServe(self.index, self.repo) as server:
            snapshot = server.snapshot_id()
            status, _headers, caps = server.get("/api/v1/capabilities")
            self.assertEqual(status, 200)
            self.assertIs(caps["features"]["file_history_pages"], False)
            self.assertIs(caps["features"]["directory_history_pages"], False)
            for route, path, code in (
                ("file", HISTORY_FILE, "file_history_pages_unavailable"),
                ("directory", HISTORY_DIR, "directory_history_pages_unavailable"),
            ):
                for target in (
                    history_initial_uri(route, snapshot, path, 1),
                    f"/api/v1/{route}/history/pages",
                ):
                    status, _headers, payload = server.get(target)
                    self.assertEqual(status, 409, (route, target, payload))
                    self.assert_history_error(route, 409, payload, code)
                # Raw query validation happens before route availability check.
                status, _headers, payload = server.get(
                    history_initial_uri(route, snapshot, path) + "&bad=%ZZ"
                )
                self.assertEqual(status, 400, payload)
                self.assert_history_error(route, 400, payload, "bad_request")
                status, headers, body = server.raw(
                    "HEAD", history_initial_uri(route, snapshot, path, 1)
                )
                self.assertEqual(status, 405)
                self.assertEqual(headers.get("allow"), "GET")
                self.assertEqual(body, b"")

    def test_history_pages_real_output_cap_empty_partial_and_missing_object(self) -> None:
        flags = ("--file-history-pages", "--directory-history-pages")
        out_file = "src/out/file.c"
        out_dir = "src/out"
        miss_file = "src/missing/file.c"
        miss_dir = "src/missing"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "repo"
            index = root / "index"
            branch = init_git_repo(repo)
            marks = fast_import_commits(
                repo,
                branch,
                [
                    {
                        "message": "A base for out and missing",
                        "files": [(out_file, "out0\n"), (miss_file, "m0\n")],
                    },
                    {
                        "message": "B edit missing path",
                        "parent": 1,
                        "files": [(miss_file, "m1\n")],
                    },
                    {
                        "message": "C " + ("x" * 300000),
                        "parent": 2,
                        "files": [(out_file, "out1\n")],
                    },
                ],
            )
            snapshot = build_xref_index(repo, index)
            with XrefServe(index, repo, flags) as server:
                self.assertEqual(server.snapshot_id(), snapshot)
                for route, path in (("file", out_file), ("directory", out_dir)):
                    status, _headers, page = server.get(
                        history_initial_uri(route, snapshot, path, 1)
                    )
                    self.assertEqual(status, 200, page)
                    self.assert_history_page(route, page, snapshot, path, 1)
                    self.assertEqual(page["entries"], [])
                    self.assertFalse(page["complete"])
                    self.assertFalse(page["has_next"])
                    self.assertIsNone(page["next_page_token"])
                    self.assertTrue(page["truncated"])
                    self.assertEqual(page["output_bytes"], 0)
                    self.assertEqual(
                        page["incomplete_reasons"], ["output_byte_limit_reached"]
                    )

                # Open both missing-path sessions before deleting the ancestor
                # loose commit object A.
                tokens = {}
                for route, path in (("file", miss_file), ("directory", miss_dir)):
                    status, _headers, page1 = server.get(
                        history_initial_uri(route, snapshot, path, 1)
                    )
                    self.assertEqual(status, 200, page1)
                    self.assert_history_page(route, page1, snapshot, path, 1)
                    self.assertEqual(len(page1["entries"]), 1)
                    self.assertTrue(page1["has_next"])
                    tokens[route] = page1["next_page_token"]
                ancestor = marks[1]
                object_path = repo / ".git" / "objects" / ancestor[:2] / ancestor[2:]
                self.assertTrue(object_path.is_file(), object_path)
                object_bytes = object_path.read_bytes()
                os.chmod(object_path, 0o666)
                object_path.unlink()
                for route in ("file", "directory"):
                    status, _headers, payload = server.get(
                        history_token_uri(route, tokens[route])
                    )
                    self.assertEqual(status, 409, payload)
                    self.assert_history_error(
                        route, 409, payload, "history_object_missing"
                    )
                    status, _headers, payload = server.get(
                        history_token_uri(route, tokens[route])
                    )
                    self.assertEqual(status, 410, payload)
                    self.assert_history_error(
                        route, 410, payload, f"{route}_history_page_unavailable"
                    )
                # Restoring the object does not revive old sessions; a fresh
                # first-page request recovers.
                object_path.write_bytes(object_bytes)
                for route, path in (("file", miss_file), ("directory", miss_dir)):
                    status, _headers, recovered = server.get(
                        history_initial_uri(route, snapshot, path, 100)
                    )
                    self.assertEqual(status, 200, recovered)
                    self.assert_history_page(route, recovered, snapshot, path, 100)
                    self.assertTrue(recovered["complete"])
                    self.assertEqual(len(recovered["entries"]), 2)

    def test_history_pages_real_shallow_partial(self) -> None:
        flags = ("--file-history-pages", "--directory-history-pages")
        area_file = "src/area/a.txt"
        area_dir = "src/area"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "repo"
            index = root / "index"
            branch = init_git_repo(repo)
            marks = fast_import_commits(
                repo,
                branch,
                [
                    {
                        "message": "S1 add area",
                        "files": [(area_file, "v0\n")],
                    },
                    {
                        "message": "S2 boundary edit area",
                        "parent": 1,
                        "files": [(area_file, "v1\n")],
                    },
                    {
                        "message": "S3 other",
                        "parent": 2,
                        "files": [("other.txt", "other\n")],
                    },
                    {
                        "message": "S4 head edit area",
                        "parent": 3,
                        "files": [(area_file, "v2\n")],
                    },
                ],
            )
            (repo / ".git" / "shallow").write_text(
                marks[2] + "\n", encoding="utf-8", newline="\n"
            )
            snapshot = build_xref_index(repo, index)
            validator = VALIDATORS["history_pages"]
            with XrefServe(index, repo, flags) as server:
                for route, path in (("file", area_file), ("directory", area_dir)):
                    status, _headers, page = server.get(
                        history_initial_uri(route, snapshot, path, 100)
                    )
                    self.assertEqual(status, 200, page)
                    self.assert_history_page(route, page, snapshot, path, 100)
                    self.assertTrue(page["shallow"])
                    self.assertFalse(page["complete"])
                    self.assertFalse(page["truncated"])
                    self.assertFalse(page["has_next"])
                    self.assertIsNone(page["next_page_token"])
                    self.assertEqual(
                        page["incomplete_reasons"], ["shallow_repository"]
                    )
                    # Real shallow middle page (page_size=1): uninspected
                    # commits remain, so has_next=true requires
                    # range_exhausted=false and complete=false while shallow.
                    shallow_pages = self.fetch_history_pages(
                        server, route, snapshot, path, 1
                    )
                    self.assertGreater(len(shallow_pages), 1)
                    middle = shallow_pages[0]
                    self.assertTrue(middle["shallow"])
                    self.assertTrue(middle["has_next"])
                    self.assertIsNotNone(middle["next_page_token"])
                    self.assertFalse(middle["range_exhausted"])
                    self.assertFalse(middle["complete"])
                    self.assertFalse(middle["truncated"])
                    self.assertEqual(
                        middle["incomplete_reasons"], ["shallow_repository"]
                    )
                    self.assertFalse(shallow_pages[-1]["has_next"])
                    self.assertIsNone(shallow_pages[-1]["next_page_token"])
                    for item in shallow_pages:
                        self.assertTrue(item["shallow"])
                        self.assertFalse(item["complete"])
                        self.assertEqual(
                            item["incomplete_reasons"], ["shallow_repository"]
                        )
                    # Single-field mutation of the real shallow middle response.
                    bad_middle = copy.deepcopy(middle)
                    bad_middle["range_exhausted"] = True
                    with self.assertRaises(ValidationError):
                        validator.validate(bad_middle)

    def test_history_pages_real_scan_cap_262_commits_both_routes(self) -> None:
        flags = ("--file-history-pages", "--directory-history-pages")
        scan_file = "src/scan/file.c"
        scan_dir = "src/scan"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "repo"
            index = root / "index"
            branch = init_git_repo(repo)
            commits = []
            for index_no in range(262):
                commit: dict = {
                    "message": f"scan {index_no}",
                    "files": [(scan_file, f"v{index_no}\n")],
                }
                if index_no:
                    commit["parent"] = index_no
                commits.append(commit)
            fast_import_commits(repo, branch, commits)
            expected_newest = git_run(
                repo, "rev-list", "--max-count=256", "HEAD"
            ).splitlines()
            self.assertEqual(len(expected_newest), 256)
            snapshot = build_xref_index(repo, index)
            validator = VALIDATORS["history_pages"]
            with XrefServe(index, repo, flags) as server:
                for route, path in (("file", scan_file), ("directory", scan_dir)):
                    pages = self.fetch_history_pages(
                        server, route, snapshot, path, 100, timeout=120.0
                    )
                    self.assertEqual(
                        [len(page["entries"]) for page in pages],
                        [100, 100, 56],
                        f"{route}: expected 100+100+56 scan-cap pages",
                    )
                    ordered = [
                        entry["commit"] for page in pages for entry in page["entries"]
                    ]
                    self.assertEqual(ordered, expected_newest)
                    last = pages[-1]
                    self.assertTrue(last["truncated"])
                    self.assertFalse(last["complete"])
                    self.assertFalse(last["range_exhausted"])
                    self.assertFalse(last["has_next"])
                    self.assertIsNone(last["next_page_token"])
                    self.assertEqual(
                        last["incomplete_reasons"], ["commit_scan_limit_reached"]
                    )
                    self.assertEqual(last["commits_scanned"], 256)
                    validator.validate(last)
                    for label, updates in (
                        ("scan cap range_exhausted true", {"range_exhausted": True}),
                        ("scan cap commits_scanned 257", {"commits_scanned": 257}),
                        ("scan cap output_bytes 262145", {"output_bytes": 262145}),
                        ("scan cap recorded_commit invalid", {"recorded_commit": "not-a-commit"}),
                    ):
                        bad = copy.deepcopy(last)
                        bad.update(updates)
                        with self.assertRaises(ValidationError, msg=label):
                            validator.validate(bad)
                    for label, key, value in (
                        ("scan cap entry commit x", "commit", "x"),
                        ("scan cap entry parent ?", "parents", ["?"]),
                    ):
                        bad = copy.deepcopy(last)
                        bad["entries"][0][key] = value
                        with self.assertRaises(ValidationError, msg=label):
                            validator.validate(bad)

    def test_history_pages_real_capacity_32_sessions_both_routes(self) -> None:
        flags = ("--file-history-pages", "--directory-history-pages")
        with XrefServe(self.index, self.repo, flags) as server:
            snapshot = server.snapshot_id()
            for route, path in (("file", HISTORY_FILE), ("directory", HISTORY_DIR)):
                tokens: list[str] = []
                for index_no in range(32):
                    status, _headers, payload = server.get(
                        history_initial_uri(route, snapshot, path, 1)
                    )
                    self.assertEqual(
                        status, 200, f"{route} session {index_no}: {payload}"
                    )
                    self.assert_history_page(route, payload, snapshot, path, 1)
                    self.assertTrue(payload["has_next"])
                    token = payload["next_page_token"]
                    self.assertIsInstance(token, str)
                    self.assertGreater(len(token), 0)
                    tokens.append(token)
                status, _headers, payload = server.get(
                    history_initial_uri(route, snapshot, path, 1)
                )
                self.assertEqual(status, 429, payload)
                self.assert_history_error(
                    route,
                    429,
                    payload,
                    f"{route}_history_pages_capacity_reached",
                )
                # Existing session continuation remains usable while capacity
                # rejects only a new initial session.
                status, _headers, cont = server.get(
                    history_token_uri(route, tokens[0])
                )
                self.assertEqual(status, 200, cont)
                self.assert_history_page(route, cont, snapshot, path, 1)

    def test_history_pages_dirty_non_git_and_partial_errors(self) -> None:
        flags = ("--file-history-pages", "--directory-history-pages")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dirty_repo = root / "dirty-repo"
            dirty_index = root / "dirty-index"
            branch = init_git_repo(dirty_repo)
            fast_import_commits(
                dirty_repo,
                branch,
                [{"message": "clean base", "files": [(HISTORY_FILE, "v1\n")]}],
            )
            write_repo_file(dirty_repo, HISTORY_FILE, "dirty worktree\n")
            dirty_snapshot = build_xref_index(dirty_repo, dirty_index)
            with XrefServe(dirty_index, dirty_repo, flags) as server:
                self.assertEqual(server.snapshot_id(), dirty_snapshot)
                for route, path in (("file", HISTORY_FILE), ("directory", HISTORY_DIR)):
                    status, _headers, payload = server.get(
                        history_initial_uri(route, dirty_snapshot, path, 1)
                    )
                    self.assertEqual(status, 409, payload)
                    self.assert_history_error(
                        route, 409, payload, "snapshot_revision_unavailable"
                    )

            non_git = root / "non-git-root"
            non_git.mkdir()
            with XrefServe(self.index, non_git, flags) as server:
                snapshot = server.snapshot_id()
                for route, path in (("file", HISTORY_FILE), ("directory", HISTORY_DIR)):
                    status, _headers, payload = server.get(
                        history_initial_uri(route, snapshot, path, 1)
                    )
                    self.assertEqual(status, 409, payload)
                    self.assert_history_error(
                        route, 409, payload, "history_repository_unavailable"
                    )

            with XrefServe(self.index, self.repo, flags) as server:
                snapshot = server.snapshot_id()
                git_run(self.repo, "config", "extensions.partialClone", "origin")
                try:
                    for route, path in (
                        ("file", HISTORY_FILE),
                        ("directory", HISTORY_DIR),
                    ):
                        status, _headers, payload = server.get(
                            history_initial_uri(route, snapshot, path, 1)
                        )
                        self.assertEqual(status, 409, payload)
                        self.assert_history_error(
                            route, 409, payload, "history_repository_unsupported"
                        )
                finally:
                    git_run(self.repo, "config", "--unset", "extensions.partialClone")

    def test_history_pages_schema_mutations_and_legal_partial_pages(self) -> None:
        flags = ("--file-history-pages", "--directory-history-pages")
        with XrefServe(self.index, self.repo, flags) as server:
            snapshot = server.snapshot_id()
            status, _headers, real = server.get(
                history_initial_uri("file", snapshot, HISTORY_FILE, 100)
            )
            self.assertEqual(status, 200, real)
            self.assert_history_page("file", real, snapshot, HISTORY_FILE, 100)

        validator = VALIDATORS["history_pages"]
        required_fields = list(SCHEMAS["history_pages"]["required"])
        entry_required = list(SCHEMAS["history_pages_entry"]["required"])

        def mutated(**updates: object) -> dict:
            payload = copy.deepcopy(real)
            payload.update(updates)
            return payload

        # Legal partial/terminal combinations must validate, not be rejected.
        middle = mutated(
            page_size=2,
            entries=real["entries"][:2],
            has_next=True,
            next_page_token="example-token-not-live",
            range_exhausted=False,
            complete=False,
            truncated=False,
            shallow=False,
            incomplete_reasons=[],
        )
        validator.validate(middle)
        scan_partial = mutated(
            entries=[],
            has_next=False,
            next_page_token=None,
            range_exhausted=False,
            complete=False,
            truncated=True,
            incomplete_reasons=["commit_scan_limit_reached"],
        )
        validator.validate(scan_partial)
        output_partial = mutated(
            entries=[],
            output_bytes=0,
            has_next=False,
            next_page_token=None,
            range_exhausted=True,
            complete=False,
            truncated=True,
            incomplete_reasons=["output_byte_limit_reached"],
        )
        validator.validate(output_partial)
        shallow_terminal = mutated(
            has_next=False,
            next_page_token=None,
            range_exhausted=True,
            complete=False,
            truncated=False,
            shallow=True,
            incomplete_reasons=["shallow_repository"],
        )
        validator.validate(shallow_terminal)
        shallow_middle = mutated(
            has_next=True,
            next_page_token="example-token-not-live",
            range_exhausted=False,
            complete=False,
            truncated=False,
            shallow=True,
            incomplete_reasons=["shallow_repository"],
        )
        validator.validate(shallow_middle)
        combined_partial = mutated(
            has_next=False,
            next_page_token=None,
            range_exhausted=False,
            complete=False,
            truncated=True,
            shallow=True,
            incomplete_reasons=[
                "commit_scan_limit_reached",
                "output_byte_limit_reached",
                "shallow_repository",
            ],
        )
        validator.validate(combined_partial)
        empty_complete = mutated(
            entries=[],
            has_next=False,
            next_page_token=None,
            range_exhausted=True,
            complete=True,
            truncated=False,
            shallow=False,
            incomplete_reasons=[],
        )
        validator.validate(empty_complete)
        signed = copy.deepcopy(real)
        signed["entries"][0]["author_time"] = -123
        signed["entries"][0]["committer_time"] = -456
        signed["entries"][0]["parents"] = []
        validator.validate(signed)
        sha256 = copy.deepcopy(real)
        sha256["recorded_commit"] = "a" * 64
        sha256["entries"][0]["commit"] = "b" * 64
        sha256["entries"][0]["parents"] = ["c" * 64, "d" * 64]
        validator.validate(sha256)

        def expect_invalid(label: str, payload: dict) -> None:
            with self.assertRaises(ValidationError, msg=label):
                validator.validate(payload)

        # Absolute-end OID guard: Python Draft202012Validator uses re.search,
        # where `$` can match just before a trailing LF. All three OID
        # locations must reject 40/64 lowercase hex followed by an actual LF.
        for length in (40, 64):
            oid_with_lf = "a" * length + "\n"
            expect_invalid(
                f"recorded_commit {length} hex + LF",
                mutated(recorded_commit=oid_with_lf),
            )
            bad_entry = copy.deepcopy(real)
            bad_entry["entries"][0]["commit"] = oid_with_lf
            expect_invalid(f"entry commit {length} hex + LF", bad_entry)
            bad_parent = copy.deepcopy(real)
            bad_parent["entries"][0]["parents"] = [oid_with_lf]
            expect_invalid(f"entry parent {length} hex + LF", bad_parent)

        for field in required_fields:
            bad = copy.deepcopy(real)
            bad.pop(field)
            expect_invalid(f"missing {field}", bad)
        for extra in ("root", "repo", "work", "file_id", "total", "next_cursor"):
            expect_invalid(f"extra {extra}", mutated(**{extra: 1}))
        for field, value in (
            ("snapshot_id", ""),
            ("snapshot_id", 1),
            ("recorded_commit", 1),
            ("recorded_commit", "not-a-commit"),
            ("recorded_commit", "A" * 40),
            ("recorded_commit", "a" * 39),
            ("recorded_commit", "a" * 41),
            ("recorded_commit", "a" * 63),
            ("recorded_commit", "a" * 65),
            ("path", ""),
            ("page_size", 0),
            ("page_size", 101),
            ("page_size", "20"),
            ("page_size", 1.5),
            ("page_size", True),
            ("max_commits_scanned", 0),
            ("max_commits_scanned", 257),
            ("max_commits_scanned", 1.5),
            ("max_output_bytes", 0),
            ("max_output_bytes", 262145),
            ("max_output_bytes", 1.5),
            ("commits_scanned", -1),
            ("commits_scanned", 257),
            ("output_bytes", -1),
            ("output_bytes", 262145),
            ("has_next", "false"),
            ("range_exhausted", 0),
            ("complete", 1),
            ("truncated", "true"),
            ("shallow", None),
            ("renames_followed", True),
            ("renames_followed", "false"),
            ("renames_followed", 0),
            ("rename_boundary_note", ""),
            ("next_page_token", 5),
        ):
            expect_invalid(f"wrong {field}={value!r}", mutated(**{field: value}))

        for label, bad_entry_updates in (
            ("entry commit type", {"commit": 1}),
            ("entry commit malformed", {"commit": "x"}),
            ("entry commit uppercase", {"commit": "A" * 40}),
            ("entry commit bad length", {"commit": "a" * 39}),
            ("entry parents type", {"parents": "abc"}),
            ("entry parents item type", {"parents": [1]}),
            ("entry parents item malformed", {"parents": ["?"]}),
            ("entry author_time float", {"author_time": 1.5}),
            ("entry author_time string", {"author_time": "1"}),
            ("entry author_time bool", {"author_time": True}),
            ("entry committer_time float", {"committer_time": 1.5}),
            ("entry subject int", {"subject": 1}),
            ("entry extra field", {"extra": 1}),
        ):
            bad = copy.deepcopy(real)
            bad["entries"][0].update(bad_entry_updates)
            expect_invalid(label, bad)
        for field in entry_required:
            bad = copy.deepcopy(real)
            bad["entries"][0].pop(field)
            expect_invalid(f"entry missing {field}", bad)
        expect_invalid("entries wrong type", mutated(entries={}))

        # Token/has_next coupling contradictions.
        expect_invalid(
            "has_next true token null",
            mutated(has_next=True, next_page_token=None, complete=False, range_exhausted=False, truncated=False, incomplete_reasons=[]),
        )
        expect_invalid(
            "has_next true token empty",
            mutated(has_next=True, next_page_token="", complete=False, range_exhausted=False, truncated=False, incomplete_reasons=[]),
        )
        expect_invalid(
            "has_next false token string",
            mutated(next_page_token="example-token-not-live"),
        )
        # Completeness/reason/truncation contradictions.
        expect_invalid("complete with truncated", mutated(truncated=True, incomplete_reasons=["output_byte_limit_reached"]))
        expect_invalid(
            "complete with shallow",
            mutated(shallow=True, incomplete_reasons=["shallow_repository"]),
        )
        expect_invalid(
            "complete with has_next",
            mutated(has_next=True, next_page_token="example-token-not-live"),
        )
        expect_invalid(
            "complete with range not exhausted",
            mutated(range_exhausted=False),
        )
        expect_invalid(
            "complete with nonempty reasons",
            mutated(incomplete_reasons=["shallow_repository"]),
        )
        expect_invalid(
            "has_next true with range_exhausted true even on shallow middle",
            mutated(
                has_next=True,
                next_page_token="example-token-not-live",
                range_exhausted=True,
                complete=False,
                truncated=False,
                shallow=True,
                incomplete_reasons=["shallow_repository"],
            ),
        )
        expect_invalid(
            "commit_scan_limit_reached with range_exhausted true",
            mutated(
                has_next=False,
                next_page_token=None,
                range_exhausted=True,
                complete=False,
                truncated=True,
                shallow=False,
                incomplete_reasons=["commit_scan_limit_reached"],
            ),
        )
        expect_invalid(
            "complete false range exhausted empty reasons",
            mutated(complete=False, range_exhausted=True, truncated=False, shallow=False, incomplete_reasons=[]),
        )
        expect_invalid(
            "truncated without cap reason",
            mutated(has_next=False, next_page_token=None, complete=False, range_exhausted=False, truncated=True, shallow=False, incomplete_reasons=[]),
        )
        expect_invalid(
            "truncated with only shallow reason",
            mutated(has_next=False, next_page_token=None, complete=False, range_exhausted=False, truncated=True, shallow=True, incomplete_reasons=["shallow_repository"]),
        )
        expect_invalid(
            "not truncated with cap reason",
            mutated(truncated=False, incomplete_reasons=["commit_scan_limit_reached"]),
        )
        expect_invalid(
            "shallow true without reason",
            mutated(shallow=True, truncated=False, complete=False, incomplete_reasons=[]),
        )
        expect_invalid(
            "shallow false with reason",
            mutated(shallow=False, truncated=False, complete=False, incomplete_reasons=["shallow_repository"]),
        )
        expect_invalid(
            "truncated with has_next and token",
            mutated(has_next=True, next_page_token="example-token-not-live", complete=False, truncated=True, range_exhausted=False, incomplete_reasons=["commit_scan_limit_reached"]),
        )
        for bad_reasons in (
            ["limit_reached"],
            ["made_up_reason"],
            ["shallow_repository", "shallow_repository"],
            "shallow_repository",
        ):
            expect_invalid(
                f"bad reasons {bad_reasons!r}",
                mutated(shallow=False, truncated=False, complete=False, incomplete_reasons=bad_reasons),
            )


if __name__ == "__main__":
    unittest.main(verbosity=2)
