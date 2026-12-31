#!/usr/bin/env python3
"""Real install smoke for an extracted OpenXref release candidate.

The smoke deliberately executes the packaged binary and the packaged web
bundle from a private, clean temporary directory (whose path contains spaces
and Unicode) instead of the source tree or a globally installed `xref`.

It verifies:
- RELEASE-INFO/binary/web build identity against the expected full commit;
- a deterministic public small Git fixture plus explicit golden search/file/
  point-xref content and positions;
- real HTTP health/workspace/capabilities/stats identity, explicit snapshot
  pins, wrong-pin rejection, and served root HTML/referenced static asset
  SHA-256 equality with the extracted web bundle;
- bounded startup, its own child process/dynamic port, and cleanup.

Compatible with the existing positional interface:
    install-smoke.sh <install-root> [port] [expected-commit]
An omitted/empty/0 port selects a free loopback port.  Failure exits non-zero
without leaving the server process behind or writing archives/generations
outside the private temporary directory.
"""

from __future__ import annotations

import hashlib
import json
import os
import posixpath
import re
import shutil
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import time
import urllib.parse
from html.parser import HTMLParser
from http.client import HTTPConnection, HTTPException
from pathlib import Path

DEFAULT_GOLDEN_NAME = "install-smoke.golden.json"
IDENTITY_NAME = "RELEASE-INFO.json"
IDENTITY_KIND = "openxref-release-identity"
IDENTITY_KEYS = {
    "schema_version",
    "kind",
    "version",
    "platform",
    "build_sha",
    "build_version",
    "index_format",
    "binary",
    "binary_sha256",
    "dirty",
}
VERSION_RE = re.compile(r"(?:v[0-9A-Za-z][0-9A-Za-z._-]{0,63}|ci-[0-9a-f]{7,40})")
BUILD_SHA_RE = re.compile(r"[0-9a-f]{40}")
SHA256_RE = re.compile(r"[0-9a-f]{64}")
PLATFORM_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")
# Classic JavaScript MIME types accepted by HTML + explicit module scripts.
# JSON/importmap/speculationrules/plain data scripts are not app entries.
EXECUTABLE_JS_TYPES = {
    "module",
    "application/ecmascript",
    "application/javascript",
    "application/x-ecmascript",
    "application/x-javascript",
    "text/ecmascript",
    "text/javascript",
    "text/javascript1.0",
    "text/javascript1.1",
    "text/javascript1.2",
    "text/javascript1.3",
    "text/javascript1.4",
    "text/javascript1.5",
    "text/jscript",
    "text/livescript",
    "text/x-ecmascript",
    "text/x-javascript",
}
SERVE_START_TIMEOUT_S = 20.0
SERVE_START_TIMEOUT_MS = int(SERVE_START_TIMEOUT_S * 1000)
STOP_TIMEOUT_S = 5.0


class SmokeError(Exception):
    pass


def fail(message: str) -> None:
    raise SmokeError(message)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def brief(value: object, limit: int = 240) -> str:
    text = repr(value)
    if len(text) > limit:
        return text[: limit - 3] + "..."
    return text


def expect_equal(scope: str, expected: object, actual: object) -> None:
    if isinstance(expected, bool):
        ok = isinstance(actual, bool) and expected == actual
    elif isinstance(expected, int):
        ok = (
            isinstance(actual, int)
            and not isinstance(actual, bool)
            and expected == actual
        )
    elif isinstance(expected, str):
        ok = isinstance(actual, str) and expected == actual
    elif expected is None:
        ok = actual is None
    else:
        ok = expected == actual
    if not ok:
        fail(f"{scope} mismatch: expected {brief(expected)}, got {brief(actual)}")


def expect_subset(scope: str, expected: object, actual: object) -> None:
    if isinstance(expected, dict):
        if not isinstance(actual, dict):
            fail(f"{scope}: expected object, got {brief(actual)}")
        for key, value in expected.items():
            if key not in actual:
                fail(f"{scope}.{key}: missing in actual response {brief(actual)}")
            expect_subset(f"{scope}.{key}", value, actual[key])
        return
    if isinstance(expected, list):
        if not isinstance(actual, list):
            fail(f"{scope}: expected array, got {brief(actual)}")
        if len(expected) != len(actual):
            fail(
                f"{scope}: expected {len(expected)} item(s), got {len(actual)}: "
                f"expected {brief(expected)}, got {brief(actual)}"
            )
        for index, (want, got) in enumerate(zip(expected, actual)):
            expect_subset(f"{scope}[{index}]", want, got)
        return
    expect_equal(scope, expected, actual)


def load_golden(path: Path) -> dict:
    if not path.is_file():
        fail(f"golden file missing: {path}")
    try:
        golden = json.loads(path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        fail(f"cannot read golden {path}: {exc}")
    if not isinstance(golden, dict):
        fail("golden must be a JSON object")
    if golden.get("schema_version") != 1:
        fail("golden schema_version must be 1")
    if golden.get("kind") != "openxref-install-smoke-golden":
        fail("golden kind must be openxref-install-smoke-golden")
    fixture = golden.get("fixture")
    if not isinstance(fixture, dict):
        fail("golden fixture must be an object")
    if not isinstance(fixture.get("git_commit"), str) or not BUILD_SHA_RE.fullmatch(
        fixture["git_commit"]
    ):
        fail("golden fixture.git_commit must be a full 40-hex commit")
    files = fixture.get("files")
    if not isinstance(files, dict) or not files:
        fail("golden fixture.files must be a non-empty object")
    for rel, content in files.items():
        if not isinstance(rel, str) or not rel or rel.startswith("/") or ".." in Path(rel).parts:
            fail(f"invalid golden fixture path: {rel!r}")
        if not isinstance(content, str):
            fail(f"golden fixture content for {rel!r} must be a string")
    source_revision = golden.get("source_revision")
    if not isinstance(source_revision, dict):
        fail("golden source_revision must be an object")
    if source_revision.get("commit") != fixture["git_commit"]:
        fail("golden source_revision.commit must equal fixture.git_commit")
    search = golden.get("search")
    if not isinstance(search, dict) or not isinstance(search.get("query"), str) or not search["query"]:
        fail("golden search.query must be non-empty")
    if not isinstance(search.get("hits"), list) or not search["hits"]:
        fail("golden search.hits must be a non-empty list")
    file_spec = golden.get("file")
    if not isinstance(file_spec, dict) or not isinstance(file_spec.get("request"), dict):
        fail("golden file.request must be an object")
    if not isinstance(file_spec.get("expected"), dict):
        fail("golden file.expected must be an object")
    xref = golden.get("xref")
    if not isinstance(xref, dict) or not isinstance(xref.get("points"), list) or not xref["points"]:
        fail("golden xref.points must be a non-empty list")
    return golden


def validate_release_identity(root: Path, expected_commit: str | None) -> tuple[dict, Path, Path, Path]:
    if not root.is_dir():
        fail(f"install root is missing or not a directory: {root}")
    identity_path = root / IDENTITY_NAME
    if identity_path.is_symlink():
        fail(f"{IDENTITY_NAME} must not be a symlink")
    if not identity_path.is_file():
        fail(f"missing {IDENTITY_NAME} in {root}")
    if identity_path.stat().st_size > 64 * 1024:
        fail(f"{IDENTITY_NAME} is too large")
    try:
        identity = json.loads(identity_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        fail(f"invalid {IDENTITY_NAME}: {exc}")
    if not isinstance(identity, dict):
        fail(f"{IDENTITY_NAME} must be a JSON object")
    if set(identity.keys()) != IDENTITY_KEYS:
        fail(f"{IDENTITY_NAME} keys must be {sorted(IDENTITY_KEYS)}")
    if identity.get("schema_version") != 1 or isinstance(identity.get("schema_version"), bool):
        fail("unsupported RELEASE-INFO schema_version")
    if identity.get("kind") != IDENTITY_KIND:
        fail("unexpected RELEASE-INFO kind")
    version = identity.get("version")
    if not isinstance(version, str) or not VERSION_RE.fullmatch(version):
        fail(f"invalid RELEASE-INFO version: {version!r}")
    platform = identity.get("platform")
    if not isinstance(platform, str) or not PLATFORM_RE.fullmatch(platform):
        fail(f"invalid RELEASE-INFO platform: {platform!r}")
    build_sha = identity.get("build_sha")
    if not isinstance(build_sha, str) or not BUILD_SHA_RE.fullmatch(build_sha):
        fail(f"invalid RELEASE-INFO build_sha: {build_sha!r}")
    build_version = identity.get("build_version")
    if not isinstance(build_version, str) or not build_version:
        fail("invalid RELEASE-INFO build_version")
    index_format = identity.get("index_format")
    if not isinstance(index_format, int) or isinstance(index_format, bool) or index_format < 1:
        fail("invalid RELEASE-INFO index_format")
    binary_name = identity.get("binary")
    if binary_name not in ("xref", "xref.exe"):
        fail(f"invalid RELEASE-INFO binary: {binary_name!r}")
    binary_sha = identity.get("binary_sha256")
    if not isinstance(binary_sha, str) or not SHA256_RE.fullmatch(binary_sha):
        fail("invalid RELEASE-INFO binary_sha256")
    if identity.get("dirty") is not False:
        fail("RELEASE-INFO must record dirty=false")
    if expected_commit is not None and build_sha != expected_commit:
        fail(
            f"expected build SHA {expected_commit} does not match RELEASE-INFO "
            f"build_sha {build_sha}"
        )
    binary = root / binary_name
    if binary.is_symlink():
        fail(f"packaged binary must not be a symlink: {binary_name}")
    if not binary.is_file():
        fail(f"missing packaged binary: {binary_name}")
    actual_binary_sha = sha256_file(binary)
    if actual_binary_sha != binary_sha:
        fail(
            f"packaged binary sha256 mismatch: actual {actual_binary_sha} != "
            f"RELEASE-INFO {binary_sha}"
        )

    web_dir = root / "web"
    index_html = web_dir / "index.html"
    if index_html.is_symlink() or not index_html.is_file():
        fail(f"missing packaged web/index.html in {root}")
    web_info_path = web_dir / "build-info.json"
    if web_info_path.is_symlink() or not web_info_path.is_file():
        fail(f"missing packaged web/build-info.json in {root}")
    try:
        web_info = json.loads(web_info_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        fail(f"invalid web/build-info.json: {exc}")
    if not isinstance(web_info, dict):
        fail("web/build-info.json must be a JSON object")
    if web_info.get("commit") != build_sha:
        fail(
            f"web/build-info.json commit {web_info.get('commit')!r} != "
            f"RELEASE-INFO build_sha {build_sha}"
        )
    if web_info.get("dirty") != "false":
        fail(f"web/build-info.json dirty must be 'false', got {web_info.get('dirty')!r}")
    return identity, binary, web_dir, index_html


def binary_command(binary: Path, args: list[str]) -> list[str]:
    """Build the argv for the packaged executable.

    Native binaries are launched directly.  On Windows, Git Bash can execute a
    shebang script without a .exe suffix (used by hermetic tests); launch that
    through bash with exec so the process handle still refers to the server.
    """
    if os.name == "nt" and binary.suffix.lower() != ".exe":
        try:
            with binary.open("rb") as handle:
                shebang = handle.read(2) == b"#!"
        except OSError:
            shebang = False
        if shebang:
            bash = shutil.which("bash")
            if not bash:
                fail(f"cannot execute script binary without bash: {binary}")
            return [bash, "-c", 'exec "$@"', "_", str(binary), *args]
    return [str(binary), *args]


def run_binary(
    binary: Path,
    args: list[str],
    cwd: Path,
    *,
    timeout: float = 60.0,
    what: str,
    expect_success: bool = True,
) -> subprocess.CompletedProcess[str]:
    try:
        completed = subprocess.run(
            binary_command(binary, args),
            cwd=str(cwd),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
        )
    except FileNotFoundError as exc:
        fail(f"{what}: executable not found ({exc})")
    except subprocess.TimeoutExpired:
        fail(f"{what}: timed out after {timeout:.0f}s")
    except OSError as exc:
        fail(f"{what}: failed to launch {binary}: {exc}")
    if expect_success and completed.returncode != 0:
        fail(
            f"{what} exited {completed.returncode}:\n"
            f"stdout: {completed.stdout.strip()}\n"
            f"stderr: {completed.stderr.strip()}"
        )
    return completed


def parse_build_info_text(text: str) -> dict[str, str]:
    fields: dict[str, str] = {}
    for line in text.splitlines():
        if ":" in line:
            key, value = line.split(":", 1)
            fields[key.strip()] = value.strip()
    return fields


def verify_build_info(text: str, identity: dict, expected_commit: str) -> None:
    fields = parse_build_info_text(text)
    expect_equal("build-info.commit", expected_commit, fields.get("commit"))
    expect_equal("build-info.commit", identity["build_sha"], fields.get("commit"))
    expect_equal("build-info.dirty", "false", fields.get("dirty"))
    expect_equal("build-info.version", identity["build_version"], fields.get("version"))
    expect_equal(
        "build-info.index_format",
        str(identity["index_format"]),
        fields.get("index_format"),
    )


def run_git(args: list[str], cwd: Path, env: dict[str, str], what: str) -> str:
    try:
        completed = subprocess.run(
            ["git", *args],
            cwd=str(cwd),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30,
            env=env,
        )
    except FileNotFoundError:
        fail("git executable is required to create the public smoke fixture")
    except subprocess.TimeoutExpired:
        fail(f"fixture git {what} timed out after 30s")
    if completed.returncode != 0:
        fail(
            f"fixture git {what} exited {completed.returncode}:\n"
            f"stdout: {completed.stdout.strip()}\n"
            f"stderr: {completed.stderr.strip()}"
        )
    return completed.stdout.strip()


def create_fixture(tmp: Path, golden: dict) -> tuple[Path, str]:
    fixture = golden["fixture"]
    source_dir = tmp / "fixture 语料 repo"
    source_dir.mkdir(parents=True)
    for rel, content in fixture["files"].items():
        target = source_dir / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(content.encode("utf-8"))

    empty_hooks = tmp / "empty hooks"
    empty_hooks.mkdir()
    empty_config = tmp / "empty gitconfig"
    empty_config.write_text("", encoding="utf-8")

    env = os.environ.copy()
    for key in (
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ):
        env.pop(key, None)
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    env["GIT_CONFIG_GLOBAL"] = str(empty_config)
    env["GIT_TERMINAL_PROMPT"] = "0"
    env["GIT_AUTHOR_NAME"] = fixture["git_author_name"]
    env["GIT_AUTHOR_EMAIL"] = fixture["git_author_email"]
    env["GIT_COMMITTER_NAME"] = fixture["git_author_name"]
    env["GIT_COMMITTER_EMAIL"] = fixture["git_author_email"]
    env["GIT_AUTHOR_DATE"] = fixture["git_date"]
    env["GIT_COMMITTER_DATE"] = fixture["git_date"]

    run_git(["init", "-q"], source_dir, env, "init")
    run_git(["config", "user.name", fixture["git_author_name"]], source_dir, env, "config user.name")
    run_git(["config", "user.email", fixture["git_author_email"]], source_dir, env, "config user.email")
    run_git(["config", "core.autocrlf", "false"], source_dir, env, "config core.autocrlf")
    run_git(["config", "core.safecrlf", "false"], source_dir, env, "config core.safecrlf")
    run_git(["config", "commit.gpgsign", "false"], source_dir, env, "config commit.gpgsign")
    run_git(["config", "core.hooksPath", str(empty_hooks)], source_dir, env, "config core.hooksPath")
    run_git(["add", "--", "."], source_dir, env, "add")
    run_git(["commit", "-q", "-m", "fixture commit"], source_dir, env, "commit")
    commit = run_git(["rev-parse", "HEAD"], source_dir, env, "rev-parse HEAD")
    if commit != fixture["git_commit"]:
        fail(
            f"fixture git commit mismatch: expected {fixture['git_commit']}, got {commit} "
            "(fixture creation must be deterministic; check git config/line endings)"
        )
    status = run_git(["status", "--porcelain"], source_dir, env, "status")
    if status:
        fail(f"fixture git worktree is not clean:\n{status}")
    return source_dir, commit


def validate_manifest(manifest: object, gen: str, identity: dict, golden: dict) -> None:
    if not isinstance(manifest, dict):
        fail("index manifest must be a JSON object")
    expect_equal("index.manifest.generation", gen, manifest.get("generation"))
    expect_equal("index.manifest.format", identity["index_format"], manifest.get("format"))
    builder = manifest.get("builder")
    if not isinstance(builder, dict):
        fail("index manifest builder must be an object")
    expect_subset(
        "index.manifest.builder",
        {
            "version": identity["build_version"],
            "commit": identity["build_sha"],
            "dirty": "false",
            "index_format": identity["index_format"],
        },
        builder,
    )
    for key, value in golden["index"].items():
        expect_equal(f"index.manifest.{key}", value, manifest.get(key))
    expect_subset(
        "index.manifest.source_revision",
        golden["source_revision"],
        manifest.get("source_revision"),
    )


def build_index(
    binary: Path, fixture_dir: Path, tmp: Path, identity: dict, golden: dict
) -> tuple[Path, str]:
    index_dir = tmp / "index 索引"
    run_binary(
        binary,
        ["index", str(fixture_dir), "-o", str(index_dir)],
        tmp,
        timeout=90,
        what="xref index",
    )
    current_path = index_dir / "CURRENT"
    if not current_path.is_file():
        fail(f"xref index did not write CURRENT in {index_dir}")
    gen = current_path.read_text(encoding="utf-8").strip()
    if not gen:
        fail("index CURRENT is empty")
    manifest_path = index_dir / "generations" / gen / "manifest.json"
    if not manifest_path.is_file():
        fail(f"missing index generation manifest: {manifest_path}")
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        fail(f"invalid index manifest JSON: {exc}")
    validate_manifest(manifest, gen, identity, golden)
    return index_dir, gen


def validate_search_payload(scope: str, payload: object, gen: str, golden: dict) -> None:
    if not isinstance(payload, dict):
        fail(f"{scope}: search response must be a JSON object")
    expect_equal(f"{scope}.snapshot_id", gen, payload.get("snapshot_id"))
    search = golden["search"]
    expect_equal(f"{scope}.complete", search["expected_complete"], payload.get("complete"))
    expect_equal(f"{scope}.truncated", search["expected_truncated"], payload.get("truncated"))
    expect_equal(
        f"{scope}.candidate_files", search["candidate_files"], payload.get("candidate_files")
    )
    expect_equal(f"{scope}.scanned_files", search["scanned_files"], payload.get("scanned_files"))
    expect_subset(f"{scope}.hits", search["hits"], payload.get("hits"))


def run_cli_search(
    binary: Path,
    index_dir: Path,
    gen: str,
    tmp: Path,
    golden: dict,
    scope: str,
) -> None:
    completed = run_binary(
        binary,
        [
            "search",
            golden["search"]["query"],
            "-i",
            str(index_dir),
            "--json",
            "--snapshot",
            gen,
        ],
        tmp,
        timeout=60,
        what=f"{scope} CLI search",
    )
    try:
        payload = json.loads(completed.stdout)
    except Exception as exc:  # noqa: BLE001
        fail(f"{scope} CLI search output is not valid JSON: {exc}: {completed.stdout[:200]!r}")
    validate_search_payload(f"{scope} CLI search", payload, gen, golden)


def expect_cli_wrong_pin(
    binary: Path, index_dir: Path, tmp: Path, golden: dict, what: str
) -> None:
    completed = run_binary(
        binary,
        [
            "search",
            golden["search"]["query"],
            "-i",
            str(index_dir),
            "--json",
            "--snapshot",
            "wrong-pin",
        ],
        tmp,
        timeout=60,
        what=what,
        expect_success=False,
    )
    if completed.returncode == 0:
        fail(f"{what}: CLI accepted a wrong snapshot pin")
    text = (completed.stdout + "\n" + completed.stderr).lower()
    if "snapshot" not in text or "mismatch" not in text:
        fail(f"{what}: rejection did not explain snapshot mismatch: {text[:240]!r}")


def validate_xref_payload(scope: str, payload: object, gen: str, point: dict) -> None:
    if not isinstance(payload, dict):
        fail(f"{scope}: xref response must be a JSON object")
    expect_equal(f"{scope}.snapshot_id", gen, payload.get("snapshot_id"))
    expect_subset(scope, point["expected"], payload)


def run_cli_xref_points(
    binary: Path, index_dir: Path, gen: str, tmp: Path, golden: dict
) -> None:
    for point in golden["xref"]["points"]:
        completed = run_binary(
            binary,
            [
                "xref",
                point["path"],
                "--json",
                "--snapshot",
                gen,
                "--line-0",
                str(point["line"]),
                "--character-utf16",
                str(point["character"]),
                "-i",
                str(index_dir),
            ],
            tmp,
            timeout=60,
            what=f"CLI point xref ({point['label']})",
        )
        try:
            payload = json.loads(completed.stdout)
        except Exception as exc:  # noqa: BLE001
            fail(
                f"CLI point xref ({point['label']}) output is not valid JSON: {exc}: "
                f"{completed.stdout[:200]!r}"
            )
        validate_xref_payload(f"CLI point xref ({point['label']})", payload, gen, point)
    # Wrong pin must be rejected by the CLI point-xref path as well.
    point = golden["xref"]["points"][0]
    completed = run_binary(
        binary,
        [
            "xref",
            point["path"],
            "--json",
            "--snapshot",
            "wrong-pin",
            "--line-0",
            str(point["line"]),
            "--character-utf16",
            str(point["character"]),
            "-i",
            str(index_dir),
        ],
        tmp,
        timeout=60,
        what="CLI point xref wrong pin",
        expect_success=False,
    )
    if completed.returncode == 0:
        fail("CLI point xref wrong pin was accepted")
    text = (completed.stdout + "\n" + completed.stderr).lower()
    if "snapshot" not in text or "mismatch" not in text:
        fail(f"CLI point xref wrong pin rejection did not explain mismatch: {text[:240]!r}")


def port_available(port: int) -> bool:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        try:
            sock.bind(("127.0.0.1", port))
        except OSError:
            return False
    return True


def allocate_port(raw_port: int | None) -> int:
    if raw_port is not None:
        if not port_available(raw_port):
            fail(
                f"port {raw_port} is already in use on 127.0.0.1; "
                "refusing to reuse an existing listener"
            )
        return raw_port
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def http_request(
    port: int, path: str, timeout: float = 5.0
) -> tuple[int, dict[str, str], bytes]:
    conn = HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        conn.request("GET", path)
        response = conn.getresponse()
        body = response.read()
        headers = {key.lower(): value for key, value in response.getheaders()}
        return response.status, headers, body
    except (OSError, HTTPException) as exc:
        raise SmokeError(f"HTTP GET {path} failed: {exc}") from exc
    finally:
        conn.close()


def http_json(port: int, path: str, timeout: float = 5.0, what: str | None = None) -> dict:
    scope = what or path
    status, _, body = http_request(port, path, timeout=timeout)
    if status != 200:
        fail(f"{scope}: expected HTTP 200, got {status}: {body[:200]!r}")
    try:
        payload = json.loads(body.decode("utf-8"))
    except Exception as exc:  # noqa: BLE001
        fail(f"{scope}: invalid JSON response: {exc}: {body[:200]!r}")
    if not isinstance(payload, dict):
        fail(f"{scope}: response must be a JSON object, got {brief(payload)}")
    return payload


def check_build_identity(
    scope: str,
    build: object,
    identity: dict,
    *,
    include_index_format: bool,
) -> None:
    if not isinstance(build, dict):
        fail(f"{scope}: build must be an object, got {brief(build)}")
    expected: dict[str, object] = {
        "version": identity["build_version"],
        "commit": identity["build_sha"],
        "dirty": "false",
    }
    if include_index_format:
        expected["index_format"] = identity["index_format"]
    expect_subset(scope, expected, build)


def check_wrong_pin_http(port: int, path: str, scope: str) -> None:
    status, _, body = http_request(port, path, timeout=5.0)
    if status != 409:
        fail(f"{scope}: expected HTTP 409 snapshot_mismatch, got {status}: {body[:200]!r}")
    try:
        payload = json.loads(body.decode("utf-8"))
    except Exception as exc:  # noqa: BLE001
        fail(f"{scope}: invalid 409 JSON body: {exc}: {body[:200]!r}")
    expect_subset(
        f"{scope} error",
        {"code": "snapshot_mismatch", "retryable": False},
        payload,
    )


def wait_for_health(
    proc: subprocess.Popen[str], port: int, log_path: Path, timeout: float
) -> dict:
    deadline = time.monotonic() + timeout
    last_error = "no response"
    while time.monotonic() < deadline:
        returncode = proc.poll()
        if returncode is not None:
            log_text = log_path.read_text(encoding="utf-8", errors="replace") if log_path.exists() else ""
            fail(
                f"serve exited early (code {returncode}) before health readiness:\n{log_text.strip()}"
            )
        remaining = max(0.05, min(1.0, deadline - time.monotonic()))
        try:
            status, _, body = http_request(port, "/api/v1/health", timeout=remaining)
            if status == 200:
                try:
                    health = json.loads(body.decode("utf-8"))
                except Exception as exc:  # noqa: BLE001
                    last_error = f"invalid health JSON: {exc}"
                else:
                    if isinstance(health, dict) and health.get("ready") is True:
                        if proc.poll() is not None:
                            log_text = (
                                log_path.read_text(encoding="utf-8", errors="replace")
                                if log_path.exists()
                                else ""
                            )
                            fail(
                                f"serve exited early (code {proc.returncode}) while health was read:\n"
                                f"{log_text.strip()}"
                            )
                        return health
                    last_error = (
                        f"health status={status} ready={health.get('ready')!r} "
                        f"failed_checks={health.get('failed_checks')!r}"
                        if isinstance(health, dict)
                        else f"health status={status} body={body[:120]!r}"
                    )
            else:
                last_error = f"health status={status} body={body[:120]!r}"
        except SmokeError as exc:
            last_error = str(exc)
        time.sleep(0.05)
    fail(f"health did not report ready=true within {timeout:.0f}s: {last_error}")


def stop_process(proc: subprocess.Popen[str]) -> None:
    if os.name == "nt":
        # Kill the whole Windows process tree so launcher shims/wrappers cannot
        # leave the real server child holding the port after the parent exits.
        if proc.poll() is None:
            try:
                subprocess.run(
                    ["taskkill", "/PID", str(proc.pid), "/T", "/F"],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    timeout=10,
                )
            except (OSError, subprocess.TimeoutExpired):
                pass
        if proc.poll() is None:
            try:
                proc.terminate()
            except OSError:
                pass
        try:
            proc.wait(timeout=STOP_TIMEOUT_S)
        except subprocess.TimeoutExpired:
            try:
                proc.kill()
            except OSError:
                pass
            try:
                proc.wait(timeout=STOP_TIMEOUT_S)
            except subprocess.TimeoutExpired:
                fail(f"serve process {proc.pid} did not exit after termination")
        return
    if proc.poll() is None:
        try:
            os.killpg(proc.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        except OSError:
            try:
                proc.terminate()
            except OSError:
                pass
        try:
            proc.wait(timeout=STOP_TIMEOUT_S)
        except subprocess.TimeoutExpired:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            except OSError:
                pass
            try:
                proc.wait(timeout=STOP_TIMEOUT_S)
            except subprocess.TimeoutExpired:
                fail(f"serve process {proc.pid} did not exit after termination")
    else:
        try:
            proc.wait(timeout=STOP_TIMEOUT_S)
        except subprocess.TimeoutExpired:
            pass


class _RequiredStaticAssetParser(HTMLParser):
    """Extract local app script and stylesheet references from index.html.

    Only executable script entries and stylesheet links are required package
    assets; anchors/icons/preloads and external URLs are optional or external
    and are not treated as the application entry point.
    """

    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.references: list[tuple[str, str, bool]] = []

    def handle_starttag(
        self, tag: str, attrs: list[tuple[str, str | None]]
    ) -> None:
        name = tag.lower()
        attr_map = {
            key.lower(): (value if value is not None else "")
            for key, value in attrs
        }
        if name == "script":
            src = attr_map.get("src")
            if src is not None:
                self.references.append(
                    ("script", src, _script_type_is_executable(attr_map))
                )
        elif name == "link":
            rel = attr_map.get("rel", "").lower().split()
            href = attr_map.get("href")
            if "stylesheet" in rel and href is not None:
                self.references.append(("stylesheet", href, False))


def _script_type_is_executable(attr_map: dict[str, str]) -> bool:
    """True only for classic JavaScript or module scripts the browser executes.

    A missing/empty `type` is classic JavaScript. `<script>` with nomodule is
    ignored by modern module-capable browsers. Non-JS data blocks such as
    `application/json`, `text/plain`, `importmap` or `speculationrules` are not
    application entry points.
    """
    if "nomodule" in attr_map:
        return False
    raw_type = attr_map.get("type")
    if raw_type is None:
        return True
    normalized = raw_type.strip().lower()
    if normalized == "":
        return True
    essence = normalized.split(";", 1)[0].strip()
    return essence in EXECUTABLE_JS_TYPES


def _local_static_reference(reference: str) -> tuple[str, str] | None | str:
    """Return `(rel, request_path)` for a local asset URL, None for an
    external/optional URL, or an error string for an invalid required URL."""
    value = reference.strip()
    if not value:
        return "empty reference"
    if value.startswith(("#", "data:", "javascript:", "mailto:", "tel:")):
        return None
    if value.startswith("//"):
        return None
    parsed = urllib.parse.urlsplit(value)
    if parsed.scheme or parsed.netloc:
        return None
    raw_path = parsed.path
    if not raw_path:
        return "empty path"
    if "\0" in raw_path or any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in raw_path):
        return "contains control characters"
    if "\\" in raw_path:
        return "contains backslash"
    decoded = urllib.parse.unquote(raw_path)
    if "\0" in decoded or any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in decoded):
        return "decoded path contains control characters"
    rel = posixpath.normpath(decoded.lstrip("/"))
    if rel in ("", ".", "..") or rel.startswith("../") or rel.startswith("/"):
        return "path escapes or is empty under web/"
    request_path = "/" + urllib.parse.quote(rel, safe="/")
    if parsed.query:
        request_path += "?" + parsed.query
    return rel, request_path


def check_static_web(port: int, web_dir: Path) -> list[str]:
    web_root = web_dir.resolve()
    disk_index = (web_dir / "index.html").read_bytes()
    status, _, served_index = http_request(port, "/", timeout=5.0)
    if status != 200:
        fail(f"web root: expected HTTP 200, got {status}: {served_index[:200]!r}")
    if served_index != disk_index:
        fail(
            "web root HTML served bytes/SHA-256 mismatch with extracted web/index.html: "
            f"served {sha256_bytes(served_index)} != extracted {sha256_bytes(disk_index)}"
        )
    html = served_index.decode("utf-8", errors="replace")
    parser = _RequiredStaticAssetParser()
    try:
        parser.feed(html)
        parser.close()
    except Exception as exc:  # noqa: BLE001
        fail(f"web root HTML could not be parsed for required static assets: {exc}")
    checked: list[str] = []
    local_script_entries = 0
    for kind, reference, executable_script in parser.references:
        classified = _local_static_reference(reference)
        if classified is None:
            continue
        if isinstance(classified, str):
            fail(
                f"required {kind} reference {reference!r} in web/index.html is invalid: {classified}"
            )
        rel, request_path = classified
        candidate = (web_dir / rel).resolve()
        try:
            candidate.relative_to(web_root)
        except ValueError:
            fail(
                f"required {kind} asset {rel!r} referenced by web/index.html escapes web/"
            )
        if not candidate.is_file():
            fail(
                f"required {kind} asset {rel!r} referenced by web/index.html is missing under web/"
            )
        asset_status, asset_headers, served_asset = http_request(
            port, request_path, timeout=5.0
        )
        if asset_status != 200:
            fail(
                f"static asset {rel!r}: expected HTTP 200, got {asset_status}: "
                f"{served_asset[:200]!r}"
            )
        disk_asset = candidate.read_bytes()
        served_sha = sha256_bytes(served_asset)
        disk_sha = sha256_bytes(disk_asset)
        if served_asset != disk_asset or served_sha != disk_sha:
            fail(
                f"static asset {rel!r} served content/SHA-256 mismatch with extracted file: "
                f"served {served_sha} != extracted {disk_sha}"
            )
        if rel not in checked:
            checked.append(rel)
        if kind == "script" and executable_script:
            content_type = asset_headers.get("content-type", "").lower()
            if rel.lower().endswith((".js", ".mjs", ".cjs")) or "javascript" in content_type:
                local_script_entries += 1
    if local_script_entries == 0:
        fail(
            "web root HTML did not reference a verified executable local app "
            "script/module entry (JSON/data/importmap/nomodule or stylesheet alone "
            "is not acceptable)"
        )
    return checked


def serve_checks(
    binary: Path,
    web_dir: Path,
    index_dir: Path,
    gen: str,
    port_arg: int | None,
    tmp: Path,
    identity: dict,
    golden: dict,
) -> tuple[int, list[str]]:
    port = allocate_port(port_arg)
    log_path = tmp / "serve.log"
    command = binary_command(
        binary,
        [
            "serve",
            "-i",
            str(index_dir),
            "--static-dir",
            str(web_dir),
            "--port",
            str(port),
        ],
    )
    popen_kwargs: dict[str, object] = {}
    if os.name != "nt":
        popen_kwargs["start_new_session"] = True
    else:
        popen_kwargs["creationflags"] = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
    log_handle = log_path.open("w", encoding="utf-8")
    try:
        try:
            proc = subprocess.Popen(
                command,
                cwd=str(tmp),
                stdout=log_handle,
                stderr=subprocess.STDOUT,
                text=True,
                **popen_kwargs,
            )
        except OSError as exc:
            fail(f"serve: failed to launch {binary}: {exc}")
    finally:
        log_handle.close()
    try:
        health = wait_for_health(proc, port, log_path, SERVE_START_TIMEOUT_MS / 1000.0)
        expect_equal("health.snapshot_id", gen, health.get("snapshot_id"))
        expect_equal("health.loaded_generation", gen, health.get("loaded_generation"))
        expect_equal("health.ready", True, health.get("ready"))
        expect_equal("health.status", "ok", health.get("status"))
        expect_equal("health.readiness", "loaded_snapshot", health.get("readiness"))
        expect_equal("health.liveness", "ok", health.get("liveness"))
        expect_equal("health.failed_checks", [], health.get("failed_checks"))
        check_build_identity("health.build", health.get("build"), identity, include_index_format=True)

        caps = http_json(port, "/api/v1/capabilities", what="capabilities")
        expect_equal("capabilities.api_version", "v1", caps.get("api_version"))
        expect_equal("capabilities.snapshot_id", gen, caps.get("snapshot_id"))
        expect_equal("capabilities.index_format", identity["index_format"], caps.get("index_format"))
        check_build_identity(
            "capabilities.build", caps.get("build"), identity, include_index_format=False
        )
        endpoints = caps.get("endpoints")
        if not isinstance(endpoints, list):
            fail(f"capabilities.endpoints must be an array, got {brief(endpoints)}")
        for required in (
            "/api/v1/health",
            "/api/v1/workspace",
            "/api/v1/capabilities",
            "/api/v1/stats",
            "/api/v1/search",
            "/api/v1/file",
            "/api/v1/xref",
        ):
            if required not in endpoints:
                fail(f"capabilities.endpoints is missing {required!r}")
        features = caps.get("features")
        if not isinstance(features, dict) or features.get("full_text") is not True:
            fail(f"capabilities.features.full_text must be true, got {brief(features)}")

        stats = http_json(port, "/api/v1/stats", what="stats")
        expect_equal("stats.snapshot_id", gen, stats.get("snapshot_id"))
        expect_equal("stats.generation", gen, stats.get("generation"))
        check_build_identity("stats.build", stats.get("build"), identity, include_index_format=True)
        expect_subset("stats", golden["stats"], stats)

        workspace = http_json(port, "/api/v1/workspace", what="workspace")
        expect_equal("workspace.snapshot_id", gen, workspace.get("snapshot_id"))
        expect_equal("workspace.generation", gen, workspace.get("generation"))
        expect_equal("workspace.repositories", [], workspace.get("repositories"))
        expect_equal("workspace.selection", None, workspace.get("selection"))
        check_build_identity(
            "workspace.runtime_build",
            workspace.get("runtime_build"),
            identity,
            include_index_format=True,
        )
        expect_subset(
            "workspace.source_revision",
            golden["source_revision"],
            workspace.get("source_revision"),
        )

        search_query = urllib.parse.urlencode(
            {"q": golden["search"]["query"], "snapshot_id": gen}
        )
        search_payload = http_json(
            port, f"/api/v1/search?{search_query}", what="search"
        )
        validate_search_payload("HTTP search", search_payload, gen, golden)

        file_request = golden["file"]["request"]
        file_query = urllib.parse.urlencode(
            {
                "path": file_request["path"],
                "start_line": file_request["start_line"],
                "end_line": file_request["end_line"],
                "snapshot_id": gen,
            }
        )
        file_payload = http_json(port, f"/api/v1/file?{file_query}", what="file")
        expect_subset(
            "HTTP file",
            {"snapshot_id": gen, **golden["file"]["expected"]},
            file_payload,
        )

        for point in golden["xref"]["points"]:
            xref_query = urllib.parse.urlencode(
                {
                    "path": point["path"],
                    "line": point["line"],
                    "character": point["character"],
                    "snapshot_id": gen,
                }
            )
            xref_payload = http_json(
                port,
                f"/api/v1/xref?{xref_query}",
                what=f"HTTP point xref ({point['label']})",
            )
            validate_xref_payload(f"HTTP point xref ({point['label']})", xref_payload, gen, point)

        wrong_search = urllib.parse.urlencode(
            {"q": golden["search"]["query"], "snapshot_id": "wrong-pin"}
        )
        check_wrong_pin_http(port, f"/api/v1/search?{wrong_search}", "HTTP search wrong pin")
        wrong_file = urllib.parse.urlencode(
            {"path": file_request["path"], "snapshot_id": "wrong-pin"}
        )
        check_wrong_pin_http(port, f"/api/v1/file?{wrong_file}", "HTTP file wrong pin")
        first_point = golden["xref"]["points"][0]
        wrong_xref = urllib.parse.urlencode(
            {
                "path": first_point["path"],
                "line": first_point["line"],
                "character": first_point["character"],
                "snapshot_id": "wrong-pin",
            }
        )
        check_wrong_pin_http(port, f"/api/v1/xref?{wrong_xref}", "HTTP point xref wrong pin")

        checked_assets = check_static_web(port, web_dir)

        if proc.poll() is not None:
            log_text = log_path.read_text(encoding="utf-8", errors="replace")
            fail(f"serve exited unexpectedly (code {proc.returncode}):\n{log_text.strip()}")
        return port, checked_assets
    finally:
        stop_process(proc)


def _handle_rmtree_error(func, filename, _exc_info) -> None:
    try:
        os.chmod(filename, stat.S_IWRITE | stat.S_IREAD)
        func(filename)
    except OSError:
        pass


def remove_tree(path: Path) -> None:
    if not path.exists():
        return
    # Git object files are read-only on Windows; clear the attribute before
    # deleting so the private smoke directory is actually cleaned up.
    for dirpath, dirnames, filenames in os.walk(path, topdown=False):
        for name in filenames + dirnames:
            try:
                os.chmod(os.path.join(dirpath, name), stat.S_IWRITE | stat.S_IREAD)
            except OSError:
                pass
    # Windows may also briefly retain directory handles after process exit.
    for attempt in range(50):
        try:
            if sys.version_info >= (3, 12):
                shutil.rmtree(path, onexc=_handle_rmtree_error)
            else:
                shutil.rmtree(path, onerror=_handle_rmtree_error)
            return
        except FileNotFoundError:
            return
        except OSError:
            if attempt == 49:
                shutil.rmtree(path, ignore_errors=True)
                return
            time.sleep(0.1)


def normalize_expected_commit(raw: str | None) -> str | None:
    if raw is None:
        return None
    value = raw.strip()
    if not value:
        return None
    if not BUILD_SHA_RE.fullmatch(value):
        fail(
            f"expected commit must be a full 40-character lowercase hex SHA, got {raw!r}"
        )
    return value


def normalize_port(raw: str | None) -> int | None:
    if raw is None:
        return None
    value = raw.strip()
    if not value or value == "0":
        return None
    try:
        port = int(value, 10)
    except ValueError:
        fail(f"invalid port: {raw!r}")
    if not 1 <= port <= 65535:
        fail(f"invalid port (expected 0 or 1..65535): {raw!r}")
    return port


def smoke(
    root_arg: str,
    port_arg: str | None,
    expected_commit_arg: str | None,
    golden_path: Path,
) -> None:
    root = Path(root_arg).resolve()
    expected_commit = normalize_expected_commit(expected_commit_arg)
    raw_port = normalize_port(port_arg)
    golden = load_golden(golden_path)
    identity, binary, web_dir, _ = validate_release_identity(root, expected_commit)
    effective_commit = identity["build_sha"]
    if expected_commit is None:
        expected_commit = effective_commit

    tmp = Path(tempfile.mkdtemp(prefix="openxref smoke 测试 "))
    try:
        version = run_binary(
            binary, ["--version"], tmp, timeout=30, what="xref --version"
        )
        version_text = version.stdout.strip()
        if identity["build_version"] not in version_text:
            fail(
                f"xref --version did not report build version {identity['build_version']!r}: "
                f"{version_text!r}"
            )
        print(version_text)

        build_info = run_binary(
            binary, ["build-info"], tmp, timeout=30, what="xref build-info"
        )
        verify_build_info(build_info.stdout, identity, effective_commit)

        fixture_dir, fixture_commit = create_fixture(tmp, golden)
        if golden["source_revision"]["commit"] != fixture_commit:
            fail("golden source_revision.commit does not match fixture commit")
        index_dir, gen = build_index(binary, fixture_dir, tmp, identity, golden)

        run_cli_search(binary, index_dir, gen, tmp, golden, "CLI")
        expect_cli_wrong_pin(binary, index_dir, tmp, golden, "CLI search wrong pin")
        run_cli_xref_points(binary, index_dir, gen, tmp, golden)

        port, assets = serve_checks(
            binary,
            web_dir,
            index_dir,
            gen,
            raw_port,
            tmp,
            identity,
            golden,
        )
        print(
            f"install smoke identity: build_sha={effective_commit} "
            f"index_format={identity['index_format']} snapshot_id={gen} port={port}"
        )
        print(f"install smoke static assets verified: {', '.join(assets)}")
    finally:
        remove_tree(tmp)
    print(f"install smoke ok: {root}")


def _signal_handler(signum: int, _frame: object) -> None:
    raise SmokeError(f"interrupted by signal {signum}")


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    golden_path = Path(__file__).resolve().parent / DEFAULT_GOLDEN_NAME
    if "--golden" in args:
        index = args.index("--golden")
        if index + 1 >= len(args):
            print("install smoke error: --golden requires a path", file=sys.stderr)
            return 2
        golden_path = Path(args[index + 1]).resolve()
        del args[index : index + 2]
    if len(args) < 1 or len(args) > 3:
        print(
            "usage: install-smoke.sh <install-root> [port] [expected-commit]",
            file=sys.stderr,
        )
        return 2
    root_arg = args[0]
    port_arg = args[1] if len(args) > 1 else None
    expected_commit_arg = args[2] if len(args) > 2 else None
    for sig in (signal.SIGINT, signal.SIGTERM):
        try:
            signal.signal(sig, _signal_handler)
        except (ValueError, OSError):
            pass
    try:
        smoke(root_arg, port_arg, expected_commit_arg, golden_path)
    except SmokeError as exc:
        print(f"install smoke error: {exc}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        print("install smoke error: interrupted", file=sys.stderr)
        return 130
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
