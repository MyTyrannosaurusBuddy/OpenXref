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
    "xref": load_schema("xref-response.schema.json"),
    "spans": load_schema("spans-response.schema.json"),
    "health": load_schema("health-response.schema.json"),
    "context_item_error": load_schema("context-item-error.schema.json"),
    "context_request": load_schema("context-request.schema.json"),
    "context_response": load_schema("context-response.schema.json"),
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


def http_post_json(
    port: int, target: str, payload: object, timeout: float = 30.0
) -> tuple[int, bytes, object]:
    raw = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        connection.request(
            "POST",
            target,
            body=raw,
            headers={"Content-Type": "application/json"},
        )
        response = connection.getresponse()
        body = response.read()
        return response.status, body, json.loads(body) if body else None
    finally:
        connection.close()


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
                "/api/v1/xref",
                "/api/v1/xref/spans",
                "/api/v1/context",
                "/api/v1/file/history/pages",
                "/api/v1/directory/history/pages",
            },
        )
        context_op = spec["paths"]["/api/v1/context"]["post"]
        self.assertEqual(context_op["operationId"], "contextBatch")
        self.assertEqual(
            context_op["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "./schemas/context-request.schema.json",
        )
        self.assertEqual(
            context_op["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "./schemas/context-response.schema.json",
        )
        self.assertEqual(
            set(context_op["responses"]),
            {"200", "400", "409", "413", "415", "500", "503"},
        )
        self.assertNotIn("408", context_op["responses"])
        self.assertNotIn("405", context_op["responses"])
        for status, code, retryable in (
            ("400", "bad_request", False),
            ("409", "snapshot_mismatch", False),
            ("413", "request_too_large", False),
            ("415", "unsupported_media_type", False),
            ("500", "internal", False),
            ("503", "busy", True),
        ):
            response_schema = context_op["responses"][status]["content"][
                "application/json"
            ]["schema"]
            typed = response_schema["allOf"][1]["properties"]
            self.assertEqual(typed["code"]["const"], code, status)
            self.assertEqual(typed["retryable"]["const"], retryable, status)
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
            "/api/v1/xref",
            "/api/v1/xref/spans",
            "/api/v1/context",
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


def pb_varint(value: int) -> bytes:
    if value < 0:
        raise ValueError("negative varint")
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def pb_tag(field: int, wire: int) -> bytes:
    return pb_varint((field << 3) | wire)


def pb_bytes(field: int, value: bytes) -> bytes:
    return pb_tag(field, 2) + pb_varint(len(value)) + value


def pb_string(field: int, value: str) -> bytes:
    return pb_bytes(field, value.encode("utf-8"))


def pb_int(field: int, value: int) -> bytes:
    return pb_tag(field, 0) + pb_varint(value)


def pb_bool(field: int, value: bool) -> bytes:
    return pb_int(field, 1 if value else 0)


def pb_packed_ints(field: int, values: list[int]) -> bytes:
    return pb_bytes(field, b"".join(pb_varint(v) for v in values))


def pb_occurrence(line: int, start: int, end: int, symbol: str, role: int) -> bytes:
    return (
        pb_packed_ints(1, [line, start, end])
        + pb_string(2, symbol)
        + pb_int(3, role)
    )


def pb_relationship(
    symbol: str,
    *,
    is_reference: bool = False,
    is_implementation: bool = False,
    is_type_definition: bool = False,
    is_definition: bool = False,
) -> bytes:
    return (
        pb_string(1, symbol)
        + pb_bool(2, is_reference)
        + pb_bool(3, is_implementation)
        + pb_bool(4, is_type_definition)
        + pb_bool(5, is_definition)
    )


def pb_symbol_information(symbol: str, relationships: list[bytes]) -> bytes:
    return pb_string(1, symbol) + b"".join(pb_bytes(4, rel) for rel in relationships)


def pb_document(
    rel_path: str, occurrences: list[bytes], symbols: list[bytes] | None = None
) -> bytes:
    parts = [pb_string(1, rel_path), pb_string(4, "cpp"), pb_int(6, 1)]
    parts.extend(pb_bytes(2, occ) for occ in occurrences)
    parts.extend(pb_bytes(3, sym) for sym in (symbols or []))
    return b"".join(parts)


def pb_index(project_root: str, documents: list[bytes]) -> bytes:
    metadata = pb_string(3, project_root)
    return b"".join(
        [pb_bytes(1, metadata), *(pb_bytes(2, doc) for doc in documents)]
    )


def build_context_scip(repo: Path, which: str) -> bytes:
    source_symbol = "cxx . demo/ Source#"
    occurrence = pb_occurrence(0, 4, 10, source_symbol, 1)
    if which == "A":
        relationships = [
            pb_relationship("cxx . demo/ Target#", is_reference=True),
            pb_relationship("local 0", is_type_definition=True),
        ]
    else:
        relationships = [
            pb_relationship("cxx . demo/ Other#", is_type_definition=True),
            pb_relationship("local 0", is_implementation=True),
        ]
    document = pb_document(
        "src/demo.c",
        [occurrence],
        [pb_symbol_information(source_symbol, relationships)],
    )
    return pb_index(f"file://{repo}", [document])


def build_multi_ext_scip(repo: Path) -> bytes:
    """SCIP origin with two definitions of one symbol and one external ref."""
    multi_symbol = "cxx . src/multi_def.c/ multi_def#"
    ext_symbol = "cxx . external/ external_fn#"
    multi_doc = pb_document(
        "src/multi_def.c",
        [
            pb_occurrence(0, 4, 13, multi_symbol, 1),
            pb_occurrence(1, 11, 20, multi_symbol, 1),
        ],
        [pb_symbol_information(multi_symbol, [])],
    )
    ext_doc = pb_document(
        "src/ext_user.c",
        [pb_occurrence(0, 28, 39, ext_symbol, 0)],
        [pb_symbol_information(ext_symbol, [])],
    )
    return pb_index(f"file://{repo}", [multi_doc, ext_doc])


def git_blob(root: Path, revision: str, path: str) -> bytes:
    result = subprocess.run(
        ["git", "show", f"{revision}:{path}"],
        cwd=root,
        capture_output=True,
    )
    if result.returncode != 0:
        raise AssertionError(
            f"git show {revision}:{path} failed: "
            f"{result.stderr.decode('utf-8', errors='replace')}"
        )
    return result.stdout


def check_file_data_semantics(data: dict, raw_bytes: bytes | None = None) -> None:
    """Cross-field file data invariants not expressible in standard JSON Schema."""
    assert data["encoding"] == "utf-8-lossy", data
    assert 0 <= data["start_line"] <= data["end_line"] <= data["total_lines"], data
    assert len(data["lines"]) == data["end_line"] - data["start_line"], data
    if raw_bytes is not None:
        text = raw_bytes.decode("utf-8", errors="replace")
        all_lines = text.split("\n")
        assert data["total_lines"] == len(all_lines), (data, len(all_lines))
        assert data["lines"] == all_lines[data["start_line"]:data["end_line"]], data


def check_xref_data_semantics(data: dict) -> None:
    """Cross-field xref data invariants not expressible in standard JSON Schema."""
    assert data["refs_endpoint"] == "/api/v1/refs", data
    assert data["refs_for"] == data["primary_symbol_id"], data
    if data["status"] == "resolved":
        assert isinstance(data["primary_symbol_id"], int) and not isinstance(
            data["primary_symbol_id"], bool
        ), data
    else:
        assert data["primary_symbol_id"] is None, data
    target_ids = [target["symbol_id"] for target in data["targets"]]
    assert len(target_ids) == len(set(target_ids)), data
    if data["primary_symbol_id"] is not None:
        assert data["primary_symbol_id"] in set(target_ids), data
    if data["candidate_count"] is not None:
        assert data["candidate_count"] == len(data["targets"]), data
        assert data["candidate_count_raw"] >= 0, data
    else:
        assert data["status"] == "unresolved" and not data["via_reference"], data
    for target in data["targets"]:
        assert len(target["origins"]) == len(set(target["origins"])), target
        expected_definitions = [
            location
            for location in target["locations"]
            if location["role"] == "definition"
        ]
        assert target["definitions"] == expected_definitions, target
        if target["definition"] is not None:
            assert len(target["definitions"]) == 1, target
            assert target["definition"] == target["definitions"][0], target
        else:
            assert len(target["definitions"]) != 1, target
        for location in target["locations"]:
            assert location["role"] in {"definition", "declaration"}, target
            assert len(location["origins"]) == len(set(location["origins"])), target
            assert location["origins"], target
        spans = []
        if target["location"] is not None:
            assert target["role"] in {"definition", "declaration"}, target
            spans.append(target["location"])
        else:
            assert target["role"] == "", target
        spans.extend(target["locations"])
        for location in spans:
            assert 0 <= location["start_byte"] <= location["end_byte"], location
            assert 0 <= location["start_line"] <= location["end_line"], location
            if location["start_line"] == location["end_line"]:
                assert location["start_character"] <= location["end_character"], location


def raw_token_span(
    raw: bytes, line_index: int, token: str, *, nth: int = 0
) -> dict[str, int]:
    """Independent raw-Git-blob byte/UTF-16 coordinate oracle for one token."""
    lines = raw.decode("utf-8").split("\n")
    line = lines[line_index]
    idx = -1
    start = 0
    for _ in range(nth + 1):
        idx = line.find(token, start)
        assert idx >= 0, (line, token, nth)
        start = idx + len(token)
    prefix = b"\n".join(raw.split(b"\n")[:line_index])
    if line_index > 0:
        prefix += b"\n"
    start_byte = len(prefix) + len(line[:idx].encode("utf-8"))
    end_byte = start_byte + len(token.encode("utf-8"))
    start_character = len(line[:idx].encode("utf-16-le")) // 2
    end_character = len(line[: idx + len(token)].encode("utf-16-le")) // 2
    return {
        "start_byte": start_byte,
        "end_byte": end_byte,
        "start_line": line_index,
        "start_character": start_character,
        "end_line": line_index,
        "end_character": end_character,
    }


def raw_token_location(
    raw: bytes,
    path: str,
    line_index: int,
    token: str,
    role: str,
    origins: list[str],
    *,
    nth: int = 0,
) -> dict:
    span = raw_token_span(raw, line_index, token, nth=nth)
    return {
        "path": path,
        "start_byte": span["start_byte"],
        "end_byte": span["end_byte"],
        "start_line": span["start_line"],
        "start_character": span["start_character"],
        "end_line": span["end_line"],
        "end_character": span["end_character"],
        "role": role,
        "origins": origins,
        "confidence": "heuristic",
        "confidence_scope": "current",
    }


def bare_location(location: dict) -> dict:
    keys = (
        "path",
        "start_byte",
        "end_byte",
        "start_line",
        "start_character",
        "end_line",
        "end_character",
    )
    return {key: location[key] for key in keys}


def import_context_scip(index: Path, scip_path: Path, origin: str) -> None:
    result = subprocess.run(
        [
            str(BINARY),
            "import-scip",
            str(scip_path),
            "-i",
            str(index),
            "--origin",
            origin,
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    if result.returncode != 0:
        raise AssertionError(
            f"xref import-scip {origin} failed: {result.stdout}\n{result.stderr}"
        )


def copy_index_tree(src: Path, dst: Path) -> None:
    import shutil

    shutil.copytree(src, dst)


@unittest.skipUnless(BINARY.exists(), f"missing xref binary: {BINARY}")
class ContextBatchHttpSchemaTest(unittest.TestCase):
    """Real TCP/Git A/B/SCIP context contract matrix, caps and file/xref data (#183/#186)."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.tmp = tempfile.TemporaryDirectory()
        root = Path(cls.tmp.name)
        cls.repo = root / "repo"
        cls.index_a = root / "index-a"
        cls.index_b = root / "index-b"
        cls.scip_dir = root / "scip"
        cls.scip_dir.mkdir()
        branch = init_git_repo(cls.repo)
        cls.unicode_path = "src/中文 空格%文件.c"
        cls.a_h = "int helper(void);\n"
        cls.a_c_b = (
            '#include "a.h"\n'
            "int helper(void) { return 2; }\n"
            "int caller(void) { return helper() + missing_name; }\n"
            "int caller2(void) { return helper(); }\n"
            "int caller3(void) { return helper(); }\n"
        )
        cls.utf16 = (
            "/* 😀 */ int alpha(void) { return 1; }\n"
            "int beta(void) { return alpha(); }\n"
        )
        cls.demo = "int Source(void) { return 1; }\n"
        cls.unicode_b = "int 中文_marker(void) { return 8; }\n"
        write_repo_file(cls.repo, "src/a.h", cls.a_h)
        write_repo_file(
            cls.repo,
            "src/a.c",
            (
                '#include "a.h"\n'
                "int helper(void) { return 1; }\n"
                "int caller(void) { return helper() + missing_name; }\n"
            ),
        )
        write_repo_file(cls.repo, "src/utf16.c", cls.utf16)
        write_repo_file(cls.repo, cls.unicode_path, "int 中文_marker(void) { return 7; }\n")
        write_repo_file(cls.repo, "src/demo.c", cls.demo)
        # #186 real file/xref data-contract fixture additions.
        cls.crlf_path = "src/crlf.c"
        cls.crlf_bytes = (
            b"int crlf_marker(void) { return 7; }\r\n"
            b"int crlf_caller(void) { return crlf_marker(); }\r\n"
        )
        (cls.repo / cls.crlf_path).write_bytes(cls.crlf_bytes)
        cls.empty_path = "src/empty.c"
        (cls.repo / cls.empty_path).write_bytes(b"")
        cls.long_path = "src/long.txt"
        cls.long_lines = [f"line {i:04d}" for i in range(5010)]
        write_repo_file(
            cls.repo, cls.long_path, "\n".join(cls.long_lines) + "\n"
        )
        cls.ambig_path = "src/ambig.cpp"
        cls.ambig_src = (
            "class Calc {\n"
            "public:\n"
            "  int add(int a) { return a; }\n"
            "  int add(double b) { return (int)b; }\n"
            "  int use() { return add(1); }\n"
            "};\n"
        )
        write_repo_file(cls.repo, cls.ambig_path, cls.ambig_src)
        cls.multi_def_path = "src/multi_def.c"
        write_repo_file(
            cls.repo,
            cls.multi_def_path,
            "int multi_def(void) {\n    return multi_def();\n}\n",
        )
        cls.ext_user_path = "src/ext_user.c"
        write_repo_file(
            cls.repo,
            cls.ext_user_path,
            "int ext_user(void) { return external_fn(); }\n",
        )
        cls.same_path = "src/same.c"
        cls.same_a = (
            "int same_name(void) { return 11; }\n"
            "int same_use(void) { return same_name(); }\n"
        )
        cls.same_b = (
            "/* B marker */\n"
            "int same_name(void) { return 22; }\n"
            "int same_use(void) { return same_name(); }\n"
        )
        write_repo_file(cls.repo, cls.same_path, cls.same_a)
        git_run(cls.repo, "add", "-A")
        git_run(cls.repo, "commit", "-q", "-m", "context A")
        cls.commit_a = git_run(cls.repo, "rev-parse", "HEAD")
        cls.snapshot_a_raw = build_xref_index(cls.repo, cls.index_a)
        scip_a = cls.scip_dir / "origin-A.scip"
        scip_b = cls.scip_dir / "origin-B.scip"
        scip_multi = cls.scip_dir / "origin-M.scip"
        scip_a.write_bytes(build_context_scip(cls.repo, "A"))
        scip_b.write_bytes(build_context_scip(cls.repo, "B"))
        scip_multi.write_bytes(build_multi_ext_scip(cls.repo))
        import_context_scip(cls.index_a, scip_a, "origin-A")
        import_context_scip(cls.index_a, scip_b, "origin-B")
        import_context_scip(cls.index_a, scip_multi, "origin-M")
        snapshot_a = (cls.index_a / "CURRENT").read_text(encoding="utf-8").strip()

        time.sleep(0.02)
        write_repo_file(cls.repo, "src/a.c", cls.a_c_b)
        write_repo_file(cls.repo, cls.unicode_path, cls.unicode_b)
        write_repo_file(cls.repo, cls.same_path, cls.same_b)
        git_run(cls.repo, "add", "-A")
        git_run(cls.repo, "commit", "-q", "-m", "context B")
        cls.commit_b = git_run(cls.repo, "rev-parse", "HEAD")
        build_xref_index(cls.repo, cls.index_b)
        import_context_scip(cls.index_b, scip_a, "origin-A")
        import_context_scip(cls.index_b, scip_b, "origin-B")
        import_context_scip(cls.index_b, scip_multi, "origin-M")
        snapshot_b = (cls.index_b / "CURRENT").read_text(encoding="utf-8").strip()
        assert snapshot_a != snapshot_b, (snapshot_a, snapshot_b)
        cls.snapshot_a = snapshot_a
        cls.snapshot_b = snapshot_b

        # Real dirty worktree + untracked future content after fixed B build.
        write_repo_file(
            cls.repo,
            "src/a.c",
            "int dirty_marker(void) { return 99; }\n",
        )
        write_repo_file(
            cls.repo, "src/dirty_only.c", "int dirty_only_marker(void) { return 98; }\n"
        )
        assert git_run(cls.repo, "status", "--porcelain") != ""

        # Old-format copy for item-local origin/posting unavailable errors.
        cls.old_index = root / "index-old"
        copy_index_tree(cls.index_b, cls.old_index)
        current_b = snapshot_b
        db_b = cls.old_index / "generations" / current_b / "index.sqlite"
        con = sqlite3.connect(db_b)
        try:
            con.execute("DELETE FROM meta WHERE key='ref_origin_occurrence_keys'")
            con.execute("DROP TABLE ref_origin_occurrence_keys")
            con.execute("DROP INDEX idx_relationships_source_origin")
            con.execute("DROP INDEX idx_relationships_target_origin")
            con.commit()
        finally:
            con.close()

        # #186 real partial/unsupported status fixture: mutate a copied fixed
        # snapshot DB only to exercise candidates_truncated=true and the
        # unsupported status through the real HTTP server (not fake JSON).
        cls.edge_index = root / "index-edge"
        copy_index_tree(cls.index_b, cls.edge_index)
        db_edge = cls.edge_index / "generations" / current_b / "index.sqlite"
        con = sqlite3.connect(db_edge)
        try:
            con.execute(
                "UPDATE refs SET candidates_truncated=1 WHERE name='helper' "
                "AND file_id=(SELECT id FROM files WHERE path='src/a.c')"
            )
            con.execute(
                "UPDATE refs SET resolution_status='unsupported' "
                "WHERE name='missing_name' "
                "AND file_id=(SELECT id FROM files WHERE path='src/a.c')"
            )
            con.commit()
        finally:
            con.close()

        # Discover stable fixture symbol ids from the fixed B snapshot DB.
        db_main = cls.index_b / "generations" / snapshot_b / "index.sqlite"
        con = sqlite3.connect(f"file:{db_main}?mode=ro", uri=True)
        try:
            row = con.execute(
                "SELECT id FROM symbols WHERE name='helper' AND kind='function' LIMIT 1"
            ).fetchone()
            assert row is not None, "helper symbol missing"
            cls.helper_symbol = row[0]
            row = con.execute(
                "SELECT source_symbol_id FROM symbol_relationships "
                "WHERE origin='origin-A' AND source_symbol_id IS NOT NULL LIMIT 1"
            ).fetchone()
            assert row is not None, "SCIP relationship source symbol missing"
            cls.relationship_source = row[0]
        finally:
            con.close()

        cls.server = XrefServe(cls.index_b, cls.repo)
        cls.port = cls.server.port
        cls.snapshot = cls.server.snapshot_id()
        assert cls.snapshot == snapshot_b, (cls.snapshot, snapshot_b)
        cls.caller_line = "int caller(void) { return helper() + missing_name; }"
        cls.helper_char = cls.caller_line.index("helper") + 1

    @classmethod
    def tearDownClass(cls) -> None:
        if hasattr(cls, "server"):
            cls.server.close()
        if hasattr(cls, "tmp"):
            cls.tmp.cleanup()

    @classmethod
    def post_context_raw(
        cls,
        raw_body: bytes,
        content_type: str | None = "application/json",
        timeout: float = 20.0,
    ) -> tuple[int, bytes, object]:
        connection = http.client.HTTPConnection("127.0.0.1", cls.port, timeout=timeout)
        try:
            headers = {}
            if content_type is not None:
                headers["Content-Type"] = content_type
            connection.request("POST", "/api/v1/context", body=raw_body, headers=headers)
            response = connection.getresponse()
            body = response.read()
            payload = json.loads(body) if body else None
            return response.status, body, payload
        finally:
            connection.close()

    @classmethod
    def post_context(
        cls, payload: object, content_type: str | None = "application/json"
    ) -> tuple[int, bytes, object]:
        raw = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        return cls.post_context_raw(raw, content_type=content_type)

    def assert_context_response(
        self, raw_body: bytes, payload: object, *, complete: bool | None = None
    ) -> dict:
        self.assertIsInstance(payload, dict)
        validate("context_response", payload)
        self.assertEqual(payload["response_bytes"], len(raw_body))
        self.assertEqual(payload["schema_version"], 1)
        work = payload["work"]
        self.assertEqual(work["items_requested"], len(payload["items"]))
        self.assertEqual(
            work["successful_items"] + work["failed_items"] + work["skipped_items"],
            work["items_requested"],
        )
        self.assertEqual(
            work["items_processed"],
            work["successful_items"] + work["failed_items"],
        )
        self.assertEqual(
            work["budget"],
            {
                "items": 16,
                "request_bytes": 262144,
                "response_bytes": 2097152,
                "work_file_bytes": 8388608,
                "deadline_ms": 5000,
            },
        )
        kind_ok = {"file": 0, "xref": 0, "refs": 0, "relationships": 0}
        for index, item in enumerate(payload["items"]):
            self.assertEqual(item["index"], index)
            if item["ok"]:
                self.assertNotIn("error", item)
                self.assertIsInstance(item["data"], dict)
                kind_ok[item["kind"]] += 1
            else:
                self.assertNotIn("data", item)
                VALIDATORS["context_item_error"].validate(item["error"])
        self.assertEqual(work["file_items_ok"], kind_ok["file"])
        self.assertEqual(work["xref_items_ok"], kind_ok["xref"])
        self.assertEqual(work["refs_items_ok"], kind_ok["refs"])
        self.assertEqual(work["relationships_items_ok"], kind_ok["relationships"])
        self.assertEqual(
            sum(kind_ok.values()), work["successful_items"]
        )
        self.assertGreaterEqual(payload["response_bytes"], 1)
        self.assertLessEqual(payload["response_bytes"], 2097152)
        if complete is not None:
            self.assertIs(payload["complete"], complete)
        if payload["complete"]:
            self.assertIsNone(payload["partial_reason"])
            self.assertEqual(
                payload["limit_status"],
                {"hit": False, "kind": None, "limit": None, "used": None},
            )
        else:
            self.assertIsInstance(payload["partial_reason"], str)
            self.assertTrue(payload["partial_reason"])
            status = payload["limit_status"]
            self.assertIs(status["hit"], True)
            self.assertEqual(
                status["limit"],
                {
                    "deadline": 5000,
                    "request_work_bytes": 8388608,
                    "response_bytes": 2097152,
                }[status["kind"]],
            )
            self.assertGreaterEqual(status["used"], 0)
            if status["kind"] != "deadline":
                self.assertLessEqual(status["used"], status["limit"])
        return payload

    def assert_context_error(self, status: int, payload: object, code: str) -> None:
        self.assertIsInstance(payload, dict)
        validate("error", payload)
        self.assertEqual(payload["code"], code)
        self.assertFalse(payload["retryable"])

    def get_json_on(self, port: int, target: str) -> tuple[int, object]:
        status, _headers, body = http_raw(port, "GET", target)
        return status, json.loads(body) if body else None

    def get_file_on(
        self,
        port: int,
        snapshot: str,
        path: str,
        *,
        start_line: int | None = None,
        end_line: int | None = None,
    ) -> tuple[int, object]:
        params: dict[str, object] = {"snapshot_id": snapshot, "path": path}
        if start_line is not None:
            params["start_line"] = start_line
        if end_line is not None:
            params["end_line"] = end_line
        return self.get_json_on(port, "/api/v1/file?" + urllib.parse.urlencode(params))

    def get_xref_on(
        self,
        port: int,
        snapshot: str,
        path: str,
        line: int,
        character: int,
        *,
        origin: str | None = None,
    ) -> tuple[int, object]:
        params: dict[str, object] = {
            "snapshot_id": snapshot,
            "path": path,
            "line": line,
            "character": character,
        }
        if origin is not None:
            params["origin"] = origin
        return self.get_json_on(port, "/api/v1/xref?" + urllib.parse.urlencode(params))

    def post_context_on(
        self, port: int, snapshot: str, items: list[dict]
    ) -> tuple[int, bytes, object]:
        return http_post_json(
            port,
            "/api/v1/context",
            {"snapshot_id": snapshot, "items": items},
        )

    def assert_route_context_parity(
        self,
        port: int,
        snapshot: str,
        item: dict,
        route_status: int,
        route_data: object,
        *,
        raw_file_bytes: bytes | None = None,
        index: int = 0,
        siblings: list[dict] | None = None,
    ) -> dict:
        items = list(siblings or [])
        items.insert(index, item)
        status, raw, batch = self.post_context_on(port, snapshot, items)
        self.assertEqual(status, 200, batch)
        batch = self.assert_context_response(raw, batch, complete=True)
        self.assertTrue(batch["items"][index]["ok"], batch["items"][index])
        self.assertEqual(batch["items"][index]["data"], route_data)
        self.assertEqual(route_status, 200)
        if item["kind"] == "file":
            validate("file", route_data)
            validate("file", batch["items"][index]["data"])
            check_file_data_semantics(route_data, raw_file_bytes)
        else:
            validate("xref", route_data)
            validate("xref", batch["items"][index]["data"])
            check_xref_data_semantics(route_data)
        return batch

    def assert_real_response_mutations(self, real: dict) -> None:
        """Mutate a real HTTP 200 response in both directions (#183)."""
        validator = VALIDATORS["context_response"]
        validator.validate(real)

        def mutated(**updates: object) -> dict:
            payload = copy.deepcopy(real)
            payload.update(updates)
            return payload

        def expect_invalid(label: str, payload: object) -> None:
            with self.assertRaises(ValidationError, msg=label):
                validator.validate(payload)

        for field in list(real):
            bad = copy.deepcopy(real)
            bad.pop(field)
            expect_invalid(f"real missing {field}", bad)
        for extra in ("extra", "error", "data"):
            bad = copy.deepcopy(real)
            bad[extra] = {}
            expect_invalid(f"real extra {extra}", bad)
        for field, value in (
            ("schema_version", 2),
            ("snapshot_id", ""),
            ("complete", "true"),
            ("response_bytes", 0),
            ("response_bytes", 2097153),
            ("work", []),
        ):
            expect_invalid(f"real wrong {field}", mutated(**{field: value}))
        success_index = next(
            index for index, item in enumerate(real["items"]) if item["ok"]
        )
        success_bad = copy.deepcopy(real)
        success_bad["items"][success_index].pop("data")
        expect_invalid("real success missing data", success_bad)
        success_bad = copy.deepcopy(real)
        success_bad["items"][success_index]["data"] = []
        expect_invalid("real success data array", success_bad)
        success_bad = copy.deepcopy(real)
        success_bad["items"][success_index]["error"] = {
            "error": "x",
            "code": "bad_request",
            "retryable": False,
        }
        expect_invalid("real success plus error", success_bad)
        success_bad = copy.deepcopy(real)
        success_bad["items"][success_index]["ok"] = False
        expect_invalid("real success ok false", success_bad)
        error_item = next((item for item in real["items"] if not item["ok"]), None)
        if error_item is not None:
            error_index = error_item["index"]
            error_bad = copy.deepcopy(real)
            error_bad["items"][error_index]["data"] = {}
            expect_invalid("real error plus data", error_bad)
            error_bad = copy.deepcopy(real)
            error_bad["items"][error_index]["error"]["code"] = "made_up"
            expect_invalid("real error enum", error_bad)
            error_bad = copy.deepcopy(real)
            error_bad["items"][error_index]["error"].pop("error")
            expect_invalid("real error missing message", error_bad)
            error_bad = copy.deepcopy(real)
            error_bad["items"][error_index]["ok"] = True
            expect_invalid("real error ok true", error_bad)
        if real["complete"]:
            expect_invalid(
                "real complete true with null-reason incomplete coupling",
                mutated(complete=False),
            )
            skipped_bad = copy.deepcopy(real)
            skipped_bad["work"]["skipped_items"] = 1
            expect_invalid("real complete true skipped_items 1", skipped_bad)
            expect_invalid(
                "real complete true with hit true",
                mutated(
                    limit_status={
                        "hit": True,
                        "kind": "deadline",
                        "limit": 5000,
                        "used": 0,
                    }
                ),
            )
        else:
            expect_invalid(
                "real complete false null partial_reason",
                mutated(partial_reason=None),
            )
            expect_invalid(
                "real complete false hit false",
                mutated(
                    limit_status={
                        "hit": False,
                        "kind": None,
                        "limit": None,
                        "used": None,
                    }
                ),
            )
            bad = copy.deepcopy(real)
            bad["limit_status"]["kind"] = (
                "deadline"
                if real["limit_status"]["kind"] != "deadline"
                else "request_work_bytes"
            )
            expect_invalid("real limit_status kind/limit mismatch", bad)
            if real["limit_status"]["kind"] != "deadline":
                limit = real["limit_status"]["limit"]
                over_used = copy.deepcopy(real)
                over_used["limit_status"]["used"] = limit + 1
                expect_invalid("real limit_status used over cap", over_used)
                at_limit = copy.deepcopy(real)
                at_limit["limit_status"]["used"] = limit
                validator.validate(at_limit)
        budget_bad = copy.deepcopy(real)
        budget_bad["work"]["budget"]["response_bytes"] = 1024
        expect_invalid("real budget constant wrong", budget_bad)
        work_bad = copy.deepcopy(real)
        work_bad["work"].pop("relationships_items_ok")
        expect_invalid("real work missing field", work_bad)

    def test_context_real_tcp_four_kind_batch_parity_dirty_pin_and_limits(self) -> None:
        # Direct route parity for all four kinds on the real fixed B snapshot.
        unicode_query = query_encode(self.unicode_path)
        status, _h, direct_unicode = self.server.get(
            f"/api/v1/file?path={unicode_query}&start_line=0&end_line=2"
            f"&snapshot_id={query_encode(self.snapshot)}"
        )
        self.assertEqual(status, 200, direct_unicode)
        status, _h, direct_utf16 = self.server.get(
            f"/api/v1/file?path=src/utf16.c&start_line=0&end_line=2"
            f"&snapshot_id={query_encode(self.snapshot)}"
        )
        self.assertEqual(status, 200, direct_utf16)
        status, _h, direct_xref = self.server.get(
            f"/api/v1/xref?path=src/a.c&line=2&character={self.helper_char}"
            f"&origin=l1&snapshot_id={query_encode(self.snapshot)}"
        )
        self.assertEqual(status, 200, direct_xref)
        legacy_query = urllib.parse.urlencode(
            {
                "snapshot_id": self.snapshot,
                "symbol_id": self.helper_symbol,
                "limit": 1,
            }
        )
        status, _h, direct_refs_legacy = self.server.get(f"/api/v1/refs?{legacy_query}")
        self.assertEqual(status, 200, direct_refs_legacy)
        self.assertFalse(
            direct_refs_legacy["complete"],
            f"fixture must exercise refs inner partial: {direct_refs_legacy}",
        )
        exact_query = urllib.parse.urlencode(
            {
                "snapshot_id": self.snapshot,
                "symbol_id": self.helper_symbol,
                "limit": 10,
                "exact_path": "src/a.c",
            }
        )
        status, _h, direct_refs_exact = self.server.get(f"/api/v1/refs?{exact_query}")
        self.assertEqual(status, 200, direct_refs_exact)
        rel_a_query = urllib.parse.urlencode(
            {
                "snapshot_id": self.snapshot,
                "symbol_id": self.relationship_source,
                "direction": "outgoing",
                "origin": "origin-A",
                "limit": 20,
            }
        )
        status, _h, direct_rel_a = self.server.get(
            f"/api/v1/relationships?{rel_a_query}"
        )
        self.assertEqual(status, 200, direct_rel_a)
        self.assertGreaterEqual(len(direct_rel_a["edges"]), 1)
        rel_b_query = urllib.parse.urlencode(
            {
                "snapshot_id": self.snapshot,
                "symbol_id": self.relationship_source,
                "direction": "outgoing",
                "origin": "origin-B",
                "limit": 20,
            }
        )
        status, _h, direct_rel_b = self.server.get(
            f"/api/v1/relationships?{rel_b_query}"
        )
        self.assertEqual(status, 200, direct_rel_b)
        self.assertGreaterEqual(len(direct_rel_b["edges"]), 1)

        items = [
            {
                "kind": "file",
                "path": self.unicode_path,
                "start_line": 0,
                "end_line": 2,
            },
            {"kind": "file", "path": "src/utf16.c", "start_line": 0, "end_line": 2},
            {
                "kind": "xref",
                "path": "src/a.c",
                "line": 2,
                "character": self.helper_char,
                "origin": "l1",
            },
            {"kind": "refs", "symbol_id": self.helper_symbol, "limit": 1},
            {
                "kind": "refs",
                "symbol_id": self.helper_symbol,
                "limit": 10,
                "exact_path": "src/a.c",
            },
            {
                "kind": "relationships",
                "symbol_id": self.relationship_source,
                "direction": "outgoing",
                "origin": "origin-A",
                "limit": 20,
            },
            {
                "kind": "relationships",
                "symbol_id": self.relationship_source,
                "direction": "outgoing",
                "origin": "origin-B",
            },
        ]
        legal_request = {"snapshot_id": self.snapshot, "items": items}
        VALIDATORS["context_request"].validate(legal_request)
        status, raw, batch = self.post_context(legal_request)
        self.assertEqual(status, 200, batch)
        batch = self.assert_context_response(raw, batch, complete=True)
        self.assert_real_response_mutations(batch)
        self.assertEqual(batch["snapshot_id"], self.snapshot)
        self.assertFalse(batch["limit_status"]["hit"])
        self.assertEqual(len(batch["items"]), len(items))
        self.assertTrue(all(item["ok"] for item in batch["items"]), batch["items"])
        self.assertEqual(batch["items"][0]["data"], direct_unicode)
        self.assertEqual(batch["items"][1]["data"], direct_utf16)
        self.assertEqual(batch["items"][2]["data"], direct_xref)
        self.assertEqual(batch["items"][3]["data"], direct_refs_legacy)
        self.assertFalse(batch["items"][3]["data"]["complete"])
        self.assertEqual(batch["items"][4]["data"], direct_refs_exact)
        self.assertEqual(batch["items"][5]["data"], direct_rel_a)
        self.assertEqual(batch["items"][6]["data"], direct_rel_b)
        # Dirty worktree / stale A generation are not visible under fixed B pin.
        self.assertNotIn("dirty_marker", json.dumps(batch, ensure_ascii=False))
        self.assertEqual(
            batch["items"][0]["data"]["lines"],
            ["int 中文_marker(void) { return 8; }", ""],
        )
        self.assertEqual(
            batch["items"][2]["data"]["snapshot_id"], self.snapshot
        )
        work = batch["work"]
        self.assertEqual(work["items_requested"], 7)
        self.assertEqual(work["items_processed"], 7)
        self.assertEqual(work["successful_items"], 7)
        self.assertEqual(work["failed_items"], 0)
        self.assertEqual(work["skipped_items"], 0)
        self.assertEqual(work["file_items_ok"], 2)
        self.assertEqual(work["xref_items_ok"], 1)
        self.assertEqual(work["refs_items_ok"], 2)
        self.assertEqual(work["relationships_items_ok"], 2)
        self.assertGreater(work["file_bytes_read"], 0)
        self.assertLessEqual(work["file_bytes_read"], 8388608)

        # Dirty-only file is isolated item-local not_found; dirty content not visible.
        status, raw, dirty_batch = self.post_context(
            {
                "snapshot_id": self.snapshot,
                "items": [
                    {"kind": "file", "path": "src/a.c"},
                    {"kind": "file", "path": "src/dirty_only.c"},
                ],
            }
        )
        self.assertEqual(status, 200, dirty_batch)
        dirty_batch = self.assert_context_response(raw, dirty_batch, complete=True)
        self.assertTrue(dirty_batch["items"][0]["ok"])
        self.assertEqual(
            dirty_batch["items"][0]["data"]["lines"],
            self.a_c_b.split("\n"),
        )
        self.assertFalse(dirty_batch["items"][1]["ok"])
        self.assertEqual(dirty_batch["items"][1]["error"]["code"], "not_found")

        # Raw pin/whitespace boundary and stale A pin.
        for pin, expected_status, code in (
            (self.snapshot_a, 409, "snapshot_mismatch"),
            (f" {self.snapshot}", 409, "snapshot_mismatch"),
            ("  \t", 400, "bad_request"),
            ("", 400, "bad_request"),
        ):
            status, _raw, err = self.post_context(
                {"snapshot_id": pin, "items": [{"kind": "file", "path": "src/a.c"}]}
            )
            self.assertEqual(status, expected_status, (pin, err))
            self.assert_context_error(status, err, code)

        # Schema validator vs real HTTP parity for the exact Rust White_Space
        # trim set: every whitespace-only char (and combinations) is schema
        # invalid and HTTP 400. Non-White_Space U+001C..001F/U+FEFF raw pins
        # are schema-valid request syntax and byte-literally 409 mismatch.
        rust_whitespace = [
            chr(c)
            for c in list(range(0x09, 0x0E))
            + [0x20, 0x85, 0xA0, 0x1680]
            + list(range(0x2000, 0x200B))
            + [0x2028, 0x2029, 0x202F, 0x205F, 0x3000]
        ]
        for ws in rust_whitespace + ["\t \u3000", "\u2000\u200A\u2028"]:
            payload = {
                "snapshot_id": ws,
                "items": [{"kind": "file", "path": "src/a.c"}],
            }
            with self.assertRaises(ValidationError, msg=repr(ws)):
                VALIDATORS["context_request"].validate(payload)
            status, _raw, err = self.post_context(payload)
            self.assertEqual(status, 400, (repr(ws), err))
            self.assert_context_error(status, err, "bad_request")
        for raw_pin in ("\u001c", "\u001d", "\u001e", "\u001f", "\ufeff"):
            payload = {
                "snapshot_id": raw_pin,
                "items": [{"kind": "file", "path": "src/a.c"}],
            }
            VALIDATORS["context_request"].validate(payload)
            status, _raw, err = self.post_context(payload)
            self.assertEqual(status, 409, (repr(raw_pin), err))
            self.assert_context_error(status, err, "snapshot_mismatch")

        # 1 and 16 items boundaries succeed; 17 items request-level 400.
        for count, expect_ok in ((1, True), (16, True), (17, False)):
            payload = {
                "snapshot_id": self.snapshot,
                "items": [{"kind": "file", "path": "src/a.c"}] * count,
            }
            status, raw, body = self.post_context(payload)
            if expect_ok:
                self.assertEqual(status, 200, body)
                body = self.assert_context_response(raw, body, complete=True)
                self.assertEqual(body["work"]["items_requested"], count)
                self.assertEqual(len(body["items"]), count)
            else:
                self.assertEqual(status, 400, body)
                self.assert_context_error(status, body, "bad_request")

    def test_context_real_tcp_item_local_errors_legacy_rejections_and_body_limits(self) -> None:
        items = [
            {"kind": "file", "path": "src/a.c"},
            {"kind": "refs", "symbol_id": self.helper_symbol, "exact_path": None},
            {"kind": "refs", "symbol_id": self.helper_symbol, "exact_path": 5},
            {
                "kind": "refs",
                "symbol_id": self.helper_symbol,
                "exact_path": "src/a.c",
                "limit": "bad",
            },
            {
                "kind": "refs",
                "symbol_id": self.helper_symbol,
                "exact_path": "src/a.c",
                "limit": 0,
            },
            {
                "kind": "refs",
                "symbol_id": self.helper_symbol,
                "exact_path": "src/a.c",
                "offset": None,
            },
            {
                "kind": "refs",
                "symbol_id": self.helper_symbol,
                "exact_path": "src/a.c",
                "limit": 1,
            },
            {"kind": "refs", "symbol_id": self.helper_symbol, "limit": None},
            {"kind": "refs", "symbol_id": self.helper_symbol, "limit": 0},
            {
                "kind": "relationships",
                "symbol_id": self.relationship_source,
                "direction": "sideways",
            },
            {
                "kind": "relationships",
                "symbol_id": self.relationship_source,
                "direction": "outgoing",
                "limit": 0,
            },
            {
                "kind": "relationships",
                "symbol_id": -999999,
                "direction": "outgoing",
            },
            {
                "kind": "xref",
                "path": "src/a.c",
                "line": 9999,
                "character": 0,
            },
            {"kind": "file", "path": "src/missing.c"},
            {"kind": "file", "path": "src/a.c"},
            {"kind": "file", "path": "src/utf16.c"},
        ]
        self.assertEqual(len(items), 16)
        raw_item_local_request = {"snapshot_id": self.snapshot, "items": items}
        VALIDATORS["context_request"].validate(raw_item_local_request)
        status, raw, batch = self.post_context(raw_item_local_request)
        self.assertEqual(status, 200, batch)
        batch = self.assert_context_response(raw, batch, complete=True)
        self.assert_real_response_mutations(batch)
        out = batch["items"]
        self.assertEqual(len(out), 16)
        success_indices = {0, 6, 7, 8, 14, 15}
        for index, item in enumerate(out):
            self.assertEqual(item["index"], index)
            if index in success_indices:
                self.assertTrue(item["ok"], (index, item))
            else:
                self.assertFalse(item["ok"], (index, item))
                self.assertIn(
                    item["error"]["code"], {"bad_request", "not_found"}, item
                )
                self.assertFalse(item["error"]["retryable"])
        self.assertEqual(out[1]["error"]["code"], "bad_request")
        self.assertEqual(out[2]["error"]["code"], "bad_request")
        self.assertEqual(out[3]["error"]["code"], "bad_request")
        self.assertEqual(out[4]["error"]["code"], "bad_request")
        self.assertEqual(out[5]["error"]["code"], "bad_request")
        self.assertEqual(out[9]["error"]["code"], "bad_request")
        self.assertEqual(out[10]["error"]["code"], "bad_request")
        self.assertEqual(out[11]["error"]["code"], "not_found")
        self.assertEqual(out[12]["error"]["code"], "bad_request")
        self.assertEqual(out[13]["error"]["code"], "not_found")
        work = batch["work"]
        self.assertEqual(work["items_requested"], 16)
        self.assertEqual(work["items_processed"], 16)
        self.assertEqual(work["successful_items"], 6)
        self.assertEqual(work["failed_items"], 10)
        self.assertEqual(work["skipped_items"], 0)
        self.assertEqual(work["file_items_ok"], 3)
        self.assertEqual(work["refs_items_ok"], 3)
        self.assertEqual(work["xref_items_ok"], 0)
        self.assertEqual(work["relationships_items_ok"], 0)

        # Content-Type: missing/unsupported -> 415; case-insensitive parameters
        # accepted -> 200 with schema validation.
        valid_body = json.dumps(
            {
                "snapshot_id": self.snapshot,
                "items": [{"kind": "file", "path": "src/a.c"}],
            },
            ensure_ascii=False,
            separators=(",", ":"),
        ).encode("utf-8")
        for content_type in (None, "", "text/plain", "application/json-patch+json"):
            status, _raw, err = self.post_context_raw(
                valid_body, content_type=content_type
            )
            self.assertEqual(status, 415, (content_type, err))
            self.assert_context_error(status, err, "unsupported_media_type")
        status, raw, ok = self.post_context_raw(
            valid_body, content_type="APPLICATION/JSON; charset=UTF-8"
        )
        self.assertEqual(status, 200, ok)
        self.assert_context_response(raw, ok, complete=True)

        # Legacy wrong-type / offset / cursor / unknown fields / malformed
        # shapes are request-level 400 (never item-local 200).
        invalid_requests: list[tuple[str, object]] = [
            ("missing snapshot", {"items": [{"kind": "file", "path": "src/a.c"}]}),
            ("missing items", {"snapshot_id": self.snapshot}),
            (
                "unknown top field",
                {
                    "snapshot_id": self.snapshot,
                    "items": [{"kind": "file", "path": "src/a.c"}],
                    "extra": 1,
                },
            ),
            ("items not array", {"snapshot_id": self.snapshot, "items": {}}),
            ("items empty", {"snapshot_id": self.snapshot, "items": []}),
            (
                "unknown kind",
                {
                    "snapshot_id": self.snapshot,
                    "items": [{"kind": "search", "path": "src/a.c"}],
                },
            ),
            (
                "item unknown field",
                {
                    "snapshot_id": self.snapshot,
                    "items": [{"kind": "file", "path": "src/a.c", "extra": 1}],
                },
            ),
            (
                "legacy refs limit string",
                {
                    "snapshot_id": self.snapshot,
                    "items": [
                        {"kind": "refs", "symbol_id": self.helper_symbol, "limit": "1"}
                    ],
                },
            ),
            (
                "legacy refs limit negative",
                {
                    "snapshot_id": self.snapshot,
                    "items": [
                        {"kind": "refs", "symbol_id": self.helper_symbol, "limit": -1}
                    ],
                },
            ),
            (
                "legacy refs limit float",
                {
                    "snapshot_id": self.snapshot,
                    "items": [
                        {"kind": "refs", "symbol_id": self.helper_symbol, "limit": 1.5}
                    ],
                },
            ),
            (
                "legacy refs offset",
                {
                    "snapshot_id": self.snapshot,
                    "items": [
                        {"kind": "refs", "symbol_id": self.helper_symbol, "offset": 1}
                    ],
                },
            ),
            (
                "refs cursor unknown",
                {
                    "snapshot_id": self.snapshot,
                    "items": [
                        {"kind": "refs", "symbol_id": self.helper_symbol, "cursor": "x"}
                    ],
                },
            ),
            (
                "file start_line string",
                {
                    "snapshot_id": self.snapshot,
                    "items": [
                        {"kind": "file", "path": "src/a.c", "start_line": "0"}
                    ],
                },
            ),
            (
                "xref line string",
                {
                    "snapshot_id": self.snapshot,
                    "items": [
                        {
                            "kind": "xref",
                            "path": "src/a.c",
                            "line": "2",
                            "character": 0,
                        }
                    ],
                },
            ),
            (
                "relationships limit string",
                {
                    "snapshot_id": self.snapshot,
                    "items": [
                        {
                            "kind": "relationships",
                            "symbol_id": self.relationship_source,
                            "direction": "outgoing",
                            "limit": "20",
                        }
                    ],
                },
            ),
        ]
        for label, payload in invalid_requests:
            with self.assertRaises(ValidationError, msg=f"request schema {label}"):
                VALIDATORS["context_request"].validate(payload)
            status, _raw, err = self.post_context(payload)
            self.assertEqual(status, 400, (label, err))
            self.assert_context_error(status, err, "bad_request")
            status, _raw, err = self.post_context_raw(
                json.dumps(payload).encode("utf-8"), content_type="application/json"
            )
            self.assertEqual(status, 400, (label, err))
            self.assert_context_error(status, err, "bad_request")

        # JSON wire lexical boundary not expressible in standard JSON Schema:
        # serde rejects 1.0 for required integer fields while schema treats it
        # as an integral JSON number.
        wire_float = (
            '{"snapshot_id":'
            + json.dumps(self.snapshot)
            + ',"items":[{"kind":"xref","path":"a.c","line":1.0,"character":0}]}'
        ).encode("utf-8")
        status, _raw, err = self.post_context_raw(wire_float)
        self.assertEqual(status, 400, err)
        self.assert_context_error(status, err, "bad_request")

        # Malformed JSON syntax -> request-level 400.
        status, _raw, err = self.post_context_raw(b"{not-json")
        self.assertEqual(status, 400, err)
        self.assert_context_error(status, err, "bad_request")

        # 256 KiB body cap exact boundary: 262144 bytes accepted, 262145 rejected.
        template = json.dumps(
            {
                "snapshot_id": self.snapshot,
                "items": [{"kind": "file", "path": ""}],
            },
            ensure_ascii=False,
            separators=(",", ":"),
        ).encode("utf-8")
        pad = 262144 - len(template)
        self.assertGreater(pad, 0)
        exact_body = template.replace(b'""', b'"' + b"x" * pad + b'"', 1)
        self.assertEqual(len(exact_body), 262144)
        status, raw, body = self.post_context_raw(exact_body)
        self.assertEqual(status, 200, body)
        body = self.assert_context_response(raw, body, complete=True)
        self.assertFalse(body["items"][0]["ok"])
        self.assertEqual(body["items"][0]["error"]["code"], "not_found")
        over_body = exact_body[:-4] + b"x" + exact_body[-4:]
        self.assertEqual(len(over_body), 262145)
        status, _raw, err = self.post_context_raw(over_body)
        self.assertEqual(status, 413, err)
        self.assert_context_error(status, err, "request_too_large")

    def test_context_real_tcp_old_origin_posting_item_errors(self) -> None:
        with XrefServe(self.old_index, self.repo) as old_server:
            snapshot = old_server.snapshot_id()
            self.assertEqual(snapshot, self.snapshot)
            payload = {
                "snapshot_id": snapshot,
                "items": [
                    {"kind": "file", "path": "src/a.c"},
                    {
                        "kind": "refs",
                        "symbol_id": self.helper_symbol,
                        "origin": "origin-A",
                        "exact_path": "src/a.c",
                    },
                    {
                        "kind": "refs",
                        "symbol_id": self.helper_symbol,
                        "origin": "origin-A",
                        "limit": 5,
                    },
                    {
                        "kind": "relationships",
                        "symbol_id": self.relationship_source,
                        "direction": "outgoing",
                        "origin": "origin-A",
                    },
                    {
                        "kind": "relationships",
                        "symbol_id": self.relationship_source,
                        "direction": "outgoing",
                    },
                    {"kind": "file", "path": "src/utf16.c"},
                ],
            }
            request = urllib.request.Request(
                f"http://127.0.0.1:{old_server.port}/api/v1/context",
                data=json.dumps(payload, ensure_ascii=False).encode("utf-8"),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(request, timeout=10) as response:
                status = response.status
                raw = response.read()
                batch = json.loads(raw)
            self.assertEqual(status, 200, batch)
            batch = self.assert_context_response(raw, batch, complete=True)
            out = batch["items"]
            self.assertTrue(out[0]["ok"])
            self.assertFalse(out[1]["ok"])
            self.assertEqual(
                out[1]["error"]["code"], "refs_exact_path_unavailable"
            )
            self.assertFalse(out[1]["error"]["retryable"])
            self.assertTrue(out[2]["ok"], out[2])
            self.assertFalse(out[3]["ok"])
            self.assertEqual(
                out[3]["error"]["code"], "relationship_origin_index_missing"
            )
            self.assertIn("idx_relationships_source_origin", out[3]["error"]["error"])
            self.assertFalse(out[3]["error"]["retryable"])
            self.assertTrue(out[4]["ok"], out[4])
            self.assertTrue(out[5]["ok"])
            self.assertEqual(batch["work"]["items_requested"], 6)
            self.assertEqual(batch["work"]["successful_items"], 4)
            self.assertEqual(batch["work"]["failed_items"], 2)
            self.assertEqual(batch["work"]["refs_items_ok"], 1)
            self.assertEqual(batch["work"]["relationships_items_ok"], 1)

    def test_context_file_xref_real_tcp_parity_matrix_and_oracles(self) -> None:
        snap = self.snapshot
        port = self.port
        commit = self.commit_b

        def utf16_col(line: str, char_index: int) -> int:
            return len(line[:char_index].encode("utf-16-le")) // 2

        def xref_case(
            path: str,
            line: int,
            character: int,
            *,
            origin: str | None = None,
        ) -> dict:
            status, data = self.get_xref_on(
                port, snap, path, line, character, origin=origin
            )
            self.assertEqual(status, 200, (path, line, character, origin, data))
            validate("xref", data)
            check_xref_data_semantics(data)
            item: dict[str, object] = {
                "kind": "xref",
                "path": path,
                "line": line,
                "character": character,
            }
            if origin is not None:
                item["origin"] = origin
            self.assert_route_context_parity(port, snap, item, status, data)
            return data

        file_cases = [
            (self.unicode_path, None, None),
            (self.unicode_path, 0, 1),
            ("src/utf16.c", 0, 2),
            (self.crlf_path, None, None),
            (self.empty_path, None, None),
            (self.empty_path, 0, 0),
            (self.empty_path, 1, 1),
            (self.long_path, None, None),
            (self.long_path, None, 999999),
            (self.long_path, 4998, 5011),
            (self.long_path, 5011, 5011),
        ]
        for path, start_line, end_line in file_cases:
            raw = git_blob(self.repo, commit, path)
            status, data = self.get_file_on(
                port,
                snap,
                path,
                start_line=start_line,
                end_line=end_line,
            )
            self.assertEqual(
                status, 200, (path, start_line, end_line, data)
            )
            validate("file", data)
            check_file_data_semantics(data, raw)
            item: dict[str, object] = {"kind": "file", "path": path}
            if start_line is not None:
                item["start_line"] = start_line
            if end_line is not None:
                item["end_line"] = end_line
            self.assert_route_context_parity(
                port,
                snap,
                item,
                status,
                data,
                raw_file_bytes=raw,
            )

        # Literal Unicode/space/% path xref at a multibyte identifier.
        raw_unicode = git_blob(self.repo, commit, self.unicode_path)
        def_unicode = raw_token_location(
            raw_unicode,
            self.unicode_path,
            0,
            "中文_marker",
            "definition",
            ["l1"],
        )
        data = xref_case(
            self.unicode_path, 0, def_unicode["start_character"] + 1
        )
        self.assertEqual(data["status"], "resolved")
        self.assertFalse(data["via_reference"])
        target = data["targets"][0]
        self.assertEqual(target["name"], "中文_marker")
        self.assertEqual(target["definition"], def_unicode)
        self.assertEqual(target["definitions"], [def_unicode])
        self.assertEqual(target["locations"], [def_unicode])

        # UTF-16 surrogate pair (emoji) shifts UTF-16 columns, not UTF-8 bytes.
        raw_utf16 = git_blob(self.repo, commit, "src/utf16.c")
        def_alpha = raw_token_location(
            raw_utf16,
            "src/utf16.c",
            0,
            "alpha",
            "definition",
            ["l1"],
        )
        self.assertEqual(def_alpha["start_character"], 13)
        self.assertEqual(def_alpha["start_byte"], 15)
        data = xref_case("src/utf16.c", 0, def_alpha["start_character"])
        self.assertEqual(data["status"], "resolved")
        self.assertFalse(data["via_reference"])
        self.assertEqual(data["targets"][0]["definition"], def_alpha)
        utf16_line1 = raw_utf16.decode("utf-8").split("\n")[1]
        ref_char = utf16_col(utf16_line1, utf16_line1.index("alpha")) + 1
        data = xref_case("src/utf16.c", 1, ref_char)
        self.assertEqual(data["status"], "resolved")
        self.assertTrue(data["via_reference"])
        self.assertEqual(data["targets"][0]["definition"], def_alpha)
        data = xref_case("src/utf16.c", 0, 0)
        self.assertEqual(data["status"], "unresolved")
        self.assertFalse(data["via_reference"])
        self.assertIsNone(data["candidate_count"])
        self.assertEqual(data["targets"], [])

        # helper definition/reference + two locations (definition + declaration).
        raw_a_c = git_blob(self.repo, commit, "src/a.c")
        raw_a_h = git_blob(self.repo, commit, "src/a.h")
        def_helper = raw_token_location(
            raw_a_c, "src/a.c", 1, "helper", "definition", ["l1"]
        )
        decl_helper = raw_token_location(
            raw_a_h, "src/a.h", 0, "helper", "declaration", ["l1"]
        )
        data = xref_case(
            "src/a.c", 1, def_helper["start_character"] + 1
        )
        self.assertEqual(data["status"], "resolved")
        self.assertFalse(data["via_reference"])
        self.assertEqual(data["primary_symbol_id"], data["refs_for"])
        target = data["targets"][0]
        self.assertEqual(target["name"], "helper")
        self.assertEqual(target["kind"], "function")
        self.assertEqual(target["role"], "definition")
        self.assertEqual(target["scheme"], "l1")
        self.assertEqual(target["definition"], def_helper)
        self.assertEqual(target["definitions"], [def_helper])
        self.assertCountEqual(target["locations"], [def_helper, decl_helper])
        self.assertEqual(target["location"], bare_location(def_helper))
        self.assertEqual(target["origins"], ["l1"])
        caller_line = self.a_c_b.split("\n")[2]
        helper_ref_char = caller_line.index("helper") + 1
        for origin in (None, "l1", "origin-A", "origin-B", "missing-origin"):
            data = xref_case(
                "src/a.c", 2, helper_ref_char, origin=origin
            )
            self.assertEqual(data["status"], "resolved", origin)
            self.assertTrue(data["via_reference"])
            self.assertEqual(
                data["primary_symbol_id"], data["refs_for"]
            )
            self.assertIsInstance(data["primary_symbol_id"], int)
            target = data["targets"][0]
            self.assertEqual(target["name"], "helper")
            self.assertEqual(target["definition"], def_helper)
            self.assertCountEqual(
                target["locations"], [def_helper, decl_helper]
            )
            self.assertEqual(target["origins"], ["l1"])

        # CRLF raw bytes are kept in file lines; xref trims CR for UTF-16
        # coordinate lookup while raw byte ranges remain exact.
        raw_crlf = git_blob(self.repo, commit, self.crlf_path)
        self.assertEqual(raw_crlf, self.crlf_bytes)
        def_crlf = raw_token_location(
            raw_crlf,
            self.crlf_path,
            0,
            "crlf_marker",
            "definition",
            ["l1"],
        )
        crlf_line1 = raw_crlf.decode("utf-8").split("\n")[1]
        crlf_ref_char = utf16_col(
            crlf_line1, crlf_line1.index("crlf_marker")
        ) + 1
        data = xref_case(self.crlf_path, 1, crlf_ref_char)
        self.assertEqual(data["status"], "resolved")
        self.assertTrue(data["via_reference"])
        self.assertEqual(data["targets"][0]["definition"], def_crlf)

        # Empty file xref has no occurrence.
        data = xref_case(self.empty_path, 0, 0)
        self.assertEqual(data["status"], "unresolved")
        self.assertFalse(data["via_reference"])
        self.assertIsNone(data["candidate_count"])
        self.assertEqual(data["targets"], [])

        # SCIP demo.c definition + origin present/absent/unknown fallback.
        raw_demo = git_blob(self.repo, commit, "src/demo.c")
        for origin, expected_origins in (
            (None, ["origin-A", "origin-B"]),
            ("origin-A", ["origin-A"]),
            ("origin-B", ["origin-B"]),
        ):
            data = xref_case("src/demo.c", 0, 5, origin=origin)
            self.assertEqual(data["status"], "resolved")
            self.assertFalse(data["via_reference"])
            target = data["targets"][0]
            self.assertEqual(target["name"], "cxx . demo/ Source#")
            self.assertEqual(target["scheme"], "scip")
            self.assertEqual(target["role"], "definition")
            self.assertEqual(target["origins"], expected_origins)
            expected_def = raw_token_location(
                raw_demo,
                "src/demo.c",
                0,
                "Source",
                "definition",
                expected_origins,
            )
            self.assertEqual(target["definition"], expected_def)
            self.assertEqual(target["definitions"], [expected_def])
            self.assertEqual(target["locations"], [expected_def])

        # Multiple definitions for one identity: definition=null but definitions
        # and locations have two entries (legal partial-variant control).
        raw_multi = git_blob(self.repo, commit, self.multi_def_path)
        multi_defs = [
            raw_token_location(
                raw_multi,
                self.multi_def_path,
                0,
                "multi_def",
                "definition",
                ["origin-M"],
            ),
            raw_token_location(
                raw_multi,
                self.multi_def_path,
                1,
                "multi_def",
                "definition",
                ["origin-M"],
            ),
        ]
        for origin in (None, "origin-M"):
            data = xref_case(self.multi_def_path, 0, 5, origin=origin)
            self.assertEqual(data["status"], "resolved")
            self.assertFalse(data["via_reference"])
            target = data["targets"][0]
            self.assertIsNone(target["definition"])
            self.assertEqual(target["definitions"], multi_defs)
            self.assertEqual(target["locations"], multi_defs)
            self.assertEqual(target["location"], bare_location(multi_defs[0]))
            self.assertEqual(target["origins"], ["origin-M"])

        # External placeholder target: location=null, role="", empty evidence
        # arrays; still a resolved reference target.
        raw_ext = git_blob(self.repo, commit, self.ext_user_path)
        ext_line = raw_ext.decode("utf-8").split("\n")[0]
        ext_char = utf16_col(ext_line, ext_line.index("external_fn")) + 1
        for origin in (None, "origin-M"):
            data = xref_case(self.ext_user_path, 0, ext_char, origin=origin)
            self.assertEqual(data["status"], "resolved")
            self.assertTrue(data["via_reference"])
            target = data["targets"][0]
            self.assertIsNone(target["location"])
            self.assertEqual(target["role"], "")
            self.assertIsNone(target["definition"])
            self.assertEqual(target["definitions"], [])
            self.assertEqual(target["locations"], [])
            self.assertEqual(target["origins"], ["origin-M"])
            self.assertEqual(target["scheme"], "scip")
            self.assertEqual(target["name"], "cxx . external/ external_fn#")

        # Real C++ overload ambiguity and unresolved zero-candidate reference.
        ambig_line = self.ambig_src.split("\n")[4]
        ambig_char = utf16_col(
            ambig_line, ambig_line.index("add")
        ) + 1
        data = xref_case(self.ambig_path, 4, ambig_char)
        self.assertEqual(data["status"], "ambiguous")
        self.assertTrue(data["via_reference"])
        self.assertIsNone(data["primary_symbol_id"])
        self.assertIsNone(data["refs_for"])
        self.assertEqual(data["candidate_count"], 2)
        self.assertEqual(len(data["targets"]), 2)
        for target in data["targets"]:
            self.assertEqual(target["name"], "add")
            self.assertEqual(len(target["definitions"]), 1)
            self.assertEqual(target["definition"], target["definitions"][0])

        missing_line = self.a_c_b.split("\n")[2]
        missing_char = missing_line.index("missing_name") + 1
        data = xref_case("src/a.c", 2, missing_char)
        self.assertEqual(data["status"], "unresolved")
        self.assertTrue(data["via_reference"])
        self.assertEqual(data["candidate_count"], 0)
        self.assertEqual(data["candidate_count_raw"], 0)
        self.assertEqual(data["targets"], [])

    def test_context_file_xref_real_tcp_generations_errors_partial_and_origins(
        self,
    ) -> None:
        snap_b = self.snapshot
        port_b = self.port
        with XrefServe(self.index_a, self.repo) as server_a:
            snap_a = server_a.snapshot_id()
            self.assertEqual(snap_a, self.snapshot_a)
            raw_same_a = git_blob(self.repo, self.commit_a, self.same_path)
            raw_same_b = git_blob(self.repo, self.commit_b, self.same_path)
            def_same_a = raw_token_location(
                raw_same_a,
                self.same_path,
                0,
                "same_name",
                "definition",
                ["l1"],
            )
            def_same_b = raw_token_location(
                raw_same_b,
                self.same_path,
                1,
                "same_name",
                "definition",
                ["l1"],
            )
            status_a, data_a = self.get_xref_on(
                server_a.port,
                snap_a,
                self.same_path,
                0,
                def_same_a["start_character"] + 1,
            )
            status_b, data_b = self.get_xref_on(
                port_b,
                snap_b,
                self.same_path,
                1,
                def_same_b["start_character"] + 1,
            )
            self.assertEqual(status_a, 200, data_a)
            self.assertEqual(status_b, 200, data_b)
            validate("xref", data_a)
            validate("xref", data_b)
            check_xref_data_semantics(data_a)
            check_xref_data_semantics(data_b)
            self.assertNotEqual(data_a, data_b)
            self.assertEqual(data_a["snapshot_id"], snap_a)
            self.assertEqual(data_b["snapshot_id"], snap_b)
            self.assertEqual(data_a["targets"][0]["name"], "same_name")
            self.assertEqual(data_b["targets"][0]["name"], "same_name")
            self.assertEqual(
                data_a["targets"][0]["definition"], def_same_a
            )
            self.assertEqual(
                data_b["targets"][0]["definition"], def_same_b
            )
            self.assertEqual(len(data_a["targets"][0]["definitions"]), 1)
            for port, snap, item, raw in (
                (
                    server_a.port,
                    snap_a,
                    {
                        "kind": "file",
                        "path": self.same_path,
                    },
                    raw_same_a,
                ),
                (
                    port_b,
                    snap_b,
                    {
                        "kind": "file",
                        "path": self.same_path,
                    },
                    raw_same_b,
                ),
            ):
                status, data = self.get_file_on(port, snap, self.same_path)
                self.assertEqual(status, 200, data)
                validate("file", data)
                check_file_data_semantics(data, raw)
                self.assert_route_context_parity(
                    port,
                    snap,
                    item,
                    status,
                    data,
                    raw_file_bytes=raw,
                )
            # Same-name xref items also round-trip through context on each pin.
            for port, snap, line, expected_def in (
                (
                    server_a.port,
                    snap_a,
                    0,
                    def_same_a,
                ),
                (
                    port_b,
                    snap_b,
                    1,
                    def_same_b,
                ),
            ):
                item = {
                    "kind": "xref",
                    "path": self.same_path,
                    "line": line,
                    "character": expected_def["start_character"] + 1,
                }
                status, data = self.get_xref_on(
                    port,
                    snap,
                    self.same_path,
                    line,
                    expected_def["start_character"] + 1,
                )
                self.assertEqual(status, 200, data)
                self.assertEqual(data["targets"][0]["definition"], expected_def)
                self.assert_route_context_parity(
                    port, snap, item, status, data
                )
            # Wrong pin: typed 409 snapshot_mismatch on GET and context.
            for port, item_snap, wrong_snap in (
                (port_b, snap_b, snap_a),
                (server_a.port, snap_a, snap_b),
            ):
                status, wrong = self.get_xref_on(
                    port,
                    wrong_snap,
                    self.same_path,
                    0,
                    5,
                )
                self.assertEqual(status, 409, wrong)
                validate("error", wrong)
                self.assertEqual(wrong["code"], "snapshot_mismatch")
                status, wrong = self.get_file_on(
                    port, wrong_snap, self.same_path
                )
                self.assertEqual(status, 409, wrong)
                validate("error", wrong)
                self.assertEqual(wrong["code"], "snapshot_mismatch")
                status, _raw, batch_err = self.post_context_on(
                    port,
                    wrong_snap,
                    [
                        {"kind": "file", "path": self.same_path},
                        {
                            "kind": "xref",
                            "path": self.same_path,
                            "line": 0,
                            "character": 5,
                        },
                    ],
                )
                self.assertEqual(status, 409, batch_err)
                validate("error", batch_err)
                self.assertEqual(batch_err["code"], "snapshot_mismatch")
                self.assertFalse(batch_err["retryable"])
                self.assertEqual(item_snap, self.get_json_on(port, "/api/v1/stats")[1]["snapshot_id"])
            # Dirty worktree + future untracked content never appears in fixed
            # A/B snapshots; raw Git blobs remain the oracle.
            for port, snap, commit in (
                (server_a.port, snap_a, self.commit_a),
                (port_b, snap_b, self.commit_b),
            ):
                raw = git_blob(self.repo, commit, "src/a.c")
                status, data = self.get_file_on(port, snap, "src/a.c")
                self.assertEqual(status, 200, data)
                check_file_data_semantics(data, raw)
                joined = "\n".join(data["lines"])
                self.assertNotIn("dirty_marker", joined)
                status, missing = self.get_file_on(
                    port, snap, "src/dirty_only.c"
                )
                self.assertEqual(status, 404, missing)
                validate("error", missing)
                self.assertEqual(missing["code"], "not_found")
                status, raw_batch, batch = self.post_context_on(
                    port,
                    snap,
                    [
                        {"kind": "file", "path": "src/a.c"},
                        {"kind": "file", "path": "src/dirty_only.c"},
                    ],
                )
                self.assertEqual(status, 200, batch)
                batch = self.assert_context_response(
                    raw_batch, batch, complete=True
                )
                self.assertTrue(batch["items"][0]["ok"])
                self.assertFalse(batch["items"][1]["ok"])
                self.assertEqual(
                    batch["items"][1]["error"]["code"], "not_found"
                )
                self.assertNotIn("data", batch["items"][1])

        # Item-local file/xref errors stay in the item error branch while
        # valid siblings (including refs/relationships object-only data) remain.
        items = [
            {"kind": "file", "path": "src/a.c"},
            {
                "kind": "xref",
                "path": "src/a.c",
                "line": 2,
                "character": self.helper_char,
            },
            {"kind": "file", "path": "src/a.c", "start_line": 9999},
            {"kind": "file", "path": "src/a.c", "start_line": 3, "end_line": 1},
            {"kind": "file", "path": "src/missing.c"},
            {
                "kind": "xref",
                "path": "src/a.c",
                "line": 9999,
                "character": 0,
            },
            {
                "kind": "xref",
                "path": "src/missing.c",
                "line": 0,
                "character": 0,
            },
            {
                "kind": "xref",
                "path": "src/a.c",
                "line": 2,
                "character": self.helper_char,
                "origin": "missing-origin",
            },
            {"kind": "refs", "symbol_id": self.helper_symbol, "limit": 1},
            {
                "kind": "relationships",
                "symbol_id": self.relationship_source,
                "direction": "outgoing",
                "origin": "origin-A",
                "limit": 20,
            },
            {
                "kind": "file",
                "path": self.empty_path,
                "start_line": 1,
                "end_line": 1,
            },
            {
                "kind": "xref",
                "path": self.empty_path,
                "line": 0,
                "character": 0,
            },
        ]
        status, raw, batch = self.post_context_on(
            port_b, snap_b, items
        )
        self.assertEqual(status, 200, batch)
        batch = self.assert_context_response(raw, batch, complete=True)
        failed_indices = {2, 3, 4, 5, 6}
        success_indices = set(range(len(items))) - failed_indices
        self.assertEqual(
            batch["work"]["successful_items"], len(success_indices)
        )
        self.assertEqual(batch["work"]["failed_items"], len(failed_indices))
        self.assertEqual(batch["work"]["file_items_ok"], 2)
        self.assertEqual(batch["work"]["xref_items_ok"], 3)
        self.assertEqual(batch["work"]["refs_items_ok"], 1)
        self.assertEqual(batch["work"]["relationships_items_ok"], 1)
        self.assertEqual(batch["response_bytes"], len(raw))
        for index, item in enumerate(batch["items"]):
            self.assertEqual(item["index"], index)
            if index in success_indices:
                self.assertTrue(item["ok"], item)
                self.assertIsInstance(item["data"], dict)
                if item["kind"] == "file":
                    validate("file", item["data"])
                elif item["kind"] == "xref":
                    validate("xref", item["data"])
                    check_xref_data_semantics(item["data"])
            else:
                self.assertFalse(item["ok"], item)
                self.assertNotIn("data", item)
                validate("context_item_error", item["error"])
                self.assertIn(
                    item["error"]["code"], {"bad_request", "not_found"}
                )
                self.assertFalse(item["error"]["retryable"])
        self.assertEqual(batch["items"][4]["error"]["code"], "not_found")
        self.assertEqual(batch["items"][6]["error"]["code"], "not_found")
        for index in (2, 3, 5):
            self.assertEqual(
                batch["items"][index]["error"]["code"], "bad_request"
            )

        # Old index missing origin-posting tables: point xref still succeeds
        # (it has no dependency on ref_origin_occurrence_keys); refs/relationship
        # origin errors stay item-local and preserve valid xref/file siblings.
        with XrefServe(self.old_index, self.repo) as old_server:
            snap_old = old_server.snapshot_id()
            self.assertEqual(snap_old, snap_b)
            status, old_xref = self.get_xref_on(
                old_server.port,
                snap_old,
                "src/a.c",
                2,
                self.helper_char,
                origin="origin-A",
            )
            self.assertEqual(status, 200, old_xref)
            validate("xref", old_xref)
            check_xref_data_semantics(old_xref)
            self.assert_route_context_parity(
                old_server.port,
                snap_old,
                {
                    "kind": "xref",
                    "path": "src/a.c",
                    "line": 2,
                    "character": self.helper_char,
                    "origin": "origin-A",
                },
                status,
                old_xref,
            )
            status, raw_old, old_batch = self.post_context_on(
                old_server.port,
                snap_old,
                [
                    {
                        "kind": "xref",
                        "path": "src/a.c",
                        "line": 2,
                        "character": self.helper_char,
                    },
                    {
                        "kind": "refs",
                        "symbol_id": self.helper_symbol,
                        "origin": "origin-A",
                        "exact_path": "src/a.c",
                    },
                    {
                        "kind": "relationships",
                        "symbol_id": self.relationship_source,
                        "direction": "outgoing",
                        "origin": "origin-A",
                    },
                    {"kind": "file", "path": "src/utf16.c"},
                ],
            )
            self.assertEqual(status, 200, old_batch)
            old_batch = self.assert_context_response(
                raw_old, old_batch, complete=True
            )
            self.assertTrue(old_batch["items"][0]["ok"])
            self.assertTrue(old_batch["items"][3]["ok"])
            self.assertFalse(old_batch["items"][1]["ok"])
            self.assertEqual(
                old_batch["items"][1]["error"]["code"],
                "refs_exact_path_unavailable",
            )
            self.assertFalse(old_batch["items"][2]["ok"])
            self.assertEqual(
                old_batch["items"][2]["error"]["code"],
                "relationship_origin_index_missing",
            )
            validate("context_item_error", old_batch["items"][1]["error"])
            validate("context_item_error", old_batch["items"][2]["error"])
            validate("xref", old_batch["items"][0]["data"])

        # Real HTTP controls for candidates_truncated=true (legitimate partial
        # production evidence) and unsupported status via copied snapshot DB.
        with XrefServe(self.edge_index, self.repo) as edge_server:
            snap_edge = edge_server.snapshot_id()
            self.assertEqual(snap_edge, snap_b)
            status, edge_helper = self.get_xref_on(
                edge_server.port,
                snap_edge,
                "src/a.c",
                2,
                self.helper_char,
            )
            self.assertEqual(status, 200, edge_helper)
            validate("xref", edge_helper)
            check_xref_data_semantics(edge_helper)
            self.assertEqual(edge_helper["status"], "resolved")
            self.assertTrue(edge_helper["candidates_truncated"])
            self.assert_route_context_parity(
                edge_server.port,
                snap_edge,
                {
                    "kind": "xref",
                    "path": "src/a.c",
                    "line": 2,
                    "character": self.helper_char,
                },
                status,
                edge_helper,
            )
            missing_line = self.a_c_b.split("\n")[2]
            missing_char = missing_line.index("missing_name") + 1
            status, edge_missing = self.get_xref_on(
                edge_server.port,
                snap_edge,
                "src/a.c",
                2,
                missing_char,
            )
            self.assertEqual(status, 200, edge_missing)
            validate("xref", edge_missing)
            check_xref_data_semantics(edge_missing)
            self.assertEqual(edge_missing["status"], "unsupported")
            self.assertTrue(edge_missing["via_reference"])
            self.assertEqual(edge_missing["candidate_count"], 0)
            self.assertEqual(edge_missing["targets"], [])
            self.assertIsNone(edge_missing["primary_symbol_id"])
            self.assert_route_context_parity(
                edge_server.port,
                snap_edge,
                {
                    "kind": "xref",
                    "path": "src/a.c",
                    "line": 2,
                    "character": missing_char,
                },
                status,
                edge_missing,
            )

    def test_context_file_xref_schema_mutations_and_wrapper_invariants(self) -> None:
        snap = self.snapshot
        port = self.port
        raw_long = git_blob(self.repo, self.commit_b, self.long_path)
        status, file_sample = self.get_file_on(
            port, snap, self.long_path, start_line=4998, end_line=5011
        )
        self.assertEqual(status, 200, file_sample)
        validate("file", file_sample)
        check_file_data_semantics(file_sample, raw_long)
        status, file_empty = self.get_file_on(port, snap, self.empty_path)
        self.assertEqual(status, 200, file_empty)
        validate("file", file_empty)
        check_file_data_semantics(
            file_empty, git_blob(self.repo, self.commit_b, self.empty_path)
        )
        status, file_empty_tail = self.get_file_on(
            port, snap, self.long_path, start_line=5011, end_line=5011
        )
        self.assertEqual(status, 200, file_empty_tail)
        validate("file", file_empty_tail)
        check_file_data_semantics(file_empty_tail, raw_long)

        helper_line = self.a_c_b.split("\n")[2]
        helper_char = helper_line.index("helper") + 1
        missing_char = helper_line.index("missing_name") + 1
        ambig_line = self.ambig_src.split("\n")[4]
        ambig_char = len(
            ambig_line[: ambig_line.index("add")].encode("utf-16-le")
        ) // 2 + 1
        ext_line = "int ext_user(void) { return external_fn(); }"
        ext_char = ext_line.index("external_fn") + 1
        _, xref_multi = self.get_xref_on(
            port, snap, "src/a.c", 2, helper_char
        )
        _, xref_ndef = self.get_xref_on(port, snap, self.multi_def_path, 0, 5)
        _, xref_ext = self.get_xref_on(
            port, snap, self.ext_user_path, 0, ext_char, origin="origin-M"
        )
        _, xref_ambig = self.get_xref_on(port, snap, self.ambig_path, 4, ambig_char)
        _, xref_unres = self.get_xref_on(port, snap, "src/a.c", 2, missing_char)
        _, xref_empty = self.get_xref_on(port, snap, "src/utf16.c", 0, 0)
        for label, data in (
            ("helper ref", xref_multi),
            ("multi definition", xref_ndef),
            ("external", xref_ext),
            ("ambiguous", xref_ambig),
            ("unresolved ref", xref_unres),
            ("no occurrence", xref_empty),
        ):
            validate("xref", data)
            check_xref_data_semantics(data)
            self.assertTrue(data, label)

        fv = VALIDATORS["file"]
        xv = VALIDATORS["xref"]
        cv = VALIDATORS["context_response"]

        def invalid(validator, payload: object, label: str) -> None:
            with self.assertRaises(ValidationError, msg=label):
                validator.validate(payload)

        def accept(validator, payload: object, label: str) -> None:
            try:
                validator.validate(payload)
            except ValidationError as error:
                raise AssertionError(f"{label}: {error}") from error

        # Legal empty/tail file controls remain valid.
        accept(fv, file_empty, "empty file default window")
        accept(fv, file_empty_tail, "empty EOF tail window")

        def file_mut(**updates: object) -> dict:
            payload = copy.deepcopy(file_sample)
            payload.update(updates)
            return payload

        for field in list(file_sample):
            bad = copy.deepcopy(file_sample)
            bad.pop(field)
            invalid(fv, bad, f"file missing {field}")
        for extra in ("extra", "status", "budget", "error", "items"):
            bad = copy.deepcopy(file_sample)
            bad[extra] = 1
            invalid(fv, bad, f"file extra {extra}")
        for field, value in (
            ("snapshot_id", ""),
            ("snapshot_id", 1),
            ("snapshot_id", None),
            ("path", 1),
            ("path", None),
            ("lang", 1),
            ("lang", None),
            ("encoding", "utf-8"),
            ("encoding", None),
            ("start_line", -1),
            ("start_line", 1.5),
            ("start_line", "0"),
            ("start_line", True),
            ("start_line", None),
            ("end_line", -1),
            ("end_line", None),
            ("total_lines", -1),
            ("total_lines", False),
            ("total_lines", 1.5),
            ("lines", "x"),
            ("lines", {}),
            ("lines", None),
            ("lines", [1]),
            ("lines", [None]),
        ):
            invalid(fv, file_mut(**{field: value}), f"file wrong {field}={value!r}")

        # Cross-field file invariants not expressible in JSON Schema.
        for label, bad in (
            ("file end < start", file_mut(start_line=5, end_line=4)),
            ("file end > total", file_mut(end_line=5012)),
            ("file lines length mismatch", file_mut(lines=file_sample["lines"][:-1])),
            (
                "file lines content mismatch",
                file_mut(lines=["wrong"] + file_sample["lines"][1:]),
            ),
            ("file raw blob mismatch", file_mut(total_lines=1)),
        ):
            if label == "file raw blob mismatch":
                with self.assertRaises(AssertionError, msg=label):
                    check_file_data_semantics(bad, raw_long)
            else:
                with self.assertRaises(AssertionError, msg=label):
                    check_file_data_semantics(
                        bad,
                        raw_long if label != "file raw blob mismatch" else b"x\n",
                    )

        # Xref top-level mutations.
        for field in list(xref_multi):
            bad = copy.deepcopy(xref_multi)
            bad.pop(field)
            invalid(xv, bad, f"xref missing {field}")
        for extra in ("extra", "partial", "budget", "snapshot", "items", "error"):
            bad = copy.deepcopy(xref_multi)
            bad[extra] = 1
            invalid(xv, bad, f"xref extra {extra}")

        def xref_mut(base: dict, **updates: object) -> dict:
            payload = copy.deepcopy(base)
            payload.update(updates)
            return payload

        for field, value in (
            ("snapshot_id", ""),
            ("snapshot_id", 1),
            ("snapshot_id", None),
            ("status", "made_up"),
            ("status", None),
            ("status", 1),
            ("primary_symbol_id", None),
            ("primary_symbol_id", "1"),
            ("primary_symbol_id", 0),
            ("primary_symbol_id", -1),
            ("primary_symbol_id", 9223372036854775808),
            ("refs_for", None),
            ("refs_for", "1"),
            ("refs_for", -1),
            ("refs_endpoint", "/api/v1/xrefs"),
            ("refs_endpoint", None),
            ("via_reference", "true"),
            ("via_reference", None),
            ("candidate_count", -1),
            ("candidate_count", 1.5),
            ("candidate_count", "1"),
            ("candidate_count", None),
            ("candidate_count", 4294967296),
            ("candidate_count_raw", -1),
            ("candidate_count_raw", None),
            ("candidate_count_raw", True),
            ("candidate_count_raw", 4294967296),
            ("candidates_truncated", "false"),
            ("candidates_truncated", 1),
            ("candidates_truncated", None),
        ):
            invalid(
                xv,
                xref_mut(xref_multi, **{field: value}),
                f"xref wrong {field}={value!r}",
            )
        for label, payload in (
            (
                "ambiguous with primary",
                xref_mut(xref_ambig, primary_symbol_id=1),
            ),
            ("ambiguous with refs_for", xref_mut(xref_ambig, refs_for=1)),
            (
                "unresolved with target",
                xref_mut(
                    xref_unres,
                    targets=[copy.deepcopy(xref_multi["targets"][0])],
                ),
            ),
            (
                "unresolved ref mode with null count",
                xref_mut(
                    xref_unres,
                    candidate_count=None,
                    candidate_count_raw=None,
                ),
            ),
            (
                "via_reference false truncated true",
                xref_mut(
                    xref_ndef, candidates_truncated=True
                ),
            ),
            (
                "via_reference false unsupported",
                xref_mut(xref_ndef, status="unsupported"),
            ),
            (
                "resolved empty targets",
                xref_mut(xref_ndef, targets=[]),
            ),
            (
                "resolved ref mode empty targets",
                xref_mut(xref_multi, targets=[]),
            ),
            (
                "via_reference true null candidate_count",
                xref_mut(xref_multi, candidate_count=None),
            ),
            (
                "via_reference true null raw count",
                xref_mut(xref_multi, candidate_count_raw=None),
            ),
            (
                "ambiguous zero count with nonempty targets",
                xref_mut(
                    xref_multi,
                    status="ambiguous",
                    primary_symbol_id=None,
                    refs_for=None,
                    candidate_count=0,
                    candidate_count_raw=0,
                ),
            ),
            (
                "ambiguous positive count with empty targets",
                xref_mut(
                    copy.deepcopy(xref_ambig),
                    targets=[],
                    candidate_count=1,
                    candidate_count_raw=1,
                ),
            ),
        ):
            invalid(xv, payload, label)
        accept(xv, xref_empty, "legal no-occurrence unresolved")
        accept(xv, xref_ndef, "legal multi-definition resolved")
        accept(xv, xref_ambig, "legal ambiguous")
        accept(xv, xref_ext, "legal external")
        unsupported_control = copy.deepcopy(xref_unres)
        unsupported_control["status"] = "unsupported"
        accept(xv, unsupported_control, "legal unsupported control")
        ambiguous_zero = copy.deepcopy(xref_unres)
        ambiguous_zero["status"] = "ambiguous"
        accept(xv, ambiguous_zero, "legal ambiguous zero-candidate control")
        check_xref_data_semantics(ambiguous_zero)
        invalid(
            xv,
            xref_mut(unsupported_control, candidate_count=1),
            "unsupported nonzero candidate_count",
        )
        invalid(
            xv,
            xref_mut(
                unsupported_control,
                targets=[copy.deepcopy(xref_multi["targets"][0])],
            ),
            "unsupported with targets",
        )

        # Target (15 closed fields) and variant/coupling mutations.
        base_target = xref_multi["targets"][0]

        def with_target(target: dict, base: dict | None = None) -> dict:
            payload = copy.deepcopy(base or xref_multi)
            payload["targets"][0] = target
            return payload

        target_fields = [
            "symbol_id",
            "rank",
            "confidence",
            "confidence_scope",
            "name",
            "kind",
            "role",
            "scheme",
            "raw_symbol",
            "location",
            "definition",
            "definitions",
            "locations",
            "via",
            "origins",
        ]
        for field in target_fields:
            target = copy.deepcopy(base_target)
            target.pop(field)
            invalid(xv, with_target(target), f"target missing {field}")
        target = copy.deepcopy(base_target)
        target["extra"] = 1
        invalid(xv, with_target(target), "target extra field")
        for field, value in (
            ("symbol_id", 0),
            ("symbol_id", -1),
            ("symbol_id", 1.5),
            ("symbol_id", "1"),
            ("symbol_id", None),
            ("symbol_id", 9223372036854775808),
            ("rank", -1),
            ("rank", 1.5),
            ("rank", "0"),
            ("rank", None),
            ("confidence", "exact"),
            ("confidence", "current"),
            ("confidence", None),
            ("confidence_scope", "unknown"),
            ("confidence_scope", None),
            ("name", 1),
            ("name", None),
            ("kind", 1),
            ("kind", None),
            ("scheme", 1),
            ("scheme", None),
            ("raw_symbol", 1),
            ("raw_symbol", None),
            ("role", "reference"),
            ("role", 1),
            ("role", None),
            ("via", "other"),
            ("via", 1),
            ("via", {}),
            ("origins", "l1"),
            ("origins", [1]),
            ("origins", ["l1", "l1"]),
            ("location", []),
            ("location", "x"),
            ("definition", []),
            ("definition", "x"),
            ("definitions", {}),
            ("locations", {}),
        ):
            target = copy.deepcopy(base_target)
            target[field] = value
            invalid(
                xv,
                with_target(target),
                f"target wrong {field}={value!r}",
            )
        # location=null requires role="" and location object requires role in
        # definition/declaration.
        target = copy.deepcopy(base_target)
        target["location"] = None
        invalid(xv, with_target(target), "location null with nonempty role")
        target = copy.deepcopy(base_target)
        target["role"] = ""
        invalid(xv, with_target(target), "location object with empty role")
        # location object mutations (7 closed fields).
        for field in list(base_target["location"]):
            target = copy.deepcopy(base_target)
            target["location"].pop(field)
            invalid(xv, with_target(target), f"location missing {field}")
        target = copy.deepcopy(base_target)
        target["location"]["extra"] = 1
        invalid(xv, with_target(target), "location extra field")
        for field in list(base_target["location"]):
            if field == "path":
                for value in (1, None):
                    target = copy.deepcopy(base_target)
                    target["location"][field] = value
                    invalid(xv, with_target(target), f"location path {value!r}")
            else:
                for value in (-1, 1.5, "0", None, 4294967296):
                    target = copy.deepcopy(base_target)
                    target["location"][field] = value
                    invalid(
                        xv,
                        with_target(target),
                        f"location {field}={value!r}",
                    )
        # Evidence location (definitions/locations) 11-field mutations.
        for container in ("definitions", "locations"):
            for field in list(base_target[container][0]):
                target = copy.deepcopy(base_target)
                target[container][0].pop(field)
                invalid(
                    xv,
                    with_target(target),
                    f"{container} item missing {field}",
                )
            target = copy.deepcopy(base_target)
            target[container][0]["extra"] = 1
            invalid(
                xv, with_target(target), f"{container} item extra field"
            )
            for field, value in (
                ("role", "other"),
                ("origins", []),
                ("origins", ["l1", "l1"]),
                ("origins", [1]),
                ("origins", "l1"),
                ("confidence", "exact"),
                ("confidence", None),
                ("confidence_scope", "other"),
                ("confidence_scope", None),
                ("path", None),
                ("start_byte", -1),
                ("end_byte", 1.5),
                ("start_line", "0"),
                ("start_character", None),
                ("end_line", 4294967296),
                ("end_character", -1),
            ):
                target = copy.deepcopy(base_target)
                target[container][0][field] = value
                invalid(
                    xv,
                    with_target(target),
                    f"{container} item {field}={value!r}",
                )
        target = copy.deepcopy(base_target)
        target["definitions"][0]["role"] = "declaration"
        invalid(
            xv, with_target(target), "definition item role declaration"
        )
        # definition <-> definitions 1:1 coupling, preserving empty/multi
        # definitions with definition=null as legal controls.
        target = copy.deepcopy(base_target)
        target["definitions"] = []
        invalid(xv, with_target(target), "definition object with empty definitions")
        target = copy.deepcopy(base_target)
        target["definitions"] = [
            copy.deepcopy(target["definitions"][0]),
            copy.deepcopy(target["definitions"][0]),
        ]
        invalid(
            xv,
            with_target(target),
            "definition object with two definitions",
        )
        target = copy.deepcopy(xref_ndef["targets"][0])
        target["definition"] = copy.deepcopy(target["definitions"][0])
        invalid(
            xv,
            with_target(target, xref_ndef),
            "two definitions with nonnull definition",
        )
        target = copy.deepcopy(xref_ndef["targets"][0])
        target["definitions"] = [copy.deepcopy(target["definitions"][0])]
        invalid(
            xv,
            with_target(target, xref_ndef),
            "one definition with null definition",
        )
        target = copy.deepcopy(base_target)
        target["definition"] = None
        invalid(
            xv,
            with_target(target),
            "one definitions with null definition",
        )
        target = copy.deepcopy(base_target)
        target["definitions"] = []
        target["definition"] = None
        invalid(
            xv,
            with_target(target),
            "definition location with empty definitions and null definition",
        )
        bad_definitions = with_target(target)
        with self.assertRaises(AssertionError):
            check_xref_data_semantics(bad_definitions)
        target = copy.deepcopy(base_target)
        target["locations"] = [
            location
            for location in target["locations"]
            if location["role"] != "definition"
        ]
        invalid(
            xv,
            with_target(target),
            "definitions present without definition location",
        )
        # definitions/locations maxItems 4096 static bound.
        target = copy.deepcopy(xref_ndef["targets"][0])
        target["definitions"] = [
            copy.deepcopy(target["definitions"][0]) for _ in range(4097)
        ]
        invalid(
            xv,
            with_target(target, xref_ndef),
            "definitions over 4096 maxItems",
        )
        # Legal positive variants: via, scope, declaration evidence role.
        target = copy.deepcopy(base_target)
        target["via"] = "l1+scip"
        accept(xv, with_target(target), "legal via l1+scip")
        target = copy.deepcopy(base_target)
        target["confidence_scope"] = "import"
        accept(xv, with_target(target), "legal confidence_scope import")
        target = copy.deepcopy(base_target)
        target["locations"] = [target["locations"][1]]
        target["definitions"] = []
        target["definition"] = None
        target["role"] = "declaration"
        accept(xv, with_target(target), "legal declaration-only evidence")

        # Cross-field xref invariants not expressible in JSON Schema: primary
        # identity membership, unique target ids, strict definitions ==
        # locations filter (order/content), refs_for==primary_symbol_id,
        # definition==definitions[0], coordinate ordering.
        bad = copy.deepcopy(xref_multi)
        bad["refs_for"] = bad["primary_symbol_id"] + 1
        with self.assertRaises(AssertionError):
            check_xref_data_semantics(bad)
        bad = copy.deepcopy(xref_multi)
        bad["primary_symbol_id"] = 101
        bad["refs_for"] = 101
        with self.assertRaises(AssertionError):
            check_xref_data_semantics(bad)
        bad = copy.deepcopy(xref_ambig)
        bad["targets"][0]["symbol_id"] = bad["targets"][1]["symbol_id"]
        with self.assertRaises(AssertionError):
            check_xref_data_semantics(bad)
        bad = copy.deepcopy(xref_multi)
        bad["targets"][0]["definition"]["path"] = "src/other.c"
        with self.assertRaises(AssertionError):
            check_xref_data_semantics(bad)
        bad = copy.deepcopy(xref_multi)
        extra_definition = copy.deepcopy(
            bad["targets"][0]["definitions"][0]
        )
        extra_definition["path"] = "src/other.c"
        bad["targets"][0]["definitions"].append(extra_definition)
        with self.assertRaises(AssertionError):
            check_xref_data_semantics(bad)
        bad = copy.deepcopy(xref_ndef)
        bad["targets"][0]["definitions"].reverse()
        with self.assertRaises(AssertionError):
            check_xref_data_semantics(bad)
        bad = copy.deepcopy(xref_ndef)
        extra_definition = copy.deepcopy(
            bad["targets"][0]["definitions"][0]
        )
        extra_definition["path"] = "src/other.c"
        bad["targets"][0]["definitions"].append(extra_definition)
        with self.assertRaises(AssertionError):
            check_xref_data_semantics(bad)
        bad = copy.deepcopy(xref_multi)
        bad.update(
            status="ambiguous",
            primary_symbol_id=None,
            refs_for=None,
            candidate_count=0,
            candidate_count_raw=0,
        )
        invalid(xv, bad, "ambiguous zero count with nonempty targets schema")
        with self.assertRaises(AssertionError):
            check_xref_data_semantics(bad)
        bad = copy.deepcopy(xref_multi)
        location = bad["targets"][0]["location"]
        location["start_byte"] = location["end_byte"] + 1
        with self.assertRaises(AssertionError):
            check_xref_data_semantics(bad)

        # Context response wrapper: file/xref nested schema is referenced only
        # for ok=true; refs/relationships stay object-only; item error stays
        # unchanged and exclusive.
        status, raw_file_batch, batch_file = self.post_context_on(
            port, snap, [{"kind": "file", "path": self.crlf_path}]
        )
        self.assertEqual(status, 200, batch_file)
        validate("context_response", batch_file)
        validate("file", batch_file["items"][0]["data"])
        status, raw_xref_batch, batch_xref = self.post_context_on(
            port,
            snap,
            [
                {
                    "kind": "xref",
                    "path": "src/a.c",
                    "line": 2,
                    "character": helper_char,
                }
            ],
        )
        self.assertEqual(status, 200, batch_xref)
        validate("context_response", batch_xref)
        validate("xref", batch_xref["items"][0]["data"])
        for label, mutate_batch in (
            (
                "nested file wrong encoding",
                lambda b: b["items"][0]["data"].update(encoding="utf-8"),
            ),
            (
                "nested file missing lines",
                lambda b: b["items"][0]["data"].pop("lines"),
            ),
            (
                "nested file extra field",
                lambda b: b["items"][0]["data"].update(extra=1),
            ),
            (
                "nested file empty object",
                lambda b: b["items"][0].update(data={}),
            ),
            (
                "nested file negative start",
                lambda b: b["items"][0]["data"].update(start_line=-1),
            ),
        ):
            bad = copy.deepcopy(batch_file)
            mutate_batch(bad)
            invalid(cv, bad, label)
        for label, mutate_batch in (
            (
                "nested xref invalid status",
                lambda b: b["items"][0]["data"].update(status="made_up"),
            ),
            (
                "nested xref resolved null primary",
                lambda b: b["items"][0]["data"].update(primary_symbol_id=None),
            ),
            (
                "nested xref target missing name",
                lambda b: b["items"][0]["data"]["targets"][0].pop("name"),
            ),
            (
                "nested xref target extra field",
                lambda b: b["items"][0]["data"]["targets"][0].update(extra=1),
            ),
            (
                "nested xref empty object",
                lambda b: b["items"][0].update(data={}),
            ),
            (
                "nested xref wrong target coordinate",
                lambda b: b["items"][0]["data"]["targets"][0]["location"].update(
                    start_line=-1
                ),
            ),
        ):
            bad = copy.deepcopy(batch_xref)
            mutate_batch(bad)
            invalid(cv, bad, label)
        for kind, data in (
            ("refs", {}),
            ("relationships", {"any": {"nested": [1, 2, 3]}}),
        ):
            bad = copy.deepcopy(batch_xref)
            bad["items"][0]["kind"] = kind
            bad["items"][0]["data"] = data
            accept(cv, bad, f"{kind} object-only positive")
            for bad_data in ([], None, "x"):
                bad = copy.deepcopy(batch_xref)
                bad["items"][0]["kind"] = kind
                bad["items"][0]["data"] = bad_data
                invalid(cv, bad, f"{kind} nonobject {bad_data!r}")

        status, raw_err_batch, batch_err = self.post_context_on(
            port,
            snap,
            [
                {"kind": "file", "path": "src/a.c"},
                {"kind": "file", "path": "src/missing.c"},
                {
                    "kind": "xref",
                    "path": "src/a.c",
                    "line": 9999,
                    "character": 0,
                },
            ],
        )
        self.assertEqual(status, 200, batch_err)
        validate("context_response", batch_err)
        validate("file", batch_err["items"][0]["data"])
        for index in (1, 2):
            self.assertFalse(batch_err["items"][index]["ok"])
            self.assertNotIn("data", batch_err["items"][index])
            validate("context_item_error", batch_err["items"][index]["error"])
        bad = copy.deepcopy(batch_err)
        bad["items"][1]["data"] = {}
        invalid(cv, bad, "error item with data")
        bad = copy.deepcopy(batch_err)
        bad["items"][2]["ok"] = True
        invalid(cv, bad, "xitem error ok true")
        self.assertFalse(SCHEMAS["context_item_error"]["additionalProperties"])
        self.assertEqual(
            set(SCHEMAS["context_item_error"]["required"]),
            {"error", "code", "retryable"},
        )

    @unittest.skipUnless(BINARY.exists(), f"missing xref binary: {BINARY}")
    def test_context_real_tcp_work_and_response_caps_distinct_from_router_deadline(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            corpus = root / "corpus"
            corpus.mkdir()
            big_size = 4_300_000
            big_text = ("0123456789" * 10 + "\n") * (big_size // 101 + 1)
            big_bytes = big_text.encode("utf-8")[:big_size]
            # Keep valid UTF-8/newline boundary; size is what work accounting uses.
            big_bytes = big_bytes[:-1] + b"x" if big_bytes.endswith(b"\n") else big_bytes
            (corpus / "big.txt").write_bytes(big_bytes)
            write_lf(
                corpus / "huge.txt",
                "".join("z" * 100 + "\n" for _ in range(5000)),
            )
            write_lf(corpus / "a.c", "int a(void) { return 1; }\n")
            index = root / "index"
            snapshot = build_xref_index(corpus, index)
            with XrefServe(index, corpus) as server:
                # 8 MiB actual source-read work cap on real TCP.
                payload = {
                    "snapshot_id": snapshot,
                    "items": [
                        {
                            "kind": "file",
                            "path": "big.txt",
                            "start_line": 0,
                            "end_line": 1,
                        },
                        {
                            "kind": "file",
                            "path": "big.txt",
                            "start_line": 0,
                            "end_line": 1,
                        },
                        {"kind": "file", "path": "a.c"},
                    ],
                }
                request = urllib.request.Request(
                    f"http://127.0.0.1:{server.port}/api/v1/context",
                    data=json.dumps(payload, separators=(",", ":")).encode("utf-8"),
                    headers={"Content-Type": "application/json"},
                    method="POST",
                )
                with urllib.request.urlopen(request, timeout=30) as response:
                    status = response.status
                    raw = response.read()
                    limited = json.loads(raw)
                self.assertEqual(status, 200, limited)
                limited = self.assert_context_response(raw, limited, complete=False)
                self.assert_real_response_mutations(limited)
                self.assertEqual(limited["limit_status"]["hit"], True)
                self.assertEqual(limited["limit_status"]["kind"], "request_work_bytes")
                self.assertEqual(limited["limit_status"]["limit"], 8388608)
                self.assertEqual(limited["limit_status"]["used"], len(big_bytes))
                self.assertTrue(limited["items"][0]["ok"])
                self.assertFalse(limited["items"][1]["ok"])
                self.assertEqual(
                    limited["items"][1]["error"]["code"], "batch_limit_exceeded"
                )
                self.assertEqual(
                    limited["items"][1]["error"]["limit"],
                    {
                        "kind": "request_work_bytes",
                        "limit": 8388608,
                        "used": len(big_bytes),
                    },
                )
                self.assertFalse(limited["items"][2]["ok"])
                self.assertEqual(
                    limited["items"][2]["error"]["code"], "batch_limit_exceeded"
                )
                work = limited["work"]
                self.assertEqual(work["items_requested"], 3)
                self.assertEqual(work["items_processed"], 2)
                self.assertEqual(work["successful_items"], 1)
                self.assertEqual(work["failed_items"], 1)
                self.assertEqual(work["skipped_items"], 1)
                self.assertEqual(work["file_bytes_read"], len(big_bytes))
                self.assertGreater(work["file_bytes_read"], 4 * 1024 * 1024)
                self.assertLessEqual(work["file_bytes_read"], 8388608)

                # 2 MiB cumulative response cap on real TCP (existing huge fixture).
                payload = {
                    "snapshot_id": snapshot,
                    "items": [
                        {"kind": "file", "path": "huge.txt", "start_line": 0, "end_line": 5000} for _ in range(5)
                    ],
                }
                request = urllib.request.Request(
                    f"http://127.0.0.1:{server.port}/api/v1/context",
                    data=json.dumps(payload, separators=(",", ":")).encode("utf-8"),
                    headers={"Content-Type": "application/json"},
                    method="POST",
                )
                with urllib.request.urlopen(request, timeout=30) as response:
                    status = response.status
                    raw = response.read()
                    cap = json.loads(raw)
                self.assertEqual(status, 200, cap)
                cap = self.assert_context_response(raw, cap, complete=False)
                self.assert_real_response_mutations(cap)
                self.assertEqual(cap["limit_status"]["hit"], True)
                self.assertEqual(cap["limit_status"]["kind"], "response_bytes")
                self.assertEqual(cap["limit_status"]["limit"], 2097152)
                self.assertLessEqual(cap["limit_status"]["used"], 2097152)
                self.assertLessEqual(cap["response_bytes"], 2097152)
                self.assertEqual(cap["response_bytes"], len(raw))
                self.assertTrue(
                    any(
                        not item["ok"]
                        and item["error"]["code"] == "batch_limit_exceeded"
                        and item["error"]["limit"]["kind"] == "response_bytes"
                        for item in cap["items"]
                    )
                )
                self.assertGreaterEqual(
                    cap["work"]["successful_items"], 1
                )
                self.assertGreaterEqual(cap["work"]["failed_items"], 1)
                self.assertEqual(
                    cap["work"]["successful_items"]
                    + cap["work"]["failed_items"]
                    + cap["work"]["skipped_items"],
                    cap["work"]["items_requested"],
                )

            # Controlled deadline is a router/library injected-deadline test,
            # not a real 5s TCP sleep: schema-level validation of the exact
            # 200 typed partial shape (existing Rust unit test exercises the
            # injected deadline; real TCP work/response caps above stay distinct).
            deadline_item = {
                "index": 0,
                "kind": "file",
                "ok": False,
                "error": {
                    "error": "context batch deadline reached before item was processed",
                    "code": "batch_deadline_exceeded",
                    "retryable": True,
                    "limit": {"kind": "deadline", "limit": 5000, "used": 5001},
                },
            }
            deadline_response = ContextBatchContractTest()._valid_response(
                limit_status={
                    "hit": True,
                    "kind": "deadline",
                    "limit": 5000,
                    "used": 5001,
                }
            )
            deadline_response["items"] = [deadline_item]
            deadline_response["work"] = {
                "items_requested": 1,
                "items_processed": 0,
                "successful_items": 0,
                "failed_items": 0,
                "skipped_items": 1,
                "file_items_ok": 0,
                "xref_items_ok": 0,
                "refs_items_ok": 0,
                "relationships_items_ok": 0,
                "file_bytes_read": 0,
                "budget": {
                    "items": 16,
                    "request_bytes": 262144,
                    "response_bytes": 2097152,
                    "work_file_bytes": 8388608,
                    "deadline_ms": 5000,
                },
            }
            deadline_response["response_bytes"] = len(
                json.dumps(
                    deadline_response, ensure_ascii=False, separators=(",", ":")
                ).encode("utf-8")
            )
            VALIDATORS["context_response"].validate(deadline_response)
            VALIDATORS["context_item_error"].validate(deadline_item["error"])


class ContextBatchContractTest(unittest.TestCase):
    """Draft2020-12 request/response contract and mutation controls (#183)."""

    def _valid_response(self, *, limit_status=None) -> dict:
        if limit_status is None:
            limit_status = {"hit": False, "kind": None, "limit": None, "used": None}
        complete = not limit_status["hit"]
        partial_reason = (
            None
            if complete
            else f"context batch limit reached: {limit_status['kind']} "
            f"(used {limit_status['used']}, limit {limit_status['limit']})"
        )
        file_data = {
            "snapshot_id": "gen-contract",
            "path": "a.c",
            "lang": "c",
            "encoding": "utf-8-lossy",
            "start_line": 0,
            "end_line": 1,
            "total_lines": 1,
            "lines": ["int a(void) { return 1; }"],
        }
        items = [
            {"index": 0, "kind": "file", "ok": True, "data": file_data},
            {
                "index": 1,
                "kind": "refs",
                "ok": True,
                # Inner refs page partial is legal data and must not be
                # confused with batch complete.
                "data": {"complete": False, "next_cursor": "opaque-page-token"},
            },
            {
                "index": 2,
                "kind": "file",
                "ok": False,
                "error": {
                    "error": "file not found: missing.c",
                    "code": "not_found",
                    "retryable": False,
                },
            },
        ]
        if not complete:
            items.append(
                {
                    "index": 3,
                    "kind": "relationships",
                    "ok": False,
                    "error": {
                        "error": "context batch limit reached",
                        "code": (
                            "batch_deadline_exceeded"
                            if limit_status["kind"] == "deadline"
                            else "batch_limit_exceeded"
                        ),
                        "retryable": limit_status["kind"] == "deadline",
                        "limit": {
                            "kind": limit_status["kind"],
                            "limit": limit_status["limit"],
                            "used": limit_status["used"],
                        },
                    },
                }
            )
        requested = len(items)
        failed = sum(1 for item in items if not item["ok"])
        successful = requested - failed
        return {
            "schema_version": 1,
            "snapshot_id": "gen-contract",
            "items": items,
            "complete": complete,
            "partial_reason": partial_reason,
            "limit_status": limit_status,
            "response_bytes": 123,
            "work": {
                "items_requested": requested,
                "items_processed": requested,
                "successful_items": successful,
                "failed_items": failed,
                "skipped_items": 0,
                "file_items_ok": 1,
                "xref_items_ok": 0,
                "refs_items_ok": 1,
                "relationships_items_ok": 0,
                "file_bytes_read": 0,
                "budget": {
                    "items": 16,
                    "request_bytes": 262144,
                    "response_bytes": 2097152,
                    "work_file_bytes": 8388608,
                    "deadline_ms": 5000,
                },
            },
        }

    def test_context_request_schema_legal_and_structural_negatives(self) -> None:
        validator = VALIDATORS["context_request"]

        def legal(payload: dict, label: str = "") -> None:
            self.assertIsNone(
                next(iter(validator.iter_errors(payload)), None),
                f"legal request rejected {label}: {payload}",
            )

        def invalid(payload: object, label: str) -> None:
            with self.assertRaises(ValidationError, msg=label):
                validator.validate(payload)

        legal({"snapshot_id": "gen-a", "items": [{"kind": "file", "path": "a.c"}]})
        rust_whitespace = [
            chr(c)
            for c in list(range(0x09, 0x0E))
            + [0x20, 0x85, 0xA0, 0x1680]
            + list(range(0x2000, 0x200B))
            + [0x2028, 0x2029, 0x202F, 0x205F, 0x3000]
        ]
        # Non-White_Space controls and U+FEFF are NOT trimmed by Rust and pass
        # the request schema as raw pins (server returns 409 snapshot_mismatch).
        for raw_pin in [
            "\u001c",
            "\u001d",
            "\u001e",
            "\u001f",
            "\ufeff",
            "\u001c\u001d",
            "\ufeff ",
            " gen-a raw ",
        ]:
            legal(
                {
                    "snapshot_id": raw_pin,
                    "items": [{"kind": "file", "path": "a.c"}],
                },
                f"raw pin {raw_pin!r}",
            )
        legal(
            {
                "snapshot_id": " gen-a raw ",
                "items": [
                    {
                        "kind": "file",
                        "path": "",
                        "start_line": None,
                        "end_line": 18446744073709551615,
                    },
                    {
                        "kind": "xref",
                        "path": "a.c",
                        "line": 0,
                        "character": 4294967295,
                        "origin": None,
                    },
                    {
                        "kind": "refs",
                        "symbol_id": -9223372036854775808,
                        "origin": "l1",
                        "limit": 0,
                    },
                    {"kind": "refs", "symbol_id": 7, "limit": None},
                    {
                        "kind": "refs",
                        "symbol_id": 9223372036854775807,
                        "limit": 18446744073709551615,
                    },
                    {
                        "kind": "relationships",
                        "symbol_id": 0,
                        "direction": "sideways",
                        "origin": None,
                        "limit": 101,
                    },
                    {
                        "kind": "relationships",
                        "symbol_id": 1,
                        "direction": "outgoing",
                        "limit": None,
                    },
                ],
            },
            "all kinds/null/max values",
        )
        # Exact branch raw values: presence of exact_path (including null or
        # arbitrary JSON) keeps siblings and allows raw limit/offset values.
        for exact_path in (None, 5, True, [], {}, "", "a.c"):
            for limit in (None, "bad", 1.5, -1, 0, 1001, [], {}):
                for offset in (None, "x", 1.5, 1, [], {}):
                    legal(
                        {
                            "snapshot_id": "gen-a",
                            "items": [
                                {
                                    "kind": "refs",
                                    "symbol_id": 1,
                                    "exact_path": exact_path,
                                    "limit": limit,
                                    "offset": offset,
                                }
                            ],
                        },
                        f"exact raw {exact_path!r}/{limit!r}/{offset!r}",
                    )
        legal(
            {
                "snapshot_id": "gen-a",
                "items": [{"kind": "file", "path": f"f{i}.c"} for i in range(16)],
            },
            "16 items boundary",
        )

        for label, payload in (
            ("missing snapshot_id", {"items": [{"kind": "file", "path": "a.c"}]}),
            ("missing items", {"snapshot_id": "gen-a"}),
            ("unknown top-level", {"snapshot_id": "gen-a", "items": [{"kind": "file", "path": "a.c"}], "extra": 1}),
            ("top-level array", []),
            ("snapshot empty", {"snapshot_id": "", "items": [{"kind": "file", "path": "a.c"}]}),
            ("snapshot whitespace", {"snapshot_id": " \t\n", "items": [{"kind": "file", "path": "a.c"}]}),
            *[
                (
                    f"snapshot Rust White_Space only U+{ord(ws):04X}",
                    {"snapshot_id": ws, "items": [{"kind": "file", "path": "a.c"}]},
                )
                for ws in rust_whitespace
            ],
            *[
                (
                    f"snapshot mixed Rust White_Space {tuple(hex(ord(c)) for c in combo)}",
                    {"snapshot_id": combo, "items": [{"kind": "file", "path": "a.c"}]},
                )
                for combo in (
                    "\t \u3000",
                    "\u2000\u200A",
                    "\u0085\u00A0\u1680",
                    "\u2028\u2029\u202F\u205F",
                )
            ],
            ("snapshot nonstring", {"snapshot_id": 1, "items": [{"kind": "file", "path": "a.c"}]}),
            ("items nonarray", {"snapshot_id": "gen-a", "items": {}}),
            ("items empty", {"snapshot_id": "gen-a", "items": []}),
            ("items 17", {"snapshot_id": "gen-a", "items": [{"kind": "file", "path": "a.c"}] * 17}),
            ("item nonobject", {"snapshot_id": "gen-a", "items": ["file"]}),
            ("item missing kind", {"snapshot_id": "gen-a", "items": [{"path": "a.c"}]}),
            ("item unknown kind", {"snapshot_id": "gen-a", "items": [{"kind": "search", "path": "a.c"}]}),
            ("item kind nonstring", {"snapshot_id": "gen-a", "items": [{"kind": 1, "path": "a.c"}]}),
            ("file missing path", {"snapshot_id": "gen-a", "items": [{"kind": "file"}]}),
            ("file path nonstring", {"snapshot_id": "gen-a", "items": [{"kind": "file", "path": 1}]}),
            ("file extra field", {"snapshot_id": "gen-a", "items": [{"kind": "file", "path": "a.c", "extra": 1}]}),
            ("file negative start", {"snapshot_id": "gen-a", "items": [{"kind": "file", "path": "a.c", "start_line": -1}]}),
            ("file float start", {"snapshot_id": "gen-a", "items": [{"kind": "file", "path": "a.c", "start_line": 1.5}]}),
            ("file string start", {"snapshot_id": "gen-a", "items": [{"kind": "file", "path": "a.c", "start_line": "0"}]}),
            ("file bool end", {"snapshot_id": "gen-a", "items": [{"kind": "file", "path": "a.c", "end_line": True}]}),
            ("file huge end", {"snapshot_id": "gen-a", "items": [{"kind": "file", "path": "a.c", "end_line": 18446744073709551616}]}),
            ("xref missing line", {"snapshot_id": "gen-a", "items": [{"kind": "xref", "path": "a.c", "character": 0}]}),
            ("xref negative line", {"snapshot_id": "gen-a", "items": [{"kind": "xref", "path": "a.c", "line": -1, "character": 0}]}),
            ("xref >u32 char", {"snapshot_id": "gen-a", "items": [{"kind": "xref", "path": "a.c", "line": 0, "character": 4294967296}]}),
            ("xref null origin ok? no nonstring", {"snapshot_id": "gen-a", "items": [{"kind": "xref", "path": "a.c", "line": 0, "character": 0, "origin": 5}]}),
            ("xref extra field", {"snapshot_id": "gen-a", "items": [{"kind": "xref", "path": "a.c", "line": 0, "character": 0, "extra": 1}]}),
            ("refs missing symbol", {"snapshot_id": "gen-a", "items": [{"kind": "refs"}]}),
            ("refs symbol string", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": "1"}]}),
            ("refs symbol float", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": 1.5}]}),
            ("refs symbol >i64", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": 9223372036854775808}]}),
            ("refs symbol <i64", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": -9223372036854775809}]}),
            ("refs origin nonstring", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": 1, "origin": 5}]}),
            ("refs legacy limit negative", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": 1, "limit": -1}]}),
            ("refs legacy limit float", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": 1, "limit": 1.5}]}),
            ("refs legacy limit string", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": 1, "limit": "1"}]}),
            ("refs legacy limit bool", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": 1, "limit": True}]}),
            ("refs legacy limit array", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": 1, "limit": []}]}),
            ("refs legacy limit huge", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": 1, "limit": 18446744073709551616}]}),
            ("refs legacy offset present", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": 1, "offset": None}]}),
            ("refs legacy cursor unknown", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": 1, "cursor": "x"}]}),
            ("refs exact extra cursor", {"snapshot_id": "gen-a", "items": [{"kind": "refs", "symbol_id": 1, "exact_path": "a.c", "cursor": "x"}]}),
            ("relationships missing direction", {"snapshot_id": "gen-a", "items": [{"kind": "relationships", "symbol_id": 1}]}),
            ("relationships direction int", {"snapshot_id": "gen-a", "items": [{"kind": "relationships", "symbol_id": 1, "direction": 1}]}),
            ("relationships origin int", {"snapshot_id": "gen-a", "items": [{"kind": "relationships", "symbol_id": 1, "direction": "outgoing", "origin": 1}]}),
            ("relationships limit negative", {"snapshot_id": "gen-a", "items": [{"kind": "relationships", "symbol_id": 1, "direction": "outgoing", "limit": -1}]}),
            ("relationships limit string", {"snapshot_id": "gen-a", "items": [{"kind": "relationships", "symbol_id": 1, "direction": "outgoing", "limit": "20"}]}),
            ("relationships limit float", {"snapshot_id": "gen-a", "items": [{"kind": "relationships", "symbol_id": 1, "direction": "outgoing", "limit": 1.5}]}),
            ("relationships extra offset", {"snapshot_id": "gen-a", "items": [{"kind": "relationships", "symbol_id": 1, "direction": "outgoing", "offset": 0}]}),
            ("relationships extra cursor", {"snapshot_id": "gen-a", "items": [{"kind": "relationships", "symbol_id": 1, "direction": "outgoing", "cursor": "x"}]}),
        ):
            invalid(payload, label)

    def test_context_response_schema_legal_and_mutations(self) -> None:
        validator = VALIDATORS["context_response"]
        legal_payloads = [
            self._valid_response(),
            self._valid_response(
                limit_status={"hit": True, "kind": "deadline", "limit": 5000, "used": 5001}
            ),
            self._valid_response(
                limit_status={
                    "hit": True,
                    "kind": "request_work_bytes",
                    "limit": 8388608,
                    "used": 8388608,
                }
            ),
            self._valid_response(
                limit_status={
                    "hit": True,
                    "kind": "response_bytes",
                    "limit": 2097152,
                    "used": 2097150,
                }
            ),
            self._valid_response(
                limit_status={
                    "hit": True,
                    "kind": "response_bytes",
                    "limit": 2097152,
                    "used": 2097152,
                }
            ),
            self._valid_response(
                limit_status={
                    "hit": True,
                    "kind": "deadline",
                    "limit": 5000,
                    "used": 999999999,
                }
            ),
        ]
        for index, payload in enumerate(legal_payloads):
            validator.validate(payload)

        def mutated(**updates: object) -> dict:
            payload = copy.deepcopy(legal_payloads[0])
            payload.update(updates)
            return payload

        def expect_invalid(label: str, payload: object) -> None:
            with self.assertRaises(ValidationError, msg=label):
                validator.validate(payload)

        for field in list(legal_payloads[0]):
            bad = copy.deepcopy(legal_payloads[0])
            bad.pop(field)
            expect_invalid(f"missing {field}", bad)
        for extra in ("extra", "error", "data"):
            bad = copy.deepcopy(legal_payloads[0])
            bad[extra] = {}
            expect_invalid(f"extra top {extra}", bad)
        for field, value in (
            ("schema_version", 0),
            ("schema_version", 2),
            ("schema_version", True),
            ("snapshot_id", ""),
            ("snapshot_id", 1),
            ("items", []),
            ("items", {}),
            ("complete", "true"),
            ("complete", 1),
            ("partial_reason", 1),
            ("limit_status", []),
            ("response_bytes", 0),
            ("response_bytes", 2097153),
            ("response_bytes", "1"),
            ("work", []),
        ):
            expect_invalid(f"wrong {field}={value!r}", mutated(**{field: value}))
        seventeen = copy.deepcopy(legal_payloads[0])
        seventeen["items"] = [
            {
                "index": 0,
                "kind": "file",
                "ok": True,
                "data": {
                    "snapshot_id": "gen-contract",
                    "path": "a.c",
                    "lang": "c",
                    "encoding": "utf-8-lossy",
                    "start_line": 0,
                    "end_line": 1,
                    "total_lines": 1,
                    "lines": ["int a(void) { return 1; }"],
                },
            }
            for _ in range(17)
        ]
        expect_invalid("17 items", seventeen)

        # Item wrapper success/error closed oneOf and data/error exclusivity.
        for label, update in (
            ("success missing ok", {"ok": None}),
            ("success ok false", {"ok": False}),
            ("success missing data", {"data": None}),
            ("success data null", {"data": None}),
            ("success data array", {"data": []}),
            ("success extra error", {"error": {"error": "x", "code": "bad_request", "retryable": False}}),
            ("success index negative", {"index": -1}),
            ("success index 16", {"index": 16}),
            ("success kind bad", {"kind": "search"}),
            ("success extra field", {"extra": 1}),
        ):
            bad = copy.deepcopy(legal_payloads[0])
            if update.get("data", "keep") is None and "data" in update:
                if label == "success missing data":
                    bad["items"][0].pop("data")
                else:
                    bad["items"][0]["data"] = None
            elif update.get("ok", "keep") is None and "ok" in update:
                bad["items"][0].pop("ok")
            else:
                for key, value in update.items():
                    if key == "data" and value is None:
                        continue
                    bad["items"][0][key] = value
            expect_invalid(label, bad)

        for label, update in (
            ("error missing error", {"error": None}),
            ("error extra data", {"data": {}}),
            ("error ok true", {"ok": True}),
            ("error index 16", {"index": 16}),
            ("error kind bad", {"kind": "search"}),
            ("error extra field", {"extra": 1}),
            ("error bad code", {"error": {"error": "x", "code": "made_up", "retryable": False}}),
            ("error nonbool retryable", {"error": {"error": "x", "code": "not_found", "retryable": "no"}}),
            ("error extra field nested", {"error": {"error": "x", "code": "not_found", "retryable": False, "extra": 1}}),
            ("error batch limit missing limit", {"error": {"error": "x", "code": "batch_limit_exceeded", "retryable": False}}),
            ("error deadline wrong retryable", {"error": {"error": "x", "code": "batch_deadline_exceeded", "retryable": False, "limit": {"kind": "deadline", "limit": 5000, "used": 1}}}),
            ("error deadline wrong kind", {"error": {"error": "x", "code": "batch_deadline_exceeded", "retryable": True, "limit": {"kind": "response_bytes", "limit": 5000, "used": 1}}}),
        ):
            bad = copy.deepcopy(legal_payloads[0])
            if label == "error missing error":
                bad["items"][2].pop("error")
            else:
                for key, value in update.items():
                    bad["items"][2][key] = value
            expect_invalid(label, bad)

        # complete/partial_reason/limit_status coupling.
        for limit_status in legal_payloads[1:]:
            incomplete = self._valid_response(limit_status=limit_status["limit_status"])
            for label, change in (
                ("complete true with partial", {"complete": True}),
                ("complete true with hit", {"complete": True, "partial_reason": None}),
                ("complete false with null reason", {"partial_reason": None}),
                ("complete false with empty reason", {"partial_reason": ""}),
                ("complete false with hit false", {"limit_status": {"hit": False, "kind": None, "limit": None, "used": None}}),
            ):
                bad = copy.deepcopy(incomplete)
                bad.update(change)
                expect_invalid(label, bad)
        complete_true = self._valid_response()
        for label, limit_status in (
            ("true hit false wrong kind", {"hit": False, "kind": "deadline", "limit": None, "used": None}),
            ("true hit false wrong limit", {"hit": False, "kind": None, "limit": 0, "used": None}),
            ("true hit false wrong used", {"hit": False, "kind": None, "limit": None, "used": 0}),
            ("true hit false extra", {"hit": False, "kind": None, "limit": None, "used": None, "x": 1}),
            ("true hit true missing used", {"hit": True, "kind": "deadline", "limit": 5000}),
            ("true hit true wrong kind", {"hit": True, "kind": "unknown", "limit": 5000, "used": 0}),
            ("true hit true deadline wrong limit", {"hit": True, "kind": "deadline", "limit": 2097152, "used": 0}),
            ("true hit true work wrong limit", {"hit": True, "kind": "request_work_bytes", "limit": 5000, "used": 0}),
            ("true hit true response wrong limit", {"hit": True, "kind": "response_bytes", "limit": 8388608, "used": 0}),
            ("true hit true negative used", {"hit": True, "kind": "deadline", "limit": 5000, "used": -1}),
            ("true hit true extra", {"hit": True, "kind": "deadline", "limit": 5000, "used": 0, "x": 1}),
            ("true hit nonbool", {"hit": "false", "kind": None, "limit": None, "used": None}),
        ):
            expect_invalid(label, mutated(complete=False, partial_reason="x", limit_status=limit_status))
        expect_invalid(
            "complete false hit true with true fixture ok but missing fields",
            mutated(limit_status={"hit": True, "kind": "deadline", "limit": 5000, "used": 0}),
        )

        # complete=true may contain item-local errors/refs inner partial but
        # never skipped_items; complete=false does not require skipped>0.
        complete_with_skipped = copy.deepcopy(legal_payloads[0])
        complete_with_skipped["work"]["skipped_items"] = 1
        expect_invalid("complete true skipped_items 1", complete_with_skipped)
        for limit_status, used in (
            ({"hit": True, "kind": "request_work_bytes", "limit": 8388608, "used": 8388609}, 8388609),
            ({"hit": True, "kind": "response_bytes", "limit": 2097152, "used": 2097153}, 2097153),
        ):
            expect_invalid(
                f"limit_status used over cap {limit_status['kind']}",
                self._valid_response(limit_status=limit_status),
            )
        # complete=false with skipped_items=0 is legal (last item hits a cap).
        self.assertEqual(
            self._valid_response(
                limit_status={"hit": True, "kind": "deadline", "limit": 5000, "used": 5001}
            )["work"]["skipped_items"],
            0,
        )

        # work/budget closed fields, bounds, constants.
        for field, value in (
            ("items_requested", 0),
            ("items_requested", 17),
            ("items_processed", -1),
            ("items_processed", 17),
            ("successful_items", -1),
            ("failed_items", 17),
            ("skipped_items", -1),
            ("file_items_ok", 17),
            ("xref_items_ok", -1),
            ("refs_items_ok", 17),
            ("relationships_items_ok", -1),
            ("file_bytes_read", -1),
            ("file_bytes_read", 8388609),
            ("file_bytes_read", "0"),
            ("budget", {}),
        ):
            bad = copy.deepcopy(legal_payloads[0])
            bad["work"][field] = value
            expect_invalid(f"work {field}={value!r}", bad)
        for field in list(legal_payloads[0]["work"]):
            bad = copy.deepcopy(legal_payloads[0])
            bad["work"].pop(field)
            expect_invalid(f"work missing {field}", bad)
        bad = copy.deepcopy(legal_payloads[0])
        bad["work"]["extra"] = 1
        expect_invalid("work extra", bad)
        for field, value in (
            ("items", 15),
            ("items", 17),
            ("request_bytes", 262143),
            ("response_bytes", 2097151),
            ("work_file_bytes", 8388607),
            ("deadline_ms", 5001),
        ):
            bad = copy.deepcopy(legal_payloads[0])
            bad["work"]["budget"][field] = value
            expect_invalid(f"budget {field}={value}", bad)
        for field in list(legal_payloads[0]["work"]["budget"]):
            bad = copy.deepcopy(legal_payloads[0])
            bad["work"]["budget"].pop(field)
            expect_invalid(f"budget missing {field}", bad)
        bad = copy.deepcopy(legal_payloads[0])
        bad["work"]["budget"]["extra"] = 1
        expect_invalid("budget extra", bad)

    def test_context_openapi_error_and_schema_refs(self) -> None:
        spec = openapi_spec()
        self.assertEqual(
            set(spec["paths"]),
            {
                "/api/v1/search",
                "/api/v1/file",
                "/api/v1/file/find",
                "/api/v1/xref",
                "/api/v1/xref/spans",
                "/api/v1/context",
                "/api/v1/file/history/pages",
                "/api/v1/directory/history/pages",
            },
        )
        op = spec["paths"]["/api/v1/context"]["post"]
        self.assertEqual(
            op["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "./schemas/context-request.schema.json",
        )
        self.assertEqual(
            op["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "./schemas/context-response.schema.json",
        )
        self.assertNotIn("408", op["responses"])
        self.assertNotIn("405", op["responses"])
        self.assertEqual(
            op["responses"]["503"]["headers"]["Retry-After"]["schema"]["type"],
            "string",
        )
        # Existing six paths remain present; #186 adds only the already-existing
        # GET /api/v1/xref route documentation to the #183 path set (7 -> 8).
        for route in (
            "/api/v1/search",
            "/api/v1/file",
            "/api/v1/file/find",
            "/api/v1/xref",
            "/api/v1/xref/spans",
            "/api/v1/file/history/pages",
            "/api/v1/directory/history/pages",
        ):
            self.assertIn(route, spec["paths"])
        # Error envelope schema itself is not extended with batch item codes.
        self.assertNotIn("batch_limit_exceeded", SCHEMAS["error"]["properties"]["code"]["enum"])
        self.assertNotIn("batch_deadline_exceeded", SCHEMAS["error"]["properties"]["code"]["enum"])
        # context-item-error.schema.json remains the closed reused item error.
        self.assertFalse(SCHEMAS["context_item_error"]["additionalProperties"])
        self.assertEqual(
            set(SCHEMAS["context_item_error"]["required"]),
            {"error", "code", "retryable"},
        )


if __name__ == "__main__":
    unittest.main(verbosity=2)
