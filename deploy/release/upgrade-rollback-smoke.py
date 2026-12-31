#!/usr/bin/env python3
"""Local release-bundle upgrade/rollback compatibility gate.

Verifies and extracts two fixed local release bundles with verify-archive.sh,
uses the old packaged binary to build a tiny index, then checks either:

- same-format newer package read: the new binary reads/serves the old index
  (CLI search + HTTP health/capabilities/stats/search/file) without changing
  CURRENT or any file in the retained generation tree, and the old binary can
  still read/serve the original generation (rollback);
- unsupported format: the new binary explicitly rejects the old index via CLI
  and serve with a format/rebuild error and never changes CURRENT or any old
  file; the old binary still reads/serves the original generation (rollback).

This is a dry-run/local gate only: it does not tag, publish, sign, migrate or
rewrite any index; use --dry-run to verify bundle identities/formats without
executing either bundled binary.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path

DEFAULT_GOLDEN_NAME = "upgrade-rollback.golden.json"
SQLITE_SIDECAR_NAMES = ("index.sqlite-wal", "index.sqlite-shm")
SEARCH_HIT_FIELDS = (
    "path",
    "kind",
    "text",
    "start_line",
    "end_line",
    "start_byte",
    "end_byte",
    "start_character",
    "end_character",
    "highlight_start",
    "highlight_end",
)
REPORT_ORDER = (
    "mode",
    "old_archive",
    "old_archive_sha256",
    "old_build_sha",
    "old_platform",
    "old_index_format",
    "old_extractor_version",
    "new_archive",
    "new_archive_sha256",
    "new_build_sha",
    "new_platform",
    "new_index_format",
    "new_extractor_version",
    "old_generation",
    "golden_sha256",
    "sqlite_sidecars",
    "checks",
    "dry_run",
    "host_platform",
)


def fail(message: str) -> None:
    raise SystemExit(f"upgrade-rollback gate FAILED: {message}")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def normalize_eol(text: str) -> str:
    return text.replace("\r\n", "\n").replace("\r", "\n")


def normalize_text_field(value: object) -> str | None:
    if not isinstance(value, str):
        return None
    return normalize_eol(value).rstrip("\n")


def validate_golden(golden: object) -> None:
    if not isinstance(golden, dict):
        fail("golden must be a JSON object")
    if golden.get("schema_version") != 1:
        fail("golden schema_version must be 1")
    if golden.get("kind") != "openxref-upgrade-rollback-golden":
        fail("golden kind must be openxref-upgrade-rollback-golden")
    versions = golden.get("versions")
    if not isinstance(versions, dict) or not versions:
        fail("golden versions must be a non-empty object")
    for key, entry in versions.items():
        if not isinstance(entry, dict):
            fail(f"golden versions.{key} must be an object")
        if not isinstance(entry.get("index_format"), int):
            fail(f"golden versions.{key}.index_format must be an integer")
        if not isinstance(entry.get("extractor_version"), int):
            fail(f"golden versions.{key}.extractor_version must be an integer")
    fixture = golden.get("fixture")
    if not isinstance(fixture, dict):
        fail("golden fixture must be an object")
    fixture_path = fixture.get("path")
    fixture_content = fixture.get("content")
    if not isinstance(fixture_path, str) or not fixture_path:
        fail("golden fixture.path must be non-empty")
    if (
        fixture_path.startswith("/")
        or fixture_path.endswith("/")
        or ".." in fixture_path.split("/")
        or "\\" in fixture_path
    ):
        fail(f"golden fixture.path must be normalized repo-relative: {fixture_path!r}")
    if not isinstance(fixture_content, str) or not fixture_content:
        fail("golden fixture.content must be non-empty")
    if not isinstance(fixture.get("eol_normalization"), str) or not fixture["eol_normalization"]:
        fail("golden fixture.eol_normalization must explain the comparison rule")

    search = golden.get("search")
    if not isinstance(search, dict):
        fail("golden search must be an object")
    if not isinstance(search.get("query"), str) or not search["query"]:
        fail("golden search.query must be non-empty")
    for key in (
        "expected_snapshot_required",
        "expected_complete",
        "expected_truncated",
    ):
        if not isinstance(search.get(key), bool):
            fail(f"golden search.{key} must be a boolean")
    for key in ("expected_candidate_files", "expected_scanned_files"):
        if not isinstance(search.get(key), int):
            fail(f"golden search.{key} must be an integer")
    hits = search.get("hits")
    if not isinstance(hits, list) or not hits:
        fail("golden search.hits must be a non-empty list")
    for index, hit in enumerate(hits):
        if not isinstance(hit, dict):
            fail(f"golden search.hits[{index}] must be an object")
        for field in SEARCH_HIT_FIELDS:
            if field not in hit:
                fail(f"golden search.hits[{index}] missing {field}")
        for field in SEARCH_HIT_FIELDS:
            if field in ("path", "kind", "text"):
                if not isinstance(hit[field], str):
                    fail(f"golden search.hits[{index}].{field} must be a string")
            elif not isinstance(hit[field], int):
                fail(f"golden search.hits[{index}].{field} must be an integer")

    file_spec = golden.get("file")
    if not isinstance(file_spec, dict):
        fail("golden file must be an object")
    for key in ("request_query", "path", "lang", "encoding"):
        if not isinstance(file_spec.get(key), str) or not file_spec[key]:
            fail(f"golden file.{key} must be a non-empty string")
    for key in ("start_line", "end_line", "total_lines"):
        if not isinstance(file_spec.get(key), int):
            fail(f"golden file.{key} must be an integer")
    lines = file_spec.get("lines")
    if not isinstance(lines, list) or not lines or not all(
        isinstance(line, str) for line in lines
    ):
        fail("golden file.lines must be a non-empty list of strings")
    if file_spec["end_line"] - file_spec["start_line"] != len(lines):
        fail(
            "golden file line window length must equal len(file.lines): "
            f"{file_spec['end_line'] - file_spec['start_line']} != {len(lines)}"
        )
    fixture_lines = [normalize_text_field(line) for line in normalize_eol(fixture_content).splitlines()]
    if fixture_lines != [normalize_text_field(line) for line in lines]:
        fail("golden file.lines must match golden fixture.content lines")


def load_golden(path: Path) -> dict:
    try:
        golden = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
        fail(f"cannot read golden {path}: {exc}")
    validate_golden(golden)
    return golden


def golden_version_entry(golden: dict, key: str, actual_format: int) -> int:
    entry = golden["versions"].get(key)
    if not isinstance(entry, dict):
        fail(f"golden has no versions.{key} expectation for format {actual_format}")
    if entry.get("index_format") != actual_format:
        fail(
            f"golden versions.{key}.index_format {entry.get('index_format')!r} != "
            f"actual bundle format {actual_format}"
        )
    extractor = entry.get("extractor_version")
    if not isinstance(extractor, int):
        fail(f"golden versions.{key}.extractor_version must be an integer")
    return extractor


def compare_scalar(label: str, scope: str, expected: object, actual: object) -> None:
    if expected != actual:
        fail(f"{label}: {scope} mismatch: expected {expected!r}, got {actual!r}")


def validate_search_payload(
    payload: object, expected_gen: str, golden: dict, label: str
) -> None:
    if not isinstance(payload, dict):
        fail(f"{label}: search response must be a JSON object, got {payload!r}")
    search = golden["search"]
    query = search["query"]
    actual_snapshot = payload.get("snapshot_id")
    if actual_snapshot != expected_gen:
        fail(
            f"{label}: search snapshot_id mismatch for query {query!r}: "
            f"expected {expected_gen!r}, got {actual_snapshot!r}"
        )
    for field, golden_key in (
        ("complete", "expected_complete"),
        ("truncated", "expected_truncated"),
        ("candidate_files", "expected_candidate_files"),
        ("scanned_files", "expected_scanned_files"),
    ):
        expected = search[golden_key]
        actual = payload.get(field)
        if actual != expected:
            fail(
                f"{label}: search field {field} mismatch for query {query!r}: "
                f"expected {expected!r}, got {actual!r}"
            )
    actual_hits = payload.get("hits")
    expected_hits = search["hits"]
    if not isinstance(actual_hits, list):
        fail(
            f"{label}: search hits mismatch for query {query!r}: "
            f"expected list of {len(expected_hits)}, got {actual_hits!r}"
        )
    if len(actual_hits) != len(expected_hits):
        fail(
            f"{label}: search hits count mismatch for query {query!r}: "
            f"expected {len(expected_hits)}, got {len(actual_hits)}"
        )
    for index, (expected_hit, actual_hit) in enumerate(zip(expected_hits, actual_hits)):
        if not isinstance(actual_hit, dict):
            fail(
                f"{label}: search hit[{index}] mismatch for path "
                f"{expected_hit.get('path')!r}: expected object, got {actual_hit!r}"
            )
        for field in SEARCH_HIT_FIELDS:
            expected = expected_hit[field]
            actual = actual_hit.get(field)
            if field == "text":
                matched = normalize_text_field(actual) == normalize_text_field(expected)
            else:
                matched = actual == expected
            if not matched:
                fail(
                    f"{label}: search hit[{index}] field {field} mismatch for path "
                    f"{expected_hit.get('path')!r} line {expected_hit.get('start_line')!r}: "
                    f"expected {expected!r}, got {actual!r}"
                )


def validate_file_payload(
    payload: object, expected_gen: str, golden: dict, label: str
) -> None:
    if not isinstance(payload, dict):
        fail(f"{label}: file response must be a JSON object, got {payload!r}")
    file_spec = golden["file"]
    path = file_spec["path"]
    actual_snapshot = payload.get("snapshot_id")
    if actual_snapshot != expected_gen:
        fail(
            f"{label}: file {path!r} snapshot_id mismatch: "
            f"expected {expected_gen!r}, got {actual_snapshot!r}"
        )
    for field in ("path", "start_line", "end_line", "total_lines", "lang", "encoding"):
        expected = file_spec[field]
        actual = payload.get(field)
        if actual != expected:
            fail(
                f"{label}: file {path!r} field {field} mismatch: "
                f"expected {expected!r}, got {actual!r}"
            )
    actual_lines = payload.get("lines")
    expected_lines = file_spec["lines"]
    if not isinstance(actual_lines, list):
        fail(
            f"{label}: file {path!r} lines mismatch: "
            f"expected list of {len(expected_lines)}, got {actual_lines!r}"
        )
    if len(actual_lines) != len(expected_lines):
        fail(
            f"{label}: file {path!r} lines count mismatch: "
            f"expected {len(expected_lines)}, got {len(actual_lines)}"
        )
    for index, (expected_line, actual_line) in enumerate(zip(expected_lines, actual_lines)):
        if normalize_text_field(actual_line) != normalize_text_field(expected_line):
            fail(
                f"{label}: file {path!r} field lines[{index}] mismatch: "
                f"expected {expected_line!r}, got {actual_line!r}"
            )


def run_checked(
    argv: list[str],
    *,
    timeout: float = 120,
    what: str,
    env: dict[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    try:
        completed = subprocess.run(
            argv,
            capture_output=True,
            text=True,
            timeout=timeout,
            env=env,
        )
    except OSError as exc:
        fail(f"{what}: cannot execute {argv[0]}: {exc}")
    except subprocess.TimeoutExpired:
        fail(f"{what}: timed out after {timeout}s: {' '.join(argv)}")
    return completed


def verify_and_extract(script_dir: Path, tarball: Path, out_dir: Path) -> Path:
    out_dir.mkdir(parents=True, exist_ok=True)
    completed = run_checked(
        [
            "bash",
            str(script_dir / "verify-archive.sh"),
            str(tarball),
            str(out_dir),
        ],
        what=f"verify archive {tarball}",
    )
    if completed.returncode != 0:
        fail(
            f"verify-archive.sh rejected {tarball}:\n"
            f"stdout:\n{completed.stdout}\nstderr:\n{completed.stderr}"
        )
    if not tarball.name.endswith(".tar.gz"):
        fail(f"release bundle must be a .tar.gz archive: {tarball}")
    # derive the extraction root from the native temp path instead of parsing
    # verify-archive.sh stdout, which is a POSIX path under Git Bash on Windows
    root = out_dir / tarball.name[: -len(".tar.gz")]
    if not root.is_dir():
        fail(f"verify-archive.sh completed without extracted root {root}")
    return root


def load_identity(extracted_root: Path) -> dict:
    path = extracted_root / "RELEASE-INFO.json"
    try:
        identity = json.loads(path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        fail(f"cannot read {path}: {exc}")
    return identity


def parse_build_info(binary: Path, label: str) -> dict[str, str]:
    completed = run_checked(
        [str(binary), "build-info"], timeout=30, what=f"{label} build-info"
    )
    if completed.returncode != 0:
        fail(
            f"{label} build-info failed ({completed.returncode}): "
            f"{completed.stderr}\n{completed.stdout}"
        )
    fields: dict[str, str] = {}
    for line in completed.stdout.splitlines():
        if ":" in line:
            key, value = line.split(":", 1)
            fields[key.strip()] = value.strip()
    return fields


def check_binary_identity(binary: Path, identity: dict, label: str) -> None:
    info = parse_build_info(binary, label)
    if info.get("commit") != identity["build_sha"]:
        fail(
            f"{label} binary build-info commit {info.get('commit')!r} != "
            f"RELEASE-INFO build_sha {identity['build_sha']!r}"
        )
    if info.get("dirty") != "false":
        fail(f"{label} binary reports dirty/unknown: {info.get('dirty')!r}")
    if info.get("index_format") != str(identity["index_format"]):
        fail(
            f"{label} binary build-info index_format {info.get('index_format')!r} != "
            f"RELEASE-INFO index_format {identity['index_format']}"
        )
    if info.get("version") != identity["build_version"]:
        fail(
            f"{label} binary build-info version {info.get('version')!r} != "
            f"RELEASE-INFO build_version {identity['build_version']!r}"
        )


def manifest_for(index_dir: Path, label: str) -> tuple[str, dict]:
    current_path = index_dir / "CURRENT"
    if not current_path.is_file():
        fail(f"{label}: missing CURRENT at {current_path}")
    generation = current_path.read_text(encoding="utf-8").strip()
    if not generation:
        fail(f"{label}: CURRENT is empty")
    manifest_path = index_dir / "generations" / generation / "manifest.json"
    if not manifest_path.is_file():
        fail(f"{label}: missing manifest {manifest_path}")
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        fail(f"{label}: invalid manifest {manifest_path}: {exc}")
    return generation, manifest


def build_index(
    binary: Path, source_dir: Path, index_dir: Path, label: str
) -> tuple[str, dict]:
    completed = run_checked(
        [str(binary), "index", str(source_dir), "-o", str(index_dir), "--json"],
        what=f"{label} index",
    )
    if completed.returncode != 0:
        fail(
            f"{label} index failed ({completed.returncode}):\n"
            f"stdout:\n{completed.stdout}\nstderr:\n{completed.stderr}"
        )
    return manifest_for(index_dir, label)


def is_sqlite_wal_sidecar(rel: str) -> bool:
    """SQLite read-only WAL connections may create/refresh these sidecars.

    They are transient lock-index/WAL files, not the retained generation
    payload. Every other path (CURRENT, manifest, index.sqlite, content packs,
    segments, and any new generation directory) is hashed and compared.
    """
    parts = rel.split("/")
    return bool(parts) and parts[-1] in ("index.sqlite-wal", "index.sqlite-shm")


def is_reader_lease_metadata(rel: str) -> bool:
    """Advisory local retained-reader leases live under `.reader-leases/`.

    They are local process metadata, not generation payload, so an active
    retained reader (`xref serve --snapshot`) must not make the retained index
    tree look modified. The gate itself launches serve without `--snapshot`
    and therefore creates none; corrupt/unexpected lease entries are still
    validated by `xref gc-plan`, not by this index-tree hash.
    """
    return rel.startswith(".reader-leases/")


def tree_state(
    index_dir: Path, label: str, *, ignore_sqlite_sidecars: bool = True
) -> dict[str, str]:
    state: dict[str, str] = {}
    for path in sorted(index_dir.rglob("*")):
        if path.is_symlink():
            fail(f"{label}: unexpected symlink in index tree: {path}")
        if path.is_dir():
            continue
        if not path.is_file():
            fail(f"{label}: unexpected non-file in index tree: {path}")
        rel = path.relative_to(index_dir).as_posix()
        if is_reader_lease_metadata(rel):
            continue
        if ignore_sqlite_sidecars and is_sqlite_wal_sidecar(rel):
            continue
        state[rel] = sha256_file(path)
    if "CURRENT" not in state:
        fail(f"{label}: index tree has no CURRENT")
    return state


def validate_sqlite_sidecars(index_dir: Path, expected_generation: str, label: str) -> str:
    entries: list[tuple[str, int]] = []
    for path in sorted(index_dir.rglob("*")):
        if path.is_file() and path.name in SQLITE_SIDECAR_NAMES:
            rel = path.relative_to(index_dir).as_posix()
            parts = rel.split("/")
            if (
                len(parts) != 3
                or parts[0] != "generations"
                or parts[1] != expected_generation
                or parts[2] not in SQLITE_SIDECAR_NAMES
            ):
                fail(
                    f"{label}: unexpected SQLite sidecar path {rel!r}; only "
                    f"generations/{expected_generation}/index.sqlite-wal or -shm may appear"
                )
            size = path.stat().st_size
            if path.name == "index.sqlite-wal" and size != 0:
                fail(
                    f"{label}: SQLite WAL {rel!r} must be 0 bytes or absent, "
                    f"got {size} bytes"
                )
            entries.append((rel, size))
    if not entries:
        return "none"
    return ";".join(f"{rel}={size}" for rel, size in sorted(entries))


def assert_tree_unchanged(
    before: dict[str, str], after: dict[str, str], label: str
) -> None:
    if before == after:
        return
    keys = sorted(set(before) | set(after))
    changed = []
    for key in keys:
        if key not in after:
            changed.append(f"removed:{key}")
        elif key not in before:
            changed.append(f"added:{key}")
        elif before[key] != after[key]:
            changed.append(f"modified:{key}")
    fail(f"{label}: retained index tree changed: {', '.join(changed[:20])}")


def run_cli_search(
    binary: Path, index_dir: Path, expected_gen: str, label: str, golden: dict
) -> None:
    completed = run_checked(
        [
            str(binary),
            "search",
            golden["search"]["query"],
            "-i",
            str(index_dir),
            "--json",
            "--snapshot",
            expected_gen,
        ],
        timeout=60,
        what=f"{label} CLI search",
    )
    if completed.returncode != 0:
        fail(
            f"{label}: CLI search failed ({completed.returncode}):\n"
            f"{completed.stderr}\n{completed.stdout}"
        )
    try:
        payload = json.loads(completed.stdout)
    except json.JSONDecodeError as exc:
        fail(f"{label}: CLI search returned invalid JSON: {exc}: {completed.stdout!r}")
    validate_search_payload(payload, expected_gen, golden, f"{label} CLI")


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def http_json(url: str, timeout: float = 5) -> tuple[int, dict]:
    with urllib.request.urlopen(url, timeout=timeout) as response:
        status = response.status
        body = response.read().decode("utf-8")
    return status, json.loads(body)


def http_text(url: str, timeout: float = 5) -> tuple[int, str]:
    with urllib.request.urlopen(url, timeout=timeout) as response:
        status = response.status
        body = response.read().decode("utf-8", errors="replace")
    return status, body


def stop_process(proc: subprocess.Popen[str]) -> None:
    if proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)


def run_serve_checks(
    binary: Path,
    web_dir: Path,
    index_dir: Path,
    expected_sha: str,
    expected_format: int,
    expected_gen: str,
    log_path: Path,
    label: str,
    golden: dict,
) -> None:
    port = free_port()
    argv = [
        str(binary),
        "serve",
        "-i",
        str(index_dir),
        "--static-dir",
        str(web_dir),
        "--port",
        str(port),
    ]
    with log_path.open("w", encoding="utf-8") as log:
        proc = subprocess.Popen(
            argv,
            stdout=log,
            stderr=subprocess.STDOUT,
            text=True,
        )
        try:
            deadline = time.time() + 20
            health: dict | None = None
            last_error = "no response"
            while time.time() < deadline:
                if proc.poll() is not None:
                    log.flush()
                    fail(
                        f"{label}: serve exited early ({proc.returncode}):\n"
                        f"{log_path.read_text(encoding='utf-8', errors='replace')}"
                    )
                try:
                    status, body = http_json(
                        f"http://127.0.0.1:{port}/api/v1/health", timeout=1
                    )
                    if status == 200 and body.get("ready") is True:
                        health = body
                        break
                    last_error = f"health status={status} body={body}"
                except Exception as exc:  # noqa: BLE001
                    last_error = str(exc)
                time.sleep(0.1)
            if health is None:
                fail(f"{label}: health never reported ready=true: {last_error}")
            if health.get("failed_checks") != []:
                fail(f"{label}: health failed_checks={health.get('failed_checks')!r}")
            if health.get("snapshot_id") != expected_gen:
                fail(
                    f"{label}: health snapshot_id {health.get('snapshot_id')!r} != "
                    f"expected {expected_gen!r}"
                )
            if health.get("build", {}).get("commit") != expected_sha:
                fail(
                    f"{label}: health build.commit {health.get('build', {}).get('commit')!r} "
                    f"!= expected {expected_sha!r}"
                )
            _, caps = http_json(f"http://127.0.0.1:{port}/api/v1/capabilities")
            caps_build = caps.get("build", {})
            if caps_build.get("commit") != expected_sha:
                fail(
                    f"{label}: capabilities build.commit {caps_build.get('commit')!r} != "
                    f"expected {expected_sha!r}"
                )
            if caps_build.get("dirty") != "false":
                fail(f"{label}: capabilities build.dirty {caps_build.get('dirty')!r} != false")
            if caps.get("index_format") != expected_format:
                fail(
                    f"{label}: capabilities index_format {caps.get('index_format')!r} != "
                    f"expected {expected_format}"
                )
            if caps.get("snapshot_id") != expected_gen:
                fail(
                    f"{label}: capabilities snapshot_id {caps.get('snapshot_id')!r} != "
                    f"expected {expected_gen!r}"
                )
            _, stats = http_json(f"http://127.0.0.1:{port}/api/v1/stats")
            if stats.get("snapshot_id") != expected_gen:
                fail(
                    f"{label}: stats snapshot_id {stats.get('snapshot_id')!r} != "
                    f"expected {expected_gen!r}"
                )
            if stats.get("build", {}).get("commit") != expected_sha:
                fail(
                    f"{label}: stats build.commit {stats.get('build', {}).get('commit')!r} "
                    f"!= expected {expected_sha!r}"
                )
            if stats.get("build", {}).get("index_format") != expected_format:
                fail(
                    f"{label}: stats build.index_format {stats.get('build', {}).get('index_format')!r} "
                    f"!= expected {expected_format}"
                )
            search_query = urllib.parse.urlencode({"q": golden["search"]["query"]})
            _, search = http_json(
                f"http://127.0.0.1:{port}/api/v1/search?{search_query}"
            )
            validate_search_payload(search, expected_gen, golden, f"{label} HTTP")
            _, file_body = http_json(
                f"http://127.0.0.1:{port}/api/v1/file?{golden['file']['request_query']}"
            )
            validate_file_payload(file_body, expected_gen, golden, f"{label} HTTP")
            _, root_html = http_text(f"http://127.0.0.1:{port}/")
            if "assets/" not in root_html:
                fail(f"{label}: bundled web root did not serve index assets: {root_html!r}")
        finally:
            stop_process(proc)


def assert_format_rejection_text(text: str, old_format: int, new_format: int, label: str) -> None:
    if not re.search(r"format", text, re.IGNORECASE):
        fail(f"{label}: rejection does not mention index format: {text!r}")
    if not re.search(r"not supported|incompatible|unsupported", text, re.IGNORECASE):
        fail(f"{label}: rejection does not state unsupported/incompatible format: {text!r}")
    if "rebuild" not in text.lower():
        fail(f"{label}: rejection does not tell the operator to rebuild: {text!r}")
    if str(old_format) not in text or str(new_format) not in text:
        fail(
            f"{label}: rejection must name actual format {old_format} and expected "
            f"{new_format}: {text!r}"
        )


def expect_mismatch_rejection(
    new_bin: Path,
    index_dir: Path,
    old_format: int,
    new_format: int,
) -> None:
    completed = run_checked(
        [str(new_bin), "search", "f", "-i", str(index_dir)],
        timeout=60,
        what="new package CLI mismatch rejection",
    )
    if completed.returncode == 0:
        fail("new package unexpectedly accepted an unsupported-format index via CLI")
    text = completed.stdout + "\n" + completed.stderr
    assert_format_rejection_text(text, old_format, new_format, "new package CLI")

    port = free_port()
    proc = subprocess.Popen(
        [
            str(new_bin),
            "serve",
            "-i",
            str(index_dir),
            "--port",
            str(port),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        try:
            output, _ = proc.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            stop_process(proc)
            fail("new package serve did not reject an unsupported-format index")
    finally:
        stop_process(proc)
    if proc.returncode == 0:
        fail("new package serve unexpectedly accepted an unsupported-format index")
    assert_format_rejection_text(
        output or "", old_format, new_format, "new package serve"
    )


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Verified local release-bundle upgrade/rollback compatibility gate"
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="verify/extract bundles and report planned mode without executing binaries",
    )
    parser.add_argument(
        "--golden",
        type=Path,
        help=f"content/version golden (default: {DEFAULT_GOLDEN_NAME} beside this script)",
    )
    parser.add_argument("old_archive", type=Path)
    parser.add_argument("new_archive", type=Path)
    args = parser.parse_args()

    script_dir = Path(__file__).resolve().parent
    golden_path = (
        args.golden.resolve()
        if args.golden is not None
        else (script_dir / DEFAULT_GOLDEN_NAME).resolve()
    )
    if not golden_path.is_file():
        fail(f"golden file missing: {golden_path}")
    golden = load_golden(golden_path)
    golden_sha = sha256_file(golden_path)
    old_archive = args.old_archive.resolve()
    new_archive = args.new_archive.resolve()
    if not old_archive.is_file():
        fail(f"old archive missing: {old_archive}")
    if not new_archive.is_file():
        fail(f"new archive missing: {new_archive}")
    if old_archive == new_archive:
        fail("old and new archives must be two distinct release bundles")

    tmp = Path(tempfile.mkdtemp(prefix="openxref-upgrade-"))
    try:
        old_root = verify_and_extract(script_dir, old_archive, tmp / "extract-old")
        new_root = verify_and_extract(script_dir, new_archive, tmp / "extract-new")
        old_id = load_identity(old_root)
        new_id = load_identity(new_root)
        old_archive_sha = sha256_file(old_archive)
        new_archive_sha = sha256_file(new_archive)
        if old_id["platform"] != new_id["platform"]:
            fail(
                "old/new release bundles have different platforms: "
                f"{old_id['platform']!r} vs {new_id['platform']!r}"
            )
        if old_archive_sha == new_archive_sha:
            fail("old and new archives have identical SHA-256; expected two distinct release bundles")
        if old_id["build_sha"] == new_id["build_sha"]:
            fail(
                "old and new bundles must have distinct build_sha values, got "
                f"{old_id['build_sha']!r} for both"
            )
        old_format = int(old_id["index_format"])
        new_format = int(new_id["index_format"])
        old_expected_extractor = golden_version_entry(
            golden, f"old_format_{old_format}", old_format
        )
        new_expected_extractor = golden_version_entry(
            golden, f"new_format_{new_format}", new_format
        )
        mode = (
            "same-format-read"
            if old_format == new_format
            else "unsupported-format-reject"
        )
        report: dict[str, str] = {
            "mode": mode,
            "old_archive": str(old_archive),
            "old_archive_sha256": old_archive_sha,
            "old_build_sha": str(old_id["build_sha"]),
            "old_platform": str(old_id["platform"]),
            "old_index_format": str(old_format),
            "old_extractor_version": "not-executed (dry-run)",
            "new_archive": str(new_archive),
            "new_archive_sha256": new_archive_sha,
            "new_build_sha": str(new_id["build_sha"]),
            "new_platform": str(new_id["platform"]),
            "new_index_format": str(new_format),
            "new_extractor_version": "not-executed (dry-run)",
            "old_generation": "not-executed (dry-run)",
            "golden_sha256": golden_sha,
            "sqlite_sidecars": "not-executed (dry-run)",
            "checks": "archive-verify, bundle-identity, golden-versions",
            "dry_run": "true" if args.dry_run else "false",
            "host_platform": f"{platform.system().lower()}/{platform.machine().lower()}",
        }
        if args.dry_run:
            for key in REPORT_ORDER:
                print(f"{key}: {report[key]}")
            print("upgrade rollback smoke ok (dry-run)")
            return 0

        old_bin = old_root / old_id["binary"]
        new_bin = new_root / new_id["binary"]
        if not old_bin.is_file() or not os.access(old_bin, os.X_OK):
            fail(
                f"old bundle binary is not executable on this host: {old_bin}; "
                "use --dry-run for cross-platform identity checks"
            )
        if not new_bin.is_file() or not os.access(new_bin, os.X_OK):
            fail(
                f"new bundle binary is not executable on this host: {new_bin}; "
                "use --dry-run for cross-platform identity checks"
            )
        check_binary_identity(old_bin, old_id, "old package")
        check_binary_identity(new_bin, new_id, "new package")

        source_dir = tmp / "src"
        source_dir.mkdir()
        fixture_path = source_dir / golden["fixture"]["path"]
        fixture_path.parent.mkdir(parents=True, exist_ok=True)
        fixture_path.write_bytes(golden["fixture"]["content"].encode("utf-8"))

        old_index = tmp / "index-old"
        old_generation, old_manifest = build_index(
            old_bin, source_dir, old_index, "old package"
        )
        if old_manifest.get("format") != old_format:
            fail(
                f"old package produced manifest format {old_manifest.get('format')!r} "
                f"!= RELEASE-INFO index_format {old_format}"
            )
        if old_manifest.get("builder", {}).get("commit") != old_id["build_sha"]:
            fail(
                f"old index builder commit {old_manifest.get('builder', {}).get('commit')!r} "
                f"!= old package build_sha {old_id['build_sha']!r}"
            )
        if old_manifest.get("builder", {}).get("dirty") != "false":
            fail("old index builder dirty flag is not false")
        old_extractor = old_manifest.get("extractor_version")
        if not isinstance(old_extractor, int):
            fail(f"old index manifest has no integer extractor_version: {old_extractor!r}")
        if old_extractor != old_expected_extractor:
            fail(
                f"old index manifest extractor_version {old_extractor!r} != "
                f"golden expected {old_expected_extractor} for format {old_format}"
            )

        # Derive the new binary's extractor version in an independent temp index
        # so the retained old snapshot/CURRENT are never touched by a build.
        new_index = tmp / "index-new"
        new_generation, new_manifest = build_index(
            new_bin, source_dir, new_index, "new package"
        )
        if new_manifest.get("format") != new_format:
            fail(
                f"new package produced manifest format {new_manifest.get('format')!r} "
                f"!= RELEASE-INFO index_format {new_format}"
            )
        if new_manifest.get("builder", {}).get("commit") != new_id["build_sha"]:
            fail(
                f"new index builder commit {new_manifest.get('builder', {}).get('commit')!r} "
                f"!= new package build_sha {new_id['build_sha']!r}"
            )
        if new_manifest.get("builder", {}).get("dirty") != "false":
            fail("new index builder dirty flag is not false")
        new_extractor = new_manifest.get("extractor_version")
        if not isinstance(new_extractor, int):
            fail(f"new index manifest has no integer extractor_version: {new_extractor!r}")
        if new_extractor != new_expected_extractor:
            fail(
                f"new index manifest extractor_version {new_extractor!r} != "
                f"golden expected {new_expected_extractor} for format {new_format}"
            )

        report["old_extractor_version"] = str(old_extractor)
        report["new_extractor_version"] = str(new_extractor)
        report["old_generation"] = old_generation

        before = tree_state(old_index, "old index before new-package checks")
        if mode == "same-format-read":
            run_cli_search(new_bin, old_index, old_generation, "new package", golden)
            run_serve_checks(
                new_bin,
                new_root / "web",
                old_index,
                new_id["build_sha"],
                new_format,
                old_generation,
                tmp / "serve-new.log",
                "new package",
                golden,
            )
            validate_sqlite_sidecars(
                old_index, old_generation, "new package read"
            )
            assert_tree_unchanged(
                before,
                tree_state(old_index, "old index after new-package read"),
                "same-format new-package read",
            )
            run_cli_search(
                old_bin, old_index, old_generation, "old package rollback", golden
            )
            run_serve_checks(
                old_bin,
                old_root / "web",
                old_index,
                old_id["build_sha"],
                old_format,
                old_generation,
                tmp / "serve-old.log",
                "old package rollback",
                golden,
            )
            report["sqlite_sidecars"] = validate_sqlite_sidecars(
                old_index, old_generation, "old package rollback"
            )
            assert_tree_unchanged(
                before,
                tree_state(old_index, "old index after rollback"),
                "same-format rollback",
            )
            report["checks"] = (
                "archive-verify, old-index, content-golden, sidecars-validated, "
                "new-read, old-index-unchanged, rollback-old-read, "
                "rollback-index-unchanged"
            )
        else:
            strict_before = tree_state(
                old_index,
                "old index before format rejection",
                ignore_sqlite_sidecars=False,
            )
            expect_mismatch_rejection(new_bin, old_index, old_format, new_format)
            assert_tree_unchanged(
                strict_before,
                tree_state(
                    old_index,
                    "old index after format rejection",
                    ignore_sqlite_sidecars=False,
                ),
                "unsupported-format rejection",
            )
            run_cli_search(
                old_bin, old_index, old_generation, "old package rollback", golden
            )
            run_serve_checks(
                old_bin,
                old_root / "web",
                old_index,
                old_id["build_sha"],
                old_format,
                old_generation,
                tmp / "serve-old.log",
                "old package rollback",
                golden,
            )
            report["sqlite_sidecars"] = validate_sqlite_sidecars(
                old_index, old_generation, "old package rollback"
            )
            assert_tree_unchanged(
                before,
                tree_state(old_index, "old index after rollback"),
                "unsupported-format rollback",
            )
            report["checks"] = (
                "archive-verify, old-index, content-golden, sidecars-validated, "
                "new-format-rejected, old-index-unchanged, rollback-old-read, "
                "rollback-index-unchanged"
            )
        # Keep references alive/used for clarity.
        del new_generation
        for key in REPORT_ORDER:
            print(f"{key}: {report[key]}")
        print("upgrade rollback smoke ok")
        return 0
    finally:
        # Best-effort cleanup of the gate's private temp tree.
        if os.environ.get("OPENXREF_UPGRADE_KEEP_TMP") != "1":
            shutil.rmtree(tmp, ignore_errors=True)
        else:
            print(f"kept temp dir: {tmp}", file=sys.stderr)


if __name__ == "__main__":
    raise SystemExit(main())
