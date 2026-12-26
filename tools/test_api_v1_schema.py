#!/usr/bin/env python3
"""Validate actual HTTP v1 search/file/spans responses against the contract."""

import copy
import functools
import http.client
import json
import os
import shutil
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
    "refs": load_schema("refs-response.schema.json"),
    "relationships": load_schema("relationships-response.schema.json"),
    "workspace": load_schema("workspace-response.schema.json"),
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


def build_xref_index_with_args(
    corpus: Path,
    index: Path,
    args: tuple[str, ...],
    *,
    env: dict[str, str] | None = None,
) -> str:
    result = subprocess.run(
        [str(BINARY), "index", str(corpus), "-o", str(index), *args],
        capture_output=True,
        text=True,
        timeout=60,
        env=env,
    )
    if result.returncode != 0:
        raise AssertionError(f"xref index failed: {result.stdout}\n{result.stderr}")
    return (index / "CURRENT").read_text(encoding="utf-8").strip()


def workspace_manifest(index: Path, generation: str | None = None) -> dict:
    if generation is None:
        generation = (index / "CURRENT").read_text(encoding="utf-8").strip()
    return json.loads(
        (index / "generations" / generation / "manifest.json").read_text(
            encoding="utf-8"
        )
    )


def workspace_unknown_source_revision(reason: str) -> dict:
    return {
        "schema_version": 1,
        "kind": "unknown",
        "status": "unknown",
        "commit": None,
        "observed_head": None,
        "dirty": None,
        "reason": reason,
    }


def workspace_normalized_source_revision(
    value: object,
    *,
    present: bool,
    expected_files: int,
    unsupported_reason: str,
    missing_reason: str,
) -> dict:
    """Mirror #192 production fail-closed workspace source_revision shape."""
    if not present:
        return workspace_unknown_source_revision(missing_reason)
    if _workspace_valid_source_revision(value, expected_files):
        return copy.deepcopy(value)
    return workspace_unknown_source_revision(unsupported_reason)


def workspace_file_count(index: Path, generation: str) -> int:
    db_path = index / "generations" / generation / "index.sqlite"
    con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    try:
        return con.execute("SELECT COUNT(*) FROM files").fetchone()[0]
    finally:
        con.close()


def workspace_mount_file_counts(
    index: Path, generation: str, mounts: list[str]
) -> dict[str, int]:
    """Fixed-snapshot mount ownership counts from SQLite file paths only.

    Independent of manifest per-repository `files` summaries: longest
    normalized mount prefix wins (workspace-relative, segment boundary).
    """
    mount_set = {mount for mount in mounts if mount}
    counts = {mount: 0 for mount in mount_set}
    if not mount_set:
        return counts
    db_path = index / "generations" / generation / "index.sqlite"
    con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    try:
        paths = [row[0] for row in con.execute("SELECT path FROM files")]
    finally:
        con.close()
    for path in paths:
        if not path:
            continue
        candidate = path
        while candidate:
            if candidate in mount_set:
                counts[candidate] += 1
                break
            slash = candidate.rfind("/")
            if slash <= 0:
                break
            candidate = candidate[:slash]
    return counts


def workspace_selection_from_meta(
    meta: object, repositories: list[dict], total_files: int
) -> dict | None:
    if not isinstance(meta, dict):
        return None
    selection_raw = meta.get("selection")
    if selection_raw is None:
        return None
    if not _workspace_has_exact_keys(selection_raw, WORKSPACE_SELECTION_KEYS):
        return None
    if (
        not _workspace_u64(selection_raw.get("schema_version"))
        or selection_raw.get("schema_version") != 1
        or selection_raw.get("kind") != "openxref-manifest-mount-subset"
        or selection_raw.get("mode") != "explicit_mounts"
    ):
        return None
    mounts = selection_raw.get("selected_mounts")
    if not isinstance(mounts, list) or not mounts:
        return None
    if not all(_workspace_valid_mount(mount) for mount in mounts):
        return None
    if not all(mounts[i] < mounts[i + 1] for i in range(len(mounts) - 1)):
        return None
    captured_files = selection_raw.get("captured_files")
    if not _workspace_u64(captured_files):
        return None
    repo_mounts: list[str] = []
    summed_files = 0
    for repo in repositories:
        mount = repo.get("mount")
        files = repo.get("files")
        if not isinstance(mount, str) or not _workspace_u64(files):
            return None
        repo_mounts.append(mount)
        summed_files += files
    if (
        repo_mounts != mounts
        or captured_files != summed_files
        or captured_files != total_files
    ):
        return None
    return {
        "schema_version": 1,
        "kind": "openxref-manifest-mount-subset",
        "mode": "explicit_mounts",
        "selected_mounts": copy.deepcopy(mounts),
        "captured_files": captured_files,
    }


def workspace_legacy_repositories(
    index: Path, generation: str, reason: str
) -> list[dict]:
    db_path = index / "generations" / generation / "index.sqlite"
    con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    try:
        rows = con.execute(
            "SELECT repo, COUNT(*) FROM files "
            "WHERE repo IS NOT NULL AND repo <> '' GROUP BY repo ORDER BY repo"
        ).fetchall()
    finally:
        con.close()
    return [
        {
            "name": name,
            "mount": None,
            "files": files,
            "revision": "unknown",
            "revision_status": "unknown",
            "observed_head": None,
            "dirty": None,
            "reason": reason,
            "revision_override": None,
            "source_revision": workspace_unknown_source_revision(reason),
        }
        for name, files in rows
    ]


def expected_workspace_from_manifest(
    index: Path,
    snapshot: str,
    manifest: dict,
    runtime_build: dict,
) -> dict:
    """Independent oracle from the captured immutable manifest + raw file counts."""
    total_files = workspace_file_count(index, snapshot)
    source = workspace_normalized_source_revision(
        manifest.get("source_revision"),
        present="source_revision" in manifest
        and manifest.get("source_revision") is not None,
        expected_files=total_files,
        unsupported_reason="generation manifest has an unsupported source_revision block",
        missing_reason="legacy generation manifest has no source_revision provenance; rebuild to capture it",
    )
    meta = manifest.get("workspace_repositories")
    if meta is None:
        repositories = workspace_legacy_repositories(
            index,
            snapshot,
            "legacy generation manifest has no per-repository provenance; rebuild to capture it",
        )
    else:
        valid_header = (
            isinstance(meta, dict)
            and _workspace_u64(meta.get("schema_version"))
            and meta.get("schema_version") == 1
            and meta.get("kind") == "openxref-workspace-repositories"
            and meta.get("mode") == "repo_manifest_mounts"
            and isinstance(meta.get("repositories"), list)
        )
        if not valid_header:
            repositories = workspace_legacy_repositories(
                index,
                snapshot,
                "generation manifest has an unsupported workspace_repositories block; rebuild to capture it",
            )
        else:
            built: list[dict] = []
            fallback_reason: str | None = None
            seen_mounts: set[str] = set()
            actual_mount_counts = workspace_mount_file_counts(
                index,
                snapshot,
                [
                    entry.get("mount")
                    for entry in meta["repositories"]
                    if isinstance(entry, dict)
                    and isinstance(entry.get("mount"), str)
                ],
            )
            if not meta["repositories"]:
                fallback_reason = (
                    "generation manifest has a malformed workspace_repositories entry; rebuild to capture it"
                )
            for entry in meta["repositories"]:
                if not (
                    isinstance(entry, dict)
                    and _workspace_valid_repository_name(entry.get("name"))
                    and _workspace_valid_mount(entry.get("mount"))
                    and _workspace_u64(entry.get("files"))
                    and entry["mount"] not in seen_mounts
                ):
                    fallback_reason = (
                        "generation manifest has a malformed workspace_repositories entry; rebuild to capture it"
                    )
                    break
                seen_mounts.add(entry["mount"])
                actual_files = actual_mount_counts.get(entry["mount"], 0)
                if entry["files"] != actual_files:
                    fallback_reason = (
                        "generation manifest has a malformed workspace_repositories entry; rebuild to capture it"
                    )
                    break
                repo_source = workspace_normalized_source_revision(
                    entry.get("source_revision"),
                    present="source_revision" in entry,
                    expected_files=actual_files,
                    unsupported_reason="repository source_revision block is unsupported",
                    missing_reason="repository source_revision block is missing",
                )
                raw_override = entry.get("revision_override")
                if raw_override is None:
                    override = None
                elif _workspace_valid_revision_override(raw_override):
                    override = copy.deepcopy(raw_override)
                else:
                    fallback_reason = "generation manifest has an unsupported workspace_repositories revision_override block; rebuild to capture it"
                    break
                status = (
                    repo_source.get("status")
                    if isinstance(repo_source.get("status"), str)
                    else "unknown"
                )
                revision = (
                    repo_source.get("commit")
                    if status == "clean"
                    and isinstance(repo_source.get("commit"), str)
                    else "unknown"
                )
                built.append(
                    {
                        "name": entry["name"],
                        "mount": entry["mount"],
                        "files": entry["files"],
                        "revision": revision,
                        "revision_status": status,
                        "observed_head": copy.deepcopy(repo_source.get("observed_head")),
                        "dirty": copy.deepcopy(repo_source.get("dirty")),
                        "reason": copy.deepcopy(repo_source.get("reason")),
                        "revision_override": override,
                        "source_revision": repo_source,
                    }
                )
            if fallback_reason is not None:
                repositories = workspace_legacy_repositories(
                    index, snapshot, fallback_reason
                )
            else:
                repositories = built

    selection = workspace_selection_from_meta(
        meta if isinstance(meta, dict) else None, repositories, total_files
    )
    return {
        "snapshot_id": snapshot,
        "generation": snapshot,
        "repositories": repositories,
        "selection": selection,
        "source_revision": source,
        "runtime_build": copy.deepcopy(runtime_build),
    }


def _is_full_git_commit_id(value: str) -> bool:
    return len(value) in (40, 64) and all(
        char in "0123456789abcdefABCDEF" for char in value
    )


def _is_blake3_source_fingerprint(value: str) -> bool:
    return len(value) == 64 and all(
        char in "0123456789abcdef" for char in value
    )


WORKSPACE_UNKNOWN_SOURCE_KEYS = frozenset(
    {
        "schema_version",
        "kind",
        "status",
        "commit",
        "observed_head",
        "dirty",
        "reason",
    }
)
WORKSPACE_CAPTURED_SOURCE_KEYS = WORKSPACE_UNKNOWN_SOURCE_KEYS | {"capture"}
WORKSPACE_FULL_CAPTURE_KEYS = frozenset(
    {
        "captured_files",
        "matched_head_blobs",
        "modified_in_index_count",
        "modified_in_index",
        "modified_in_index_truncated",
        "untracked_in_index_count",
        "untracked_in_index",
        "untracked_in_index_truncated",
        "worktree_dirty_count",
        "worktree_dirty_sample",
        "worktree_dirty_sample_truncated",
        "head_before",
        "head_after",
        "head_changed_during_capture",
        "worktree_changed_during_capture",
        "source_fingerprint",
    }
)
WORKSPACE_MINIMAL_CAPTURE_KEYS = frozenset(
    {"captured_files", "source_fingerprint"}
)
WORKSPACE_REVISION_OVERRIDE_KEYS = frozenset(
    {"source", "form", "declared_revision"}
)
WORKSPACE_SELECTION_KEYS = frozenset(
    {
        "schema_version",
        "kind",
        "mode",
        "selected_mounts",
        "captured_files",
    }
)


def _workspace_u64(value: object) -> bool:
    return (
        isinstance(value, int)
        and not isinstance(value, bool)
        and 0 <= value <= 18446744073709551615
    )


def _workspace_has_exact_keys(value: object, keys: frozenset[str]) -> bool:
    return isinstance(value, dict) and set(value.keys()) == keys


def _workspace_has_control(value: str) -> bool:
    # Rust char::is_control is Unicode General Category Cc.
    return any(ord(char) < 0x20 or 0x7F <= ord(char) <= 0x9F for char in value)


def _workspace_valid_repository_name(value: object) -> bool:
    return (
        isinstance(value, str)
        and value != ""
        and not _workspace_has_control(value)
    )


def _workspace_valid_mount(value: object) -> bool:
    if (
        not isinstance(value, str)
        or value == ""
        or _workspace_has_control(value)
        or value.startswith("/")
        or "\\" in value
        or ":" in value
    ):
        return False
    return all(part not in ("", ".", "..") for part in value.split("/"))


def _workspace_valid_revision_override(value: object) -> bool:
    if not _workspace_has_exact_keys(value, WORKSPACE_REVISION_OVERRIDE_KEYS):
        return False
    if (
        value.get("source") != "local_manifest"
        or value.get("form") != "extend_project"
    ):
        return False
    declared = value.get("declared_revision")
    if not isinstance(declared, str):
        return False
    return (
        declared.strip() != ""
        and len(declared.encode("utf-8")) <= 1024
        and not _workspace_has_control(declared)
    )


def _workspace_optional_commit(value: object) -> tuple[bool, str | None]:
    if value is None:
        return True, None
    if isinstance(value, str) and _is_full_git_commit_id(value):
        return True, value
    return False, None


def _workspace_optional_bool(value: object) -> tuple[bool, bool | None]:
    if value is None:
        return True, None
    if isinstance(value, bool):
        return True, value
    return False, None


def _workspace_capture_sample_tuple(
    capture: dict, sample_key: str, count_key: str, trunc_key: str
) -> tuple[int, int, bool] | None:
    sample = capture.get(sample_key)
    count = capture.get(count_key)
    truncated = capture.get(trunc_key)
    if (
        not isinstance(sample, list)
        or not all(isinstance(entry, str) for entry in sample)
        or not _workspace_u64(count)
        or not isinstance(truncated, bool)
    ):
        return None
    return len(sample), count, truncated


def _workspace_index_capture_sample(
    capture: dict,
    sample_key: str,
    count_key: str,
    trunc_key: str,
    captured_files: int,
) -> int | None:
    parsed = _workspace_capture_sample_tuple(capture, sample_key, count_key, trunc_key)
    if parsed is None:
        return None
    sample_len, count, truncated = parsed
    if sample_len > 50 or count > captured_files:
        return None
    if truncated:
        if sample_len != 50 or count <= 50:
            return None
    elif count != sample_len:
        return None
    return count


def _workspace_worktree_capture_sample(
    capture: dict,
) -> tuple[int, int] | None:
    parsed = _workspace_capture_sample_tuple(
        capture,
        "worktree_dirty_sample",
        "worktree_dirty_count",
        "worktree_dirty_sample_truncated",
    )
    if parsed is None:
        return None
    sample_len, count, truncated = parsed
    if (
        sample_len > 20
        or count < sample_len
        or truncated != (count > sample_len)
    ):
        return None
    return sample_len, count


def _workspace_valid_full_capture(
    capture: object,
    expected_files: int | None,
    kind: str,
    status: str,
    commit: str | None,
    observed_head: str | None,
    dirty: bool | None,
) -> bool:
    if not _workspace_has_exact_keys(capture, WORKSPACE_FULL_CAPTURE_KEYS):
        return False
    captured_files = capture.get("captured_files")
    if not _workspace_u64(captured_files):
        return False
    if captured_files == 0 or (
        expected_files is not None and expected_files != captured_files
    ):
        return False
    matched = capture.get("matched_head_blobs")
    if not _workspace_u64(matched) or matched > captured_files:
        return False
    modified_count = _workspace_index_capture_sample(
        capture,
        "modified_in_index",
        "modified_in_index_count",
        "modified_in_index_truncated",
        captured_files,
    )
    if modified_count is None:
        return False
    untracked_count = _workspace_index_capture_sample(
        capture,
        "untracked_in_index",
        "untracked_in_index_count",
        "untracked_in_index_truncated",
        captured_files,
    )
    if untracked_count is None:
        return False
    worktree_sample = _workspace_worktree_capture_sample(capture)
    if worktree_sample is None:
        return False
    worktree_sample_len, worktree_count = worktree_sample
    before_ok, head_before = _workspace_optional_commit(capture.get("head_before"))
    after_ok, head_after = _workspace_optional_commit(capture.get("head_after"))
    if not before_ok or not after_ok:
        return False
    head_changed = capture.get("head_changed_during_capture")
    if not isinstance(head_changed, bool) or head_changed != (
        head_before != head_after
    ):
        return False
    worktree_changed = capture.get("worktree_changed_during_capture")
    if not isinstance(worktree_changed, bool):
        return False
    if not worktree_changed and worktree_sample_len != min(worktree_count, 20):
        return False
    fingerprint = capture.get("source_fingerprint")
    if not isinstance(fingerprint, str) or not _is_blake3_source_fingerprint(
        fingerprint
    ):
        return False
    counts_match = (
        matched + modified_count + untracked_count == captured_files
    )
    if (kind, status) == ("git", "clean"):
        return (
            commit is not None
            and observed_head == commit
            and dirty is False
            and head_before == commit
            and head_after == commit
            and not head_changed
            and not worktree_changed
            and matched == captured_files
            and modified_count == 0
            and untracked_count == 0
            and worktree_count == 0
        )
    if (kind, status) == ("git", "dirty"):
        return (
            commit is None
            and observed_head is not None
            and head_before == observed_head
            and head_after == observed_head
            and dirty is True
            and not head_changed
            and not worktree_changed
            and counts_match
            and (
                worktree_count > 0
                or modified_count > 0
                or untracked_count > 0
                or matched != captured_files
            )
        )
    if (kind, status) == ("git", "unknown"):
        return (
            commit is None
            and dirty is None
            and (observed_head is None or head_before == observed_head)
            and (not worktree_changed or worktree_count >= 1)
            and (
                counts_match
                or (
                    matched == 0
                    and modified_count == 0
                    and untracked_count == 0
                )
            )
        )
    if (kind, status) == ("directory", "unknown"):
        return (
            commit is None
            and observed_head is None
            and dirty is None
            and head_before is None
            and head_after is None
            and not head_changed
            and not worktree_changed
            and matched == 0
            and modified_count == 0
            and untracked_count == 0
            and worktree_count == 0
        )
    return False


def _workspace_valid_source_revision(
    value: object, expected_files: int | None
) -> bool:
    if not isinstance(value, dict):
        return False
    if (
        not _workspace_u64(value.get("schema_version"))
        or value.get("schema_version") != 1
    ):
        return False
    kind = value.get("kind")
    status = value.get("status")
    if not isinstance(kind, str) or not isinstance(status, str):
        return False
    if _workspace_has_exact_keys(value, WORKSPACE_UNKNOWN_SOURCE_KEYS):
        return (
            kind == "unknown"
            and status == "unknown"
            and value.get("commit") is None
            and value.get("observed_head") is None
            and value.get("dirty") is None
            and isinstance(value.get("reason"), str)
            and value.get("reason") != ""
        )
    if not _workspace_has_exact_keys(value, WORKSPACE_CAPTURED_SOURCE_KEYS):
        return False
    reason = value.get("reason")
    if not isinstance(reason, str) or reason == "":
        return False
    commit_ok, commit = _workspace_optional_commit(value.get("commit"))
    observed_ok, observed_head = _workspace_optional_commit(
        value.get("observed_head")
    )
    dirty_ok, dirty = _workspace_optional_bool(value.get("dirty"))
    if not commit_ok or not observed_ok or not dirty_ok:
        return False
    capture = value.get("capture")
    if not isinstance(capture, dict):
        return False
    captured_files = capture.get("captured_files")
    if not _workspace_u64(captured_files):
        return False
    if expected_files is not None and expected_files != captured_files:
        return False
    fingerprint = capture.get("source_fingerprint")
    if not isinstance(fingerprint, str) or not _is_blake3_source_fingerprint(
        fingerprint
    ):
        return False
    if _workspace_has_exact_keys(capture, WORKSPACE_MINIMAL_CAPTURE_KEYS):
        return (
            kind == "unknown"
            and status == "unknown"
            and commit is None
            and observed_head is None
            and dirty is None
        )
    return _workspace_valid_full_capture(
        capture,
        expected_files,
        kind,
        status,
        commit,
        observed_head,
        dirty,
    )


def _workspace_edit_repo(manifest: dict, mount: str, edit) -> None:
    for entry in manifest["workspace_repositories"]["repositories"]:
        if entry.get("mount") == mount:
            edit(entry)
            return
    raise AssertionError(f"missing repository mount {mount!r}")


def _workspace_check_revision_formats(source: dict) -> None:
    for field in ("commit", "observed_head"):
        value = source.get(field)
        if isinstance(value, str):
            assert _is_full_git_commit_id(value), (
                f"source_revision.{field} is not a full 40/64-hex Git commit id",
                value,
            )
    capture = source.get("capture")
    if isinstance(capture, dict):
        for field in ("head_before", "head_after"):
            value = capture.get(field)
            if isinstance(value, str):
                assert _is_full_git_commit_id(value), (
                    f"capture.{field} is not a full 40/64-hex Git commit id",
                    value,
                )
        fingerprint = capture.get("source_fingerprint")
        if isinstance(fingerprint, str):
            assert _is_blake3_source_fingerprint(fingerprint), (
                "capture.source_fingerprint is not 64 lowercase hex chars",
                fingerprint,
            )


WORKSPACE_FULL_CAPTURE_FIELDS = {
    "captured_files",
    "matched_head_blobs",
    "modified_in_index_count",
    "modified_in_index",
    "modified_in_index_truncated",
    "untracked_in_index_count",
    "untracked_in_index",
    "untracked_in_index_truncated",
    "worktree_dirty_count",
    "worktree_dirty_sample",
    "worktree_dirty_sample_truncated",
    "head_before",
    "head_after",
    "head_changed_during_capture",
    "worktree_changed_during_capture",
    "source_fingerprint",
}


def _workspace_check_capture(source: dict, expected_files: int | None) -> None:
    if not isinstance(source.get("capture"), dict):
        return
    capture = source["capture"]
    if not WORKSPACE_FULL_CAPTURE_FIELDS.issubset(capture.keys()):
        # Minimal unverified mount capture. Only enforce the captured-file count
        # when present; strict capture checks below apply to the full production
        # build_source_revision shape, and exact manifest oracle equality
        # catches tampering in either case.
        if expected_files is not None and "captured_files" in capture:
            assert capture["captured_files"] == expected_files, capture
        return
    if expected_files is not None:
        assert capture["captured_files"] == expected_files, capture
    for sample_field, count_field, trunc_field, limit in (
        ("modified_in_index", "modified_in_index_count", "modified_in_index_truncated", 50),
        ("untracked_in_index", "untracked_in_index_count", "untracked_in_index_truncated", 50),
    ):
        sample = capture[sample_field]
        count = capture[count_field]
        truncated = capture[trunc_field]
        assert len(sample) <= limit, (sample_field, sample)
        if truncated:
            assert len(sample) == limit and count > limit, (sample_field, count, len(sample))
        else:
            assert count == len(sample), (sample_field, count, len(sample))
    # build_source_revision samples the *before* worktree status (first 20)
    # while count=max(before.len, after.len), so capture-time growth can yield
    # truncated=true with fewer than 20 sample entries (e.g. before=[],
    # after=[late.c] => sample=[], count=1, truncated=true). When status did
    # not change during capture (before==after), the sample must still be the
    # exact min(count, 20) prefix; only changed=true permits a shorter sample.
    dirty_sample = capture["worktree_dirty_sample"]
    dirty_count = capture["worktree_dirty_count"]
    dirty_truncated = capture["worktree_dirty_sample_truncated"]
    assert len(dirty_sample) <= 20, dirty_sample
    assert dirty_truncated is (dirty_count > len(dirty_sample)), (
        dirty_count,
        len(dirty_sample),
        dirty_truncated,
    )
    if not dirty_truncated:
        assert dirty_count == len(dirty_sample), (dirty_count, len(dirty_sample))
    if not capture["worktree_changed_during_capture"]:
        assert len(dirty_sample) == min(dirty_count, 20), (
            dirty_count,
            len(dirty_sample),
        )
    assert capture["head_changed_during_capture"] is (
        capture["head_before"] != capture["head_after"]
    ), capture
    kind = source.get("kind")
    status = source.get("status")
    if not all(key in source for key in ("commit", "observed_head", "dirty")):
        return
    if status == "clean":
        assert kind == "git", source
        assert source["commit"] is not None and source["commit"] == source["observed_head"], source
        assert source["dirty"] is False, source
        assert capture["head_before"] == capture["head_after"] == source["commit"], capture
        assert capture["head_changed_during_capture"] is False, capture
        assert capture["worktree_changed_during_capture"] is False, capture
        assert capture["matched_head_blobs"] == capture["captured_files"], capture
        assert capture["modified_in_index_count"] == 0, capture
        assert capture["untracked_in_index_count"] == 0, capture
        assert capture["worktree_dirty_count"] == 0, capture
    elif status == "dirty":
        assert kind == "git", source
        assert source["commit"] is None, source
        assert source["observed_head"] is not None, source
        assert source["dirty"] is True, source
        assert capture["head_before"] == capture["head_after"] == source["observed_head"], capture
        assert capture["head_changed_during_capture"] is False, capture
        assert capture["worktree_changed_during_capture"] is False, capture
    elif kind == "directory":
        assert status == "unknown", source
        assert source["commit"] is None and source["observed_head"] is None, source
        assert source["dirty"] is None, source
        assert capture["head_before"] is None and capture["head_after"] is None, capture
        assert capture["matched_head_blobs"] == 0, capture
        assert capture["modified_in_index_count"] == 0, capture
        assert capture["untracked_in_index_count"] == 0, capture
        assert capture["worktree_dirty_count"] == 0, capture
    else:
        assert status == "unknown", source
        assert source["commit"] is None and source["dirty"] is None, source


def check_workspace_data_semantics(
    data: dict,
    *,
    expected: dict | None = None,
    expected_captured_files: int | None = None,
) -> None:
    validate("workspace", data)
    assert data["snapshot_id"] == data["generation"], data
    if expected is not None:
        assert data == expected, (data, expected)
    repositories = data["repositories"]
    mounts: list[str] = []
    top_source = data["source_revision"]
    assert _workspace_valid_source_revision(
        top_source, expected_captured_files
    ), top_source
    _workspace_check_revision_formats(top_source)
    for repo in repositories:
        assert _workspace_valid_repository_name(repo["name"]), repo
        if repo["mount"] is not None:
            assert _workspace_valid_mount(repo["mount"]), repo
        if repo["revision_override"] is not None:
            assert _workspace_valid_revision_override(
                repo["revision_override"]
            ), repo
        source = repo["source_revision"]
        assert _workspace_valid_source_revision(source, repo["files"]), (
            repo,
            source,
        )
        _workspace_check_revision_formats(source)
        status = (
            source.get("status") if isinstance(source.get("status"), str) else "unknown"
        )
        assert repo["revision_status"] == status, repo
        expected_revision = (
            source.get("commit")
            if status == "clean" and isinstance(source.get("commit"), str)
            else "unknown"
        )
        assert repo["revision"] == expected_revision, repo
        if repo["revision"] != "unknown":
            assert _is_full_git_commit_id(repo["revision"]), (
                "repository.revision is not a full 40/64-hex Git commit id",
                repo["revision"],
            )
        if isinstance(repo["observed_head"], str):
            assert _is_full_git_commit_id(repo["observed_head"]), (
                "repository.observed_head is not a full 40/64-hex Git commit id",
                repo["observed_head"],
            )
        assert repo["observed_head"] == source.get("observed_head"), repo
        assert repo["dirty"] == source.get("dirty"), repo
        assert repo["reason"] == source.get("reason"), repo
        if repo["mount"] is None:
            # Legacy fallback whole-list shape: mount=null only accompanies
            # exact 7-field unknown source and null/unknown derived fields.
            assert _workspace_has_exact_keys(
                source, WORKSPACE_UNKNOWN_SOURCE_KEYS
            ), repo
            assert source.get("kind") == "unknown" and source.get("status") == "unknown", repo
            assert repo["revision"] == "unknown", repo
            assert repo["revision_status"] == "unknown", repo
            assert repo["observed_head"] is None, repo
            assert repo["dirty"] is None, repo
            assert repo["revision_override"] is None, repo
        else:
            mounts.append(repo["mount"])
        if "capture" in source:
            _workspace_check_capture(source, repo["files"])
    assert len(mounts) == len(set(mounts)), mounts
    has_legacy_null_mount = any(
        repo["mount"] is None for repo in repositories
    )
    if has_legacy_null_mount:
        assert all(repo["mount"] is None for repo in repositories), repositories
    actual_captured_files = expected_captured_files
    if actual_captured_files is None:
        top_capture = top_source.get("capture")
        if isinstance(top_capture, dict) and _workspace_u64(
            top_capture.get("captured_files")
        ):
            actual_captured_files = top_capture["captured_files"]
    repo_files_sum = sum(repo["files"] for repo in repositories)
    if "capture" in top_source:
        _workspace_check_capture(top_source, expected_captured_files)
    selection = data["selection"]
    if selection is not None:
        selected = selection["selected_mounts"]
        assert all(_workspace_valid_mount(mount) for mount in selected), selected
        assert selected == sorted(set(selected)), selected
        repo_mounts = [repo["mount"] for repo in repositories]
        assert all(isinstance(mount, str) for mount in repo_mounts), repo_mounts
        assert repo_mounts == selected, (repo_mounts, selected)
        assert selection["captured_files"] == repo_files_sum, selection
        if actual_captured_files is not None:
            assert selection["captured_files"] == actual_captured_files, (
                selection,
                actual_captured_files,
            )
    elif actual_captured_files is not None:
        # Non-selection workspaces may have unowned root files, so repository
        # counts only need to be <= the actual fixed captured total.
        assert repo_files_sum <= actual_captured_files, (
            repo_files_sum,
            actual_captured_files,
        )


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
                "/api/v1/refs",
                "/api/v1/relationships",
                "/api/v1/workspace",
                "/api/v1/xref/spans",
                "/api/v1/context",
                "/api/v1/file/history/pages",
                "/api/v1/directory/history/pages",
            },
        )
        refs_op = spec["paths"]["/api/v1/refs"]["get"]
        self.assertEqual(refs_op["operationId"], "listRefs")
        self.assertEqual(
            refs_op["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "./schemas/refs-response.schema.json",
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
            "/api/v1/refs",
            "/api/v1/relationships",
            "/api/v1/workspace",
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


def build_refs_contract_scip(repo: Path, which: str) -> bytes:
    """Real SCIP data for #187: ctx-a covers a.c + partial.c; ctx-b a.c one call."""
    symbol = "cxx . src/a.c/ foo#"
    partial_symbol = "cxx . src/partial.c/ partial_target#"
    a_c = (
        '#include "../include/foo.h"\n'
        "int a_one(void) { return foo(); }\n"
        "int a_two(void) { return foo(); }\n"
    )
    partial_c = (
        "int foo(void) { return 0; }\n"
        "int p(void) { return foo(); }\n"
    )
    a_lines = a_c.split("\n")
    partial_lines = partial_c.split("\n")
    a_occ = [
        pb_occurrence(
            1,
            a_lines[1].index("foo"),
            a_lines[1].index("foo") + 3,
            symbol,
            1,
        ),
        pb_occurrence(
            2,
            a_lines[2].index("foo"),
            a_lines[2].index("foo") + 3,
            symbol,
            0,
        ),
    ]
    # Keep partial_target reference-only so it has no symbol location
    # overlapping the L1 foo definition in partial.c (alias would leak legacy
    # queries into unrelated foo occurrences).
    partial_occ = [
        pb_occurrence(
            1,
            partial_lines[1].index("foo"),
            partial_lines[1].index("foo") + 3,
            partial_symbol,
            0,
        ),
    ]
    symbol_info = [pb_symbol_information(symbol, [])]
    partial_symbol_info = [pb_symbol_information(partial_symbol, [])]
    if which == "ctx-a":
        documents = [
            pb_document("src/a.c", a_occ, symbol_info),
            pb_document("src/partial.c", partial_occ, partial_symbol_info),
        ]
    else:
        documents = [pb_document("src/a.c", [a_occ[1]], symbol_info)]
    return pb_index(f"file://{repo}", documents)


REL_SOURCE_RAW = "cxx . src/rel.c/ shared_name#"
REL_TARGET_BETA_RAW = "cxx . src/rel.c/ target_beta#"
REL_TARGET_RAW = "cxx . external/ Target#"
REL_UNICODE_TARGET_RAW = "cxx . external/ Unicode目标#"
REL_NOFLAG_RAW = "cxx . external/ NoFlag#"
REL_LOCAL_RAW = "local 0"
REL_REL_DUP_PATH = "src/rel_dup.c"
REL_UNICODE_PATH = "src/中文 空格%.c"
REL_UNICODE_SOURCE_RAW = f"cxx . {REL_UNICODE_PATH}/ 关系源#"
REL_UNICODE_EDGE_TARGET_RAW = "cxx . external/ Unicode边#"


def build_relationships_contract_scip(repo: Path, which: str) -> bytes:
    """Real SCIP input for #189; two origins plus duplicate/conflicting edges."""
    source_occurrence = pb_occurrence(0, 4, 15, REL_SOURCE_RAW, 1)
    target_occurrence = pb_occurrence(1, 4, 11, REL_TARGET_BETA_RAW, 1)
    target_info = pb_symbol_information(REL_TARGET_BETA_RAW, [])
    if which == "A":
        source_relationships = [
            pb_relationship(REL_TARGET_RAW, is_reference=True),
            # Same endpoints/raw symbols with different flags remain a
            # distinct stored edge (UNIQUE includes all four flags).
            pb_relationship(REL_TARGET_RAW, is_definition=True),
            pb_relationship(
                REL_TARGET_BETA_RAW,
                is_reference=True,
                is_implementation=True,
            ),
            pb_relationship(REL_UNICODE_TARGET_RAW, is_type_definition=True),
            pb_relationship(REL_LOCAL_RAW, is_definition=True),
            # All flags false is still retained raw SCIP evidence.
            pb_relationship(REL_NOFLAG_RAW),
        ]
        source_info = pb_symbol_information(REL_SOURCE_RAW, source_relationships)
        rel_doc = pb_document(
            "src/rel.c",
            [source_occurrence, target_occurrence],
            [source_info, target_info],
        )
        # Same source/target/flags reported by a second document: storage
        # deduplicates to one row with deterministic minimum source_file_id.
        dup_doc = pb_document(
            REL_REL_DUP_PATH,
            [],
            [
                pb_symbol_information(
                    REL_SOURCE_RAW,
                    [pb_relationship(REL_TARGET_RAW, is_reference=True)],
                )
            ],
        )
        unicode_doc = pb_document(
            REL_UNICODE_PATH,
            [],
            [
                pb_symbol_information(
                    REL_UNICODE_SOURCE_RAW,
                    [
                        pb_relationship(
                            REL_UNICODE_EDGE_TARGET_RAW,
                            is_reference=True,
                            is_definition=True,
                        )
                    ],
                )
            ],
        )
        documents = [rel_doc, dup_doc, unicode_doc]
    else:
        source_relationships = [
            pb_relationship(REL_TARGET_RAW, is_reference=True),
            pb_relationship(REL_LOCAL_RAW, is_definition=True),
            pb_relationship(REL_TARGET_BETA_RAW, is_type_definition=True),
        ]
        source_info = pb_symbol_information(REL_SOURCE_RAW, source_relationships)
        documents = [
            pb_document(
                "src/rel.c",
                [source_occurrence, target_occurrence],
                [source_info, target_info],
            )
        ]
    return pb_index(f"file://{repo}", documents)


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


_UNSET = object()


def decode_refs_cursor(raw: str) -> dict:
    """Decode the opaque refs1 cursor payload for independent binding checks."""
    assert isinstance(raw, str) and raw.startswith("refs1:"), raw
    hex_body = raw[len("refs1:") :]
    assert hex_body and len(hex_body) % 2 == 0, raw
    payload = json.loads(bytes.fromhex(hex_body).decode("utf-8"))
    assert isinstance(payload, dict), payload
    return payload


def raw_utf16_position(raw: bytes, byte_offset: int) -> tuple[int, int]:
    """Independent raw-Git-blob byte-offset -> 0-based line/UTF-16 character."""
    assert 0 <= byte_offset <= len(raw), (byte_offset, len(raw))
    before = raw[:byte_offset].decode("utf-8")
    line = before.count("\n")
    line_start = before.rfind("\n") + 1
    character = len(before[line_start:].encode("utf-16-le")) // 2
    return line, character


def check_refs_data_semantics(
    data: dict,
    *,
    expected_snapshot: str | None = None,
    expected_symbol_id: int | None = None,
    expected_exact_path: str | None = None,
    expected_origin: object = _UNSET,
    expected_limit: int | None = None,
    expected_offset: int | None = None,
    cursor_page: bool = False,
    raw_files: dict[str, bytes] | None = None,
    expected_raw_token: str | None = None,
) -> None:
    """Cross-field refs invariants not expressible in standard JSON Schema."""
    is_exact = "exact_path" in data
    if is_exact:
        assert "terminal" in data and "next_offset" not in data, data
    else:
        assert "terminal" not in data and "next_offset" in data, data
        assert "origin" not in data and "limit" not in data, data
    if expected_snapshot is not None:
        assert data["snapshot_id"] == expected_snapshot, data
    if expected_symbol_id is not None:
        assert data["requested_symbol_id"] == expected_symbol_id, data
    if is_exact:
        if expected_exact_path is not None:
            assert data["exact_path"] == expected_exact_path, data
        if expected_origin is not _UNSET:
            assert data["origin"] == expected_origin, data
        if expected_limit is not None:
            assert data["limit"] == expected_limit, data
        assert data["terminal"] == data["complete"], data

    references = data["references"]
    if expected_limit is not None:
        assert len(references) <= expected_limit, (
            len(references),
            expected_limit,
        )
    if is_exact:
        for row in references:
            assert row["path"] == data["exact_path"], (
                row["path"],
                data["exact_path"],
            )
    serialized_sum = sum(
        len(
            json.dumps(
                row, ensure_ascii=False, separators=(",", ":")
            ).encode("utf-8")
        )
        for row in references
    )
    assert data["response_bytes"] == serialized_sum, (
        data["response_bytes"],
        serialized_sum,
    )

    if is_exact:
        assert set(data["work"]) == {
            "posting_rows",
            "ref_rows",
            "target_rows",
            "evidence_rows",
            "sqlite_vm_steps",
        }, data["work"]
    else:
        assert set(data["work"]) == {
            "ref_rows",
            "target_rows",
            "evidence_rows",
        }, data["work"]

    keys: list[tuple[str, int, int]] = []
    for row in references:
        key = (row["path"], row["start_byte"], row["end_byte"])
        if keys:
            assert keys[-1] < key, (keys[-1], key)
        keys.append(key)
        assert 0 <= row["start_byte"] <= row["end_byte"], row
        assert 0 <= row["start_line"] <= row["end_line"], row
        if row["start_line"] == row["end_line"]:
            assert row["start_character"] <= row["end_character"], row
        if raw_files is not None:
            assert row["path"] in raw_files, row["path"]
            raw = raw_files[row["path"]]
            assert 0 <= row["start_byte"] <= row["end_byte"] <= len(raw), row
            assert (
                row["start_line"],
                row["start_character"],
            ) == raw_utf16_position(raw, row["start_byte"]), row
            assert (
                row["end_line"],
                row["end_character"],
            ) == raw_utf16_position(raw, row["end_byte"]), row
            if expected_raw_token is not None:
                assert (
                    raw[row["start_byte"] : row["end_byte"]].decode("utf-8")
                    == expected_raw_token
                ), row

        evidence = row["evidence"]
        evidence_order = [
            (
                item["origin"],
                item["relation"],
                item["rank"],
                item["target_symbol_id"],
            )
            for item in evidence
        ]
        assert evidence_order == sorted(evidence_order), evidence_order
        for item in evidence:
            assert (item["target_symbol_id"] != item["raw_target_symbol_id"]) == item[
                "via_alias"
            ], item
            if item["relation"] in {"primary", "candidate"}:
                assert (
                    item["target_symbol_id"] == data["requested_symbol_id"]
                ), item
            else:
                assert (
                    item["target_symbol_id"] != data["requested_symbol_id"]
                ), item
            if item["relation"] in {"primary", "alias_primary"}:
                assert item["status"] == "resolved" and item["rank"] == 0, item
            elif item["relation"] in {"candidate", "alias_candidate"}:
                assert not (
                    item["status"] == "resolved" and item["rank"] == 0
                ), item

        assert row["origins"] == sorted(set(row["origins"])), row
        assert row["untargeted_origins"] == sorted(
            set(row["untargeted_origins"])
        ), row
        origins_truncated = "origins_truncated" in row
        untargeted_truncated = "untargeted_origins_truncated" in row
        if origins_truncated:
            assert row["origins_truncated"] is True, row
        if untargeted_truncated:
            assert row["untargeted_origins_truncated"] is True, row
        if not origins_truncated:
            assert {item["origin"] for item in evidence} <= set(row["origins"]), row
            assert set(row["untargeted_origins"]) <= set(row["origins"]), row
            if not row["evidence_partial"] and not untargeted_truncated:
                assert set(row["origins"]) == {
                    item["origin"] for item in evidence
                } | set(row["untargeted_origins"]), row

        if not row["evidence_partial"]:
            requested = data["requested_symbol_id"]
            direct_items = [
                item
                for item in evidence
                if item["relation"] in {"primary", "candidate"}
            ]
            alias_items = [
                item
                for item in evidence
                if item["relation"] in {"alias_primary", "alias_candidate"}
            ]
            alias_ids = {item["target_symbol_id"] for item in alias_items}
            assert len(alias_ids) <= 1, row
            # Independently derive store.rs 5433+ selection from evidence:
            # requested/direct evidence wins over alias evidence; alias is used
            # only when no direct evidence exists; other only when both are
            # absent. Never trust row.target_symbol_id to pick the chosen set.
            if direct_items:
                chosen = direct_items
                alias = False
                expected_target = requested
            elif alias_items:
                chosen = alias_items
                alias = True
                expected_target = next(iter(alias_ids))
            else:
                chosen = []
                alias = False
                expected_target = None
            if not chosen:
                expected_relation = "other"
                expected_rank = None
                expected_confidence = None
                expected_scope = None
            else:
                primary_name = "alias_primary" if alias else "primary"
                candidate_name = "alias_candidate" if alias else "candidate"
                all_primary = all(
                    item["relation"] == primary_name for item in chosen
                )
                all_candidate = all(
                    item["relation"] == candidate_name for item in chosen
                )
                expected_relation = (
                    primary_name
                    if all_primary
                    else candidate_name
                    if all_candidate
                    else "alias_mixed"
                    if alias
                    else "mixed"
                )
                ranks = {item["rank"] for item in chosen}
                expected_rank = next(iter(ranks)) if len(ranks) == 1 else None
                scopes = {item["confidence_scope"] for item in chosen}
                if len(scopes) == 1:
                    expected_confidence = "heuristic"
                    expected_scope = next(iter(scopes))
                else:
                    expected_confidence = None
                    expected_scope = None
            assert row["relation"] == expected_relation, row
            assert row["target_symbol_id"] == expected_target, row
            assert row["target_rank"] == expected_rank, row
            assert row["confidence"] == expected_confidence, row
            assert row["confidence_scope"] == expected_scope, row
            resolved_primaries = {
                item["target_symbol_id"]
                for item in evidence
                if item["status"] == "resolved" and item["rank"] == 0
            }
            any_ambiguous = any(
                item["status"] == "ambiguous" for item in evidence
            )
            any_unsupported = any(
                item["status"] == "unsupported" for item in evidence
            )
            if len(resolved_primaries) == 1:
                expected_status = "resolved"
            elif (
                len(resolved_primaries) > 1
                or any_ambiguous
                or bool(evidence)
            ):
                expected_status = "ambiguous"
            elif any_unsupported:
                expected_status = "unsupported"
            else:
                expected_status = "unresolved"
            assert row["status"] == expected_status, row
            if row["primary_conflict"]:
                assert (
                    len(
                        {
                            item["target_symbol_id"]
                            for item in evidence
                            if item["status"] == "resolved" and item["rank"] == 0
                        }
                    )
                    >= 2
                ), row

    cursor = data["next_cursor"]
    if data["complete"]:
        assert cursor is None, data
        if not is_exact:
            assert data["next_offset"] is None, data
    else:
        assert isinstance(cursor, str) and cursor, data
        assert references, data
        payload = decode_refs_cursor(cursor)
        last = references[-1]
        assert payload["snapshot_id"] == data["snapshot_id"], payload
        assert payload["symbol_id"] == data["requested_symbol_id"], payload
        expected_cursor_origin = (
            data["origin"]
            if is_exact
            else (None if expected_origin is _UNSET else expected_origin)
        )
        assert payload["origin"] == expected_cursor_origin, payload
        assert payload["path"] == last["path"], payload
        assert payload["start_byte"] == last["start_byte"], payload
        assert payload["end_byte"] == last["end_byte"], payload
        if is_exact:
            assert data["terminal"] is False, data
            assert payload["v"] == 2, payload
            assert payload.get("exact_path") == data["exact_path"], payload
            assert set(payload) == {
                "v",
                "snapshot_id",
                "symbol_id",
                "origin",
                "path",
                "start_byte",
                "end_byte",
                "exact_path",
            }, payload
        else:
            assert payload["v"] == 1, payload
            assert "exact_path" not in payload, payload
            assert set(payload) == {
                "v",
                "snapshot_id",
                "symbol_id",
                "origin",
                "path",
                "start_byte",
                "end_byte",
            }, payload

    if not is_exact:
        if cursor_page:
            assert data["next_offset"] is None, data
        elif expected_offset is not None:
            expected_next = (
                expected_offset + len(references)
                if not data["complete"]
                and references
                and expected_offset + len(references) <= 10000
                else None
            )
            assert data["next_offset"] == expected_next, (
                data["next_offset"],
                expected_next,
            )
        elif data["next_offset"] is not None:
            assert not data["complete"], data


def check_relationships_data_semantics(
    data: dict,
    *,
    expected_snapshot: str,
    expected_symbol_id: int,
    expected_direction: str,
    expected_origin: str | None = None,
    expected_limit: int | None = None,
    expected_edges: list[dict] | None = None,
    expected_truncated: bool | None = None,
) -> None:
    """Cross-field stored-relationship invariants not expressible in schema."""
    validate("relationships", data)
    limit = 20 if expected_limit is None else expected_limit
    assert 1 <= limit <= 100, limit
    assert data["snapshot_id"] == expected_snapshot, (
        data["snapshot_id"],
        expected_snapshot,
    )
    assert data["symbol_id"] == expected_symbol_id, (
        data["symbol_id"],
        expected_symbol_id,
    )
    assert data["direction"] == expected_direction, (
        data["direction"],
        expected_direction,
    )
    assert data["origin"] == expected_origin, (data["origin"], expected_origin)
    assert data["limit"] == limit, (data["limit"], limit)
    edges = data["edges"]
    assert isinstance(edges, list), data
    assert len(edges) <= limit, (len(edges), limit, data)
    for edge in edges:
        if expected_direction == "incoming":
            assert edge["target_symbol_id"] == expected_symbol_id, (
                "incoming relationship edge target_symbol_id must equal request symbol_id",
                edge,
                expected_symbol_id,
            )
        elif expected_direction == "outgoing":
            assert edge["source_symbol_id"] == expected_symbol_id, (
                "outgoing relationship edge source_symbol_id must equal request symbol_id",
                edge,
                expected_symbol_id,
            )
        else:
            raise AssertionError(f"unsupported expected_direction: {expected_direction!r}")
        if expected_origin is not None:
            assert edge["origin"] == expected_origin, (
                "origin-filtered relationship edge must match request origin",
                edge,
                expected_origin,
            )
        assert isinstance(edge["source_file_id"], int) and not isinstance(
            edge["source_file_id"], bool
        ), ("source_file_id must be a non-null i64", edge)
    ids = [edge["relationship_id"] for edge in edges]
    for previous, current in zip(ids, ids[1:]):
        assert previous < current, (
            "relationship edges must be strictly ascending by relationship_id",
            ids,
        )
    if data["truncated"]:
        assert len(edges) == limit and limit >= 1, (
            "truncated=true requires len(edges) == limit",
            len(edges),
            limit,
        )
    else:
        assert len(edges) <= limit, (len(edges), limit)
    if expected_truncated is not None:
        assert data["truncated"] is expected_truncated, (
            data["truncated"],
            expected_truncated,
        )
    if expected_edges is not None:
        assert edges == expected_edges, (edges, expected_edges)


def check_refs_cumulative_pages(
    pages: list[dict], *, expected_count: int | None = None
) -> list[tuple[str, int, int]]:
    """Independent continuation-chain oracle for real refs pages."""
    assert pages, pages
    ordered: list[tuple[str, int, int]] = []
    seen: set[tuple[str, int, int]] = set()
    for index, page in enumerate(pages):
        is_last = index == len(pages) - 1
        if is_last:
            assert page["complete"] is True, page
            assert page["next_cursor"] is None, page
        else:
            assert page["complete"] is False, page
            assert isinstance(page["next_cursor"], str) and page["next_cursor"], page
        for row in page["references"]:
            key = (row["path"], row["start_byte"], row["end_byte"])
            if ordered:
                assert ordered[-1] < key, (ordered[-1], key)
            assert key not in seen, key
            seen.add(key)
            ordered.append(key)
    if expected_count is not None:
        assert len(ordered) == expected_count, (len(ordered), expected_count)
    return ordered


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
        # valid siblings (file/xref/refs/relationships validated by shared
        # schemas) remain.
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
                elif item["kind"] == "relationships":
                    validate("relationships", item["data"])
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

        # Context response wrapper: file/xref/refs/relationships nested schemas
        # are referenced only for ok=true; item error stays unchanged and
        # exclusive.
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
        # #187: refs success data uses the shared closed refs-response schema;
        # #189: relationships success data uses the shared closed
        # relationships-response schema.
        status, raw_refs_batch, batch_refs = self.post_context_on(
            port,
            snap,
            [{"kind": "refs", "symbol_id": self.helper_symbol, "limit": 1}],
        )
        self.assertEqual(status, 200, batch_refs)
        validate("context_response", batch_refs)
        self.assertTrue(batch_refs["items"][0]["ok"], batch_refs)
        validate("refs", batch_refs["items"][0]["data"])
        check_refs_data_semantics(
            batch_refs["items"][0]["data"],
            expected_snapshot=snap,
            expected_symbol_id=self.helper_symbol,
            expected_origin=None,
            expected_offset=0,
        )
        for label, mutate_refs in (
            ("nested refs empty object", lambda d: d.clear()),
            (
                "nested refs missing references",
                lambda d: d.pop("references"),
            ),
            ("nested refs extra field", lambda d: d.update(extra=1)),
            (
                "nested refs wrong status",
                lambda d: d["references"][0].update(status="made_up"),
            ),
            (
                "nested refs exact/legacy field mixing",
                lambda d: d.update(exact_path="src/a.c"),
            ),
        ):
            bad = copy.deepcopy(batch_refs)
            mutate_refs(bad["items"][0]["data"])
            invalid(cv, bad, label)
        status, raw_rel_batch, batch_rel = self.post_context_on(
            port,
            snap,
            [
                {
                    "kind": "relationships",
                    "symbol_id": self.relationship_source,
                    "direction": "outgoing",
                    "origin": "origin-A",
                    "limit": 20,
                }
            ],
        )
        self.assertEqual(status, 200, batch_rel)
        validate("context_response", batch_rel)
        self.assertTrue(batch_rel["items"][0]["ok"], batch_rel)
        validate("relationships", batch_rel["items"][0]["data"])
        for label, mutate_rel in (
            ("nested relationships empty object", lambda d: d.clear()),
            ("nested relationships extra field", lambda d: d.update(extra=1)),
            (
                "nested relationships wrong direction",
                lambda d: d.update(direction="both"),
            ),
            (
                "nested relationships wrong limit",
                lambda d: d.update(limit=101),
            ),
            (
                "nested relationships edge extra field",
                lambda d: d["edges"][0].update(extra=1),
            ),
            (
                "nested relationships edge wrong source_file_id",
                lambda d: d["edges"][0].update(source_file_id="1"),
            ),
        ):
            bad = copy.deepcopy(batch_rel)
            mutate_rel(bad["items"][0]["data"])
            invalid(cv, bad, label)
        bad = copy.deepcopy(batch_xref)
        bad["items"][0]["kind"] = "relationships"
        bad["items"][0]["data"] = {"any": {"nested": [1, 2, 3]}}
        invalid(cv, bad, "relationships object-only payload now invalid")
        for bad_data in ([], None, "x"):
            bad = copy.deepcopy(batch_xref)
            bad["items"][0]["kind"] = "relationships"
            bad["items"][0]["data"] = bad_data
            invalid(cv, bad, f"relationships nonobject {bad_data!r}")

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


@unittest.skipUnless(BINARY.exists(), f"missing xref binary: {BINARY}")
class RefsDataContractHttpSchemaTest(unittest.TestCase):
    """Real TCP/Git A/B + two-origin SCIP refs contract matrix (#187)."""

    @classmethod
    def _db_path(cls, index: Path) -> Path:
        current = (index / "CURRENT").read_text(encoding="utf-8").strip()
        return index / "generations" / current / "index.sqlite"

    @classmethod
    def _query(cls, index: Path, sql: str, params: tuple = ()):
        con = sqlite3.connect(f"file:{cls._db_path(index)}?mode=ro", uri=True)
        try:
            rows = con.execute(sql, params).fetchall()
        finally:
            con.close()
        return rows

    @classmethod
    def _symbol_id(
        cls, index: Path, name: str, path: str, scheme: str = "l1"
    ) -> int:
        rows = cls._query(
            index,
            "SELECT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id "
            "JOIN files f ON f.id=l.file_id "
            "WHERE s.scheme=? AND s.name=? AND f.path=? LIMIT 1",
            (scheme, name, path),
        )
        assert rows, (index, scheme, name, path)
        return rows[0][0]

    @classmethod
    def setUpClass(cls) -> None:
        cls.tmp = tempfile.TemporaryDirectory()
        root = Path(cls.tmp.name)
        cls.repo = root / "repo"
        cls.index_a = root / "index-a"
        cls.index_b = root / "index-b"
        cls.scip_dir = root / "scip"
        cls.scip_dir.mkdir()
        init_git_repo(cls.repo)
        cls.foo_h = "int foo(void);\n"
        cls.foo_def_a = (
            '#include "../include/foo.h"\nint foo(void) { return 0; }\n'
        )
        cls.foo_def_b = (
            '#include "../include/foo.h"\nint foo(void) { return 1; }\n'
        )
        cls.a_c = (
            '#include "../include/foo.h"\n'
            "int a_one(void) { return foo(); }\n"
            "int a_two(void) { return foo(); }\n"
        )
        cls.partial_c = (
            "int foo(void) { return 0; }\n"
            "int p(void) { return foo(); }\n"
        )
        cls.pair_c = (
            '#include "../include/foo.h"\n'
            "int pair_one(void) { return foo(); }\n"
            "int pair_two(void) { return foo(); }\n"
        )
        cls.pair_extra = (
            '#include "../include/foo.h"\n'
            "int extra(void) { return foo(); }\n"
        )
        cls.unicode_call = (
            '#include "../include/foo.h"\n'
            "int cn(void) { return foo(); }\n"
        )
        cls.nested_call = (
            '#include "../../include/foo.h"\n'
            "int nested(void) { return foo(); }\n"
        )
        cls.case_call = (
            '#include "../include/foo.h"\n'
            "int case_fn(void) { return foo(); }\n"
        )
        cls.l1_fallback = (
            "int fallback_fn(void) { return 0; }\n"
            "int fallback_use(void) { return fallback_fn(); }\n"
        )
        cls.utf16_src = (
            "/* 😀 */ int utf16_target(void) { return utf16_target(); }\n"
            "int utf16_use(void) { return utf16_target(); }\n"
        )
        cls.legacy_target_src = (
            "int legacy_target(void) { return 0; }\n"
            + "".join(
                f"int use_{i}(void) {{ return legacy_target(); }}\n"
                for i in range(6)
            )
            + "int never_used(void) { return 0; }\n"
        )
        cls.many_src = "".join(
            f"int many_{i:03}(void) {{ return foo(); }}\n" for i in range(205)
        )
        cls.same_a = (
            "int same_name(void) { return 11; }\n"
            "int same_use(void) { return same_name(); }\n"
        )
        cls.same_b = (
            "/* B marker */\n"
            "int same_name(void) { return 22; }\n"
            "int same_use(void) { return same_name(); }\n"
        )
        files = {
            "include/foo.h": cls.foo_h,
            "src/foo_def.c": cls.foo_def_a,
            "src/a.c": cls.a_c,
            "src/partial.c": cls.partial_c,
            "src/pair.c": cls.pair_c,
            "src/pair.c.extra.c": cls.pair_extra,
            "src/中文 空格+100%.c": cls.unicode_call,
            "src/nfc/caf\u00e9.c": cls.nested_call,
            "src/nfd/cafe\u0301.c": cls.nested_call,
            "src/Case.c": cls.case_call,
            "src/l1_fallback.c": cls.l1_fallback,
            "src/utf16.c": cls.utf16_src,
            "src/legacy_target.c": cls.legacy_target_src,
            "src/many.c": cls.many_src,
            "src/same.c": cls.same_a,
        }
        for rel, text in files.items():
            write_repo_file(cls.repo, rel, text)
        git_run(cls.repo, "add", "-A")
        git_run(cls.repo, "commit", "-q", "-m", "refs contract A")
        cls.commit_a = git_run(cls.repo, "rev-parse", "HEAD")
        build_xref_index(cls.repo, cls.index_a)
        scip_a = cls.scip_dir / "refs-ctx-a.scip"
        scip_b = cls.scip_dir / "refs-ctx-b.scip"
        scip_a.write_bytes(build_refs_contract_scip(cls.repo, "ctx-a"))
        scip_b.write_bytes(build_refs_contract_scip(cls.repo, "ctx-b"))
        import_context_scip(cls.index_a, scip_a, "ctx-a")
        import_context_scip(cls.index_a, scip_b, "ctx-b")
        cls.snapshot_a = (cls.index_a / "CURRENT").read_text(
            encoding="utf-8"
        ).strip()

        time.sleep(0.02)
        write_repo_file(cls.repo, "src/foo_def.c", cls.foo_def_b)
        write_repo_file(cls.repo, "src/same.c", cls.same_b)
        git_run(cls.repo, "add", "-A")
        git_run(cls.repo, "commit", "-q", "-m", "refs contract B")
        cls.commit_b = git_run(cls.repo, "rev-parse", "HEAD")
        build_xref_index(cls.repo, cls.index_b)
        import_context_scip(cls.index_b, scip_a, "ctx-a")
        import_context_scip(cls.index_b, scip_b, "ctx-b")
        cls.snapshot_b = (cls.index_b / "CURRENT").read_text(
            encoding="utf-8"
        ).strip()
        assert cls.snapshot_a != cls.snapshot_b

        # Future C + dirty worktree after fixed B must never leak into B.
        cls.future_only = "int future_only(void) { return foo(); }\n"
        write_repo_file(cls.repo, "src/future_only.c", cls.future_only)
        write_repo_file(
            cls.repo,
            "src/same.c",
            "/* C future marker */\n" + cls.same_b,
        )
        git_run(cls.repo, "add", "-A")
        git_run(cls.repo, "commit", "-q", "-m", "refs contract C future")
        cls.commit_c = git_run(cls.repo, "rev-parse", "HEAD")
        write_repo_file(
            cls.repo,
            "src/dirty_only.c",
            "int dirty_only_marker(void) { return foo(); }\n",
        )
        write_repo_file(
            cls.repo,
            "src/future_only.c",
            cls.future_only + "/* dirty future */\n",
        )
        assert git_run(cls.repo, "status", "--porcelain") != ""

        def git_blob_map(commit: str) -> dict[str, bytes]:
            result = subprocess.run(
                ["git", "ls-tree", "-r", "-z", "--name-only", commit],
                cwd=cls.repo,
                capture_output=True,
            )
            assert result.returncode == 0, result.stderr
            names = [
                name
                for name in result.stdout.decode("utf-8").split("\0")
                if name
            ]
            return {name: git_blob(cls.repo, commit, name) for name in names}

        cls.raw_a = git_blob_map(cls.commit_a)
        cls.raw_b = git_blob_map(cls.commit_b)
        assert "src/future_only.c" not in cls.raw_b
        assert "src/dirty_only.c" not in cls.raw_b

        actual_cafe = [
            cls._query(
                cls.index_b,
                "SELECT path FROM files WHERE path LIKE 'src/nfc/%' LIMIT 1",
            )[0][0],
            cls._query(
                cls.index_b,
                "SELECT path FROM files WHERE path LIKE 'src/nfd/%' LIMIT 1",
            )[0][0],
            cls._query(
                cls.index_b,
                "SELECT path FROM files WHERE path LIKE 'src/中文%' LIMIT 1",
            )[0][0],
        ]
        cls.unicode_path = actual_cafe[2]
        assert cls.unicode_path in cls.raw_b

        def flip_cafe(path: str) -> str:
            if "caf\u00e9" in path:
                return path.replace("caf\u00e9", "cafe\u0301")
            return path.replace("cafe\u0301", "caf\u00e9")

        cls.nfc_path = actual_cafe[0]
        cls.nfd_path = actual_cafe[1]
        cls.nfc_flipped = flip_cafe(cls.nfc_path)
        cls.nfd_flipped = flip_cafe(cls.nfd_path)

        cls.l1_foo_b = cls._symbol_id(
            cls.index_b, "foo", "src/foo_def.c"
        )
        cls.l1_foo_a = cls._symbol_id(
            cls.index_a, "foo", "src/foo_def.c"
        )
        cls.scip_foo_b = cls._query(
            cls.index_b,
            "SELECT t.symbol_id FROM refs r JOIN ref_targets t ON t.ref_id=r.id "
            "JOIN files f ON f.id=r.file_id "
            "WHERE f.path='src/a.c' AND r.origin='ctx-a' "
            "ORDER BY r.line, r.start_byte LIMIT 1",
        )[0][0]
        cls.scip_foo_a = cls._query(
            cls.index_a,
            "SELECT t.symbol_id FROM refs r JOIN ref_targets t ON t.ref_id=r.id "
            "JOIN files f ON f.id=r.file_id "
            "WHERE f.path='src/a.c' AND r.origin='ctx-a' "
            "ORDER BY r.line, r.start_byte LIMIT 1",
        )[0][0]
        cls.fallback_b = cls._symbol_id(
            cls.index_b, "fallback_fn", "src/l1_fallback.c"
        )
        cls.fallback_a = cls._symbol_id(
            cls.index_a, "fallback_fn", "src/l1_fallback.c"
        )
        cls.utf16_target_b = cls._symbol_id(
            cls.index_b, "utf16_target", "src/utf16.c"
        )
        cls.legacy_target_b = cls._symbol_id(
            cls.index_b, "legacy_target", "src/legacy_target.c"
        )
        cls.never_used_b = cls._symbol_id(
            cls.index_b, "never_used", "src/legacy_target.c"
        )
        cls.same_name_b = cls._symbol_id(
            cls.index_b, "same_name", "src/same.c"
        )
        cls.same_name_a = cls._symbol_id(
            cls.index_a, "same_name", "src/same.c"
        )

        # Old format-22 copy: missing explicit-origin occurrence postings.
        cls.old_index = root / "index-old"
        copy_index_tree(cls.index_b, cls.old_index)
        old_db = cls._db_path(cls.old_index)
        con = sqlite3.connect(old_db)
        try:
            con.execute(
                "DELETE FROM meta WHERE key='ref_origin_occurrence_keys'"
            )
            con.execute("DROP TABLE ref_origin_occurrence_keys")
            con.commit()
        finally:
            con.close()

        # Copied fixed-snapshot DB for real single-occurrence and aggregate
        # evidence-budget paths (only ref_targets rows are added).
        cls.edge_index = root / "index-edge"
        copy_index_tree(cls.index_b, cls.edge_index)
        edge_db = cls._db_path(cls.edge_index)
        con = sqlite3.connect(edge_db)
        try:
            rid = con.execute(
                "SELECT r.id FROM refs r JOIN files f ON f.id=r.file_id "
                "WHERE f.path='src/partial.c' AND r.origin='ctx-a' "
                "ORDER BY r.line DESC, r.start_byte LIMIT 1"
            ).fetchone()[0]
            cls.partial_symbol_id = con.execute(
                "SELECT symbol_id FROM ref_targets WHERE ref_id=? "
                "ORDER BY rank, symbol_id LIMIT 1",
                (rid,),
            ).fetchone()[0]
            con.execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<600) "
                "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence) "
                "SELECT 'scip','partial-ev-'||x,NULL,'c','partial_ev_'||x,'function','ctx-a','heuristic' FROM n"
            )
            con.execute(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence) "
                "SELECT ?, id, 1, 'ctx-a', 'heuristic' FROM symbols "
                "WHERE scheme='scip' AND key LIKE 'partial-ev-%'",
                (rid,),
            )
            many_rids = [
                row[0]
                for row in con.execute(
                    "SELECT r.id FROM refs r JOIN files f ON f.id=r.file_id "
                    "WHERE f.path='src/many.c' AND r.origin='l1'"
                ).fetchall()
            ]
            assert len(many_rids) == 205, len(many_rids)
            con.execute(
                "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<20) "
                "INSERT INTO symbols(scheme,key,raw_symbol,lang,name,kind,origin,confidence) "
                "SELECT 'l1','many-ev-'||x,NULL,'c','many_ev_'||x,'function','l1','heuristic' FROM n"
            )
            extra_ids = [
                row[0]
                for row in con.execute(
                    "SELECT id FROM symbols WHERE scheme='l1' AND key LIKE 'many-ev-%'"
                ).fetchall()
            ]
            assert len(extra_ids) == 20
            con.executemany(
                "INSERT INTO ref_targets(ref_id,symbol_id,rank,origin,confidence) "
                "VALUES(?,?,1,'l1','heuristic')",
                [(ref_id, symbol_id) for ref_id in many_rids for symbol_id in extra_ids],
            )
            con.commit()
        finally:
            con.close()

        cls.server_a = XrefServe(cls.index_a, cls.repo)
        cls.server_b = XrefServe(cls.index_b, cls.repo)
        assert cls.server_a.snapshot_id() == cls.snapshot_a
        assert cls.server_b.snapshot_id() == cls.snapshot_b

    @classmethod
    def tearDownClass(cls) -> None:
        for server in (getattr(cls, "server_a", None), getattr(cls, "server_b", None)):
            if server is not None:
                server.close()
        if hasattr(cls, "tmp"):
            cls.tmp.cleanup()

    def refs_get(
        self,
        port: int,
        snapshot: str | None,
        symbol_id: int,
        *,
        limit: int | None = None,
        origin: str | None = None,
        exact_path: str | None = None,
        cursor: str | None = None,
        offset: int | None = None,
    ) -> tuple[int, object]:
        parts: list[str] = []
        if snapshot is not None:
            parts.append(f"snapshot_id={query_encode(snapshot)}")
        parts.append(f"symbol_id={symbol_id}")
        if limit is not None:
            parts.append(f"limit={limit}")
        if exact_path is not None:
            parts.append(f"exact_path={query_encode(exact_path)}")
        if origin is not None:
            parts.append(f"origin={query_encode(origin)}")
        if cursor is not None:
            parts.append(f"cursor={query_encode(cursor)}")
        if offset is not None:
            parts.append(f"offset={offset}")
        target = "/api/v1/refs?" + "&".join(parts)
        status, _headers, body = http_raw(port, "GET", target)
        return status, json.loads(body) if body else None

    @staticmethod
    def refs_item(
        symbol_id: int,
        *,
        limit: int | object = _UNSET,
        origin: object = _UNSET,
        exact_path: object = _UNSET,
    ) -> dict:
        item: dict[str, object] = {"kind": "refs", "symbol_id": symbol_id}
        if limit is not _UNSET:
            item["limit"] = limit
        if origin is not _UNSET:
            item["origin"] = origin
        if exact_path is not _UNSET:
            item["exact_path"] = exact_path
        return item

    def assert_batch_envelope(
        self, raw: bytes, batch: object, *, complete: bool = True
    ) -> dict:
        self.assertIsInstance(batch, dict)
        validate("context_response", batch)
        self.assertEqual(batch["response_bytes"], len(raw))
        self.assertEqual(batch["schema_version"], 1)
        work = batch["work"]
        self.assertEqual(work["items_requested"], len(batch["items"]))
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
        for index, item in enumerate(batch["items"]):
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
        self.assertEqual(sum(kind_ok.values()), work["successful_items"])
        self.assertIs(batch["complete"], complete)
        if complete:
            self.assertIsNone(batch["partial_reason"])
            self.assertEqual(
                batch["limit_status"],
                {"hit": False, "kind": None, "limit": None, "used": None},
            )
        return batch

    def post_context_items(
        self, port: int, snapshot: str, items: list[dict]
    ) -> tuple[int, bytes, object]:
        return http_post_json(
            port,
            "/api/v1/context",
            {"snapshot_id": snapshot, "items": items},
        )

    def assert_refs_payload(
        self,
        data: dict,
        *,
        snapshot: str,
        symbol_id: int,
        origin: str | None = None,
        exact_path: str | None = None,
        limit: int | None = None,
        expected_offset: int | None = None,
        cursor_page: bool = False,
        raw_files: dict[str, bytes] | None = None,
        expected_raw_token: str | None = None,
    ) -> None:
        validate("refs", data)
        check_refs_data_semantics(
            data,
            expected_snapshot=snapshot,
            expected_symbol_id=symbol_id,
            expected_exact_path=exact_path,
            expected_origin=origin,
            expected_limit=limit,
            expected_offset=expected_offset,
            cursor_page=cursor_page,
            raw_files=raw_files,
            expected_raw_token=expected_raw_token,
        )

    def assert_route_context_refs_parity(
        self,
        port: int,
        snapshot: str,
        symbol_id: int,
        item: dict,
        direct: dict,
        *,
        origin: str | None = None,
        exact_path: str | None = None,
        limit: int | None = None,
        expected_offset: int | None = None,
        raw_files: dict[str, bytes] | None = None,
        expected_raw_token: str | None = None,
    ) -> dict:
        status, raw, batch = self.post_context_items(port, snapshot, [item])
        self.assertEqual(status, 200, batch)
        batch = self.assert_batch_envelope(raw, batch, complete=True)
        out = batch["items"][0]
        self.assertTrue(out["ok"], out)
        self.assertEqual(out["kind"], "refs")
        self.assertEqual(out["data"], direct)
        self.assert_refs_payload(
            out["data"],
            snapshot=snapshot,
            symbol_id=symbol_id,
            origin=origin,
            exact_path=exact_path,
            limit=limit,
            expected_offset=expected_offset,
            raw_files=raw_files,
            expected_raw_token=expected_raw_token,
        )
        return batch

    def assert_typed_error(
        self, status: int, payload: object, expected_status: int, code: str
    ) -> None:
        self.assertEqual(status, expected_status, payload)
        validate("error", payload)
        self.assertEqual(payload["code"], code)
        self.assertFalse(payload["retryable"])

    def test_refs_real_tcp_legacy_parity_origins_pages_and_errors(self) -> None:
        snap = self.snapshot_b
        port = self.server_b.port
        raw = self.raw_b

        # L1 fallback via default, explicit l1, explicit SCIP origin, and an
        # unknown origin (legacy explicit-origin view has l1 fallback).
        for origin in (None, "l1", "ctx-a", "missing-origin"):
            status, direct = self.refs_get(
                port, snap, self.fallback_b, limit=10, origin=origin
            )
            self.assertEqual(status, 200, direct)
            self.assert_refs_payload(
                direct,
                snapshot=snap,
                symbol_id=self.fallback_b,
                origin=origin,
                limit=10,
                expected_offset=0,
                raw_files=raw,
                expected_raw_token="fallback_fn",
            )
            self.assertEqual(len(direct["references"]), 1)
            row = direct["references"][0]
            self.assertEqual(row["path"], "src/l1_fallback.c")
            self.assertEqual(row["origins"], ["l1"])
            self.assertEqual(row["untargeted_origins"], [])
            self.assertEqual(row["status"], "resolved")
            self.assertEqual(row["relation"], "primary")
            self.assertEqual(row["target_symbol_id"], self.fallback_b)
            self.assertEqual(row["target_rank"], 0)
            self.assertEqual(len(row["evidence"]), 1)
            self.assertEqual(row["evidence"][0]["origin"], "l1")
            self.assertEqual(row["evidence"][0]["target_symbol_id"], self.fallback_b)
            self.assertEqual(row["evidence"][0]["raw_target_symbol_id"], self.fallback_b)
            self.assertFalse(row["evidence"][0]["via_alias"])
            self.assert_refs_payload(
                direct,
                snapshot=snap,
                symbol_id=self.fallback_b,
                origin=origin,
                limit=10,
                expected_offset=0,
                raw_files=raw,
                expected_raw_token="fallback_fn",
            )
            item = self.refs_item(self.fallback_b, limit=10, origin=origin)
            self.assert_route_context_refs_parity(
                port,
                snap,
                self.fallback_b,
                item,
                direct,
                origin=origin,
                limit=10,
                expected_offset=0,
                raw_files=raw,
                expected_raw_token="fallback_fn",
            )

        # Two real SCIP origins merged / explicit / fallback views on legacy
        # shape. The first row is the real multi-origin SCIP occurrence.
        for origin in (None, "ctx-a", "ctx-b", "l1", "missing-origin"):
            status, direct = self.refs_get(
                port, snap, self.scip_foo_b, limit=10, origin=origin
            )
            self.assertEqual(status, 200, direct)
            self.assert_refs_payload(
                direct,
                snapshot=snap,
                symbol_id=self.scip_foo_b,
                origin=origin,
                limit=10,
                expected_offset=0,
                raw_files=raw,
                expected_raw_token="foo",
            )
            expected_origins = {
                None: ["ctx-a", "ctx-b"],
                "ctx-a": ["ctx-a"],
                "ctx-b": ["ctx-b"],
            }.get(origin)
            if expected_origins is None:
                self.assertEqual(direct["references"], [], (origin, direct))
                self.assertTrue(direct["complete"])
                self.assertIsNone(direct["next_cursor"])
                self.assertIsNone(direct["next_offset"])
            else:
                self.assertEqual(len(direct["references"]), 1, direct)
                row = direct["references"][0]
                self.assertEqual(row["path"], "src/a.c")
                self.assertEqual(row["origins"], expected_origins, origin)
                self.assertEqual(row["status"], "resolved", origin)
                self.assertEqual(row["relation"], "primary", origin)
                self.assertEqual(row["target_symbol_id"], self.scip_foo_b)
                self.assertEqual(row["target_rank"], 0)
                self.assertEqual(row["confidence"], "heuristic")
                self.assertEqual(row["confidence_scope"], "current")
                evidence = row["evidence"]
                self.assertEqual(
                    [item["origin"] for item in evidence], expected_origins
                )
                self.assertEqual(len(evidence), len(expected_origins))
                self.assertTrue(
                    all(
                        item["target_symbol_id"] == self.scip_foo_b
                        and item["raw_target_symbol_id"] == self.scip_foo_b
                        and item["status"] == "resolved"
                        and item["rank"] == 0
                        and item["relation"] == "primary"
                        and not item["via_alias"]
                        for item in evidence
                    ),
                    evidence,
                )
            item = self.refs_item(self.scip_foo_b, limit=10, origin=origin)
            self.assert_route_context_refs_parity(
                port,
                snap,
                self.scip_foo_b,
                item,
                direct,
                origin=origin,
                limit=10,
                expected_offset=0,
                raw_files=raw,
                expected_raw_token="foo",
            )

        # Legal zero/empty result and terminal empty tail (never_used has no
        # references; legacy offset beyond end is complete empty).
        status, empty = self.refs_get(
            port, snap, self.never_used_b, limit=10
        )
        self.assertEqual(status, 200, empty)
        self.assert_refs_payload(
            empty,
            snapshot=snap,
            symbol_id=self.never_used_b,
            origin=None,
            limit=10,
            expected_offset=0,
            raw_files=raw,
        )
        self.assertEqual(empty["references"], [])
        self.assertTrue(empty["complete"])
        self.assertIsNone(empty["next_cursor"])
        self.assertIsNone(empty["next_offset"])
        self.assert_route_context_refs_parity(
            port,
            snap,
            self.never_used_b,
            self.refs_item(self.never_used_b, limit=10),
            empty,
            origin=None,
            limit=10,
            expected_offset=0,
            raw_files=raw,
        )
        status, tail = self.refs_get(
            port, snap, self.legacy_target_b, limit=2, offset=6
        )
        self.assertEqual(status, 200, tail)
        self.assert_refs_payload(
            tail,
            snapshot=snap,
            symbol_id=self.legacy_target_b,
            origin=None,
            limit=2,
            expected_offset=6,
            raw_files=raw,
            expected_raw_token="legacy_target",
        )
        self.assertEqual(tail["references"], [])
        self.assertTrue(tail["complete"])
        self.assertIsNone(tail["next_cursor"])
        self.assertIsNone(tail["next_offset"])

        # Legacy offset/keyset pagination on 6 real L1 references: context
        # parity for first page, real cursor continuation, no duplicate/missing
        # occurrences, and cursor binding to last returned occurrence.
        status, page1 = self.refs_get(
            port, snap, self.legacy_target_b, limit=2, offset=0
        )
        self.assertEqual(status, 200, page1)
        self.assert_refs_payload(
            page1,
            snapshot=snap,
            symbol_id=self.legacy_target_b,
            origin=None,
            limit=2,
            expected_offset=0,
            raw_files=raw,
            expected_raw_token="legacy_target",
        )
        self.assertFalse(page1["complete"])
        self.assertEqual(len(page1["references"]), 2)
        self.assertEqual(page1["next_offset"], 2)
        self.assertIsNotNone(page1["next_cursor"])
        page1_payload = page1

        # Context parity for the first legacy page also validates the wrapper
        # and exact data equality.
        self.assert_route_context_refs_parity(
            port,
            snap,
            self.legacy_target_b,
            self.refs_item(self.legacy_target_b, limit=2),
            page1_payload,
            origin=None,
            limit=2,
            expected_offset=0,
            raw_files=raw,
            expected_raw_token="legacy_target",
        )

        # Offset page 2 yields the same rows as cursor page 2 except next_offset.
        status, offset_page2 = self.refs_get(
            port, snap, self.legacy_target_b, limit=2, offset=2
        )
        self.assertEqual(status, 200, offset_page2)
        self.assert_refs_payload(
            offset_page2,
            snapshot=snap,
            symbol_id=self.legacy_target_b,
            origin=None,
            limit=2,
            expected_offset=2,
            raw_files=raw,
            expected_raw_token="legacy_target",
        )
        self.assertEqual(offset_page2["next_offset"], 4)

        pages = [page1]
        cursor = page1["next_cursor"]
        assert isinstance(cursor, str)
        while True:
            status, nxt = self.refs_get(
                port,
                snap,
                self.legacy_target_b,
                limit=2,
                cursor=cursor,
            )
            self.assertEqual(status, 200, nxt)
            self.assert_refs_payload(
                nxt,
                snapshot=snap,
                symbol_id=self.legacy_target_b,
                origin=None,
                limit=2,
                cursor_page=True,
                raw_files=raw,
                expected_raw_token="legacy_target",
            )
            self.assertIsNone(nxt["next_offset"])
            pages.append(nxt)
            if nxt["complete"]:
                break
            cursor = nxt["next_cursor"]
            assert isinstance(cursor, str)
        self.assertEqual([len(page["references"]) for page in pages], [2, 2, 2])
        check_refs_cumulative_pages(pages, expected_count=6)
        cursor_page2 = pages[1]
        self.assertEqual(
            [self._row_key(r) for r in cursor_page2["references"]],
            [self._row_key(r) for r in offset_page2["references"]],
        )
        self.assertIsNone(cursor_page2["next_offset"])

        # Same-name different symbol/pin and dirty/future C exclusion.
        for srv, snap_value, raw_files, commit in (
            (self.server_a, self.snapshot_a, self.raw_a, self.commit_a),
            (self.server_b, self.snapshot_b, self.raw_b, self.commit_b),
        ):
            symbol = (
                self.same_name_a
                if srv is self.server_a
                else self.same_name_b
            )
            status, same = self.refs_get(
                srv.port, snap_value, symbol, limit=10
            )
            self.assertEqual(status, 200, same)
            self.assert_refs_payload(
                same,
                snapshot=snap_value,
                symbol_id=symbol,
                origin=None,
                limit=10,
                expected_offset=0,
                raw_files=raw_files,
                expected_raw_token="same_name",
            )
            self.assertEqual(len(same["references"]), 1)
            row = same["references"][0]
            expected_line = 2 if srv is self.server_b else 1
            self.assertEqual(row["path"], "src/same.c")
            self.assertEqual(row["start_line"], expected_line)
            expected_span = raw_token_span(
                git_blob(self.repo, commit, "src/same.c"),
                expected_line,
                "same_name",
            )
            for field in (
                "start_byte",
                "end_byte",
                "start_line",
                "start_character",
                "end_line",
                "end_character",
            ):
                self.assertEqual(row[field], expected_span[field], field)
            self.assert_route_context_refs_parity(
                srv.port,
                snap_value,
                symbol,
                self.refs_item(symbol, limit=10),
                same,
                origin=None,
                limit=10,
                expected_offset=0,
                raw_files=raw_files,
                expected_raw_token="same_name",
            )
        self.assertNotEqual(
            self.refs_get(
                self.server_a.port,
                self.snapshot_a,
                self.same_name_a,
                limit=10,
            )[1],
            self.refs_get(
                self.server_b.port,
                self.snapshot_b,
                self.same_name_b,
                limit=10,
            )[1],
        )
        dirty_serialized = json.dumps(
            self.refs_get(
                port, snap, self.scip_foo_b, limit=1000, origin=None
            )[1],
            ensure_ascii=False,
        )
        self.assertNotIn("dirty_only", dirty_serialized)
        self.assertNotIn("future_only", dirty_serialized)
        self.assertNotIn("C future marker", dirty_serialized)

        # Typed GET/context errors and sibling preservation.
        status, wrong_pin = self.refs_get(
            port, self.snapshot_a, self.fallback_b, limit=10
        )
        self.assert_typed_error(status, wrong_pin, 409, "snapshot_mismatch")
        status, missing = self.refs_get(
            port, snap, 999_999_999, limit=10
        )
        self.assert_typed_error(status, missing, 404, "not_found")
        status, raw_batch, batch = self.post_context_items(
            port,
            self.snapshot_a,
            [self.refs_item(self.fallback_b, limit=10)],
        )
        self.assertEqual(status, 409, batch)
        validate("error", batch)
        self.assertEqual(batch["code"], "snapshot_mismatch")
        self.assertNotIn("items", batch)

        status, raw_batch, batch = self.post_context_items(
            port,
            snap,
            [
                self.refs_item(self.fallback_b, limit=10),
                self.refs_item(999_999_999, limit=10),
                self.refs_item(self.legacy_target_b, limit=2),
            ],
        )
        self.assertEqual(status, 200, batch)
        batch = self.assert_batch_envelope(raw_batch, batch, complete=True)
        self.assertTrue(batch["items"][0]["ok"])
        self.assertFalse(batch["items"][1]["ok"])
        self.assertNotIn("data", batch["items"][1])
        validate("context_item_error", batch["items"][1]["error"])
        self.assertEqual(batch["items"][1]["error"]["code"], "not_found")
        self.assertTrue(batch["items"][2]["ok"])
        validate("refs", batch["items"][0]["data"])
        validate("refs", batch["items"][2]["data"])
        self.assertEqual(batch["work"]["refs_items_ok"], 2)
        self.assertEqual(batch["work"]["failed_items"], 1)

    @staticmethod
    def _row_key(row: dict) -> tuple[str, int, int]:
        return (row["path"], row["start_byte"], row["end_byte"])

    def test_refs_real_tcp_exact_path_parity_unicode_origins_pages_and_errors(
        self,
    ) -> None:
        snap = self.snapshot_b
        port = self.server_b.port
        raw = self.raw_b

        # Exact path scip route across merged/explicit/unknown origins.
        for origin in (None, "ctx-a", "ctx-b", "l1", "missing-origin"):
            status, direct = self.refs_get(
                port,
                snap,
                self.scip_foo_b,
                limit=10,
                origin=origin,
                exact_path="src/a.c",
            )
            self.assertEqual(status, 200, direct)
            self.assert_refs_payload(
                direct,
                snapshot=snap,
                symbol_id=self.scip_foo_b,
                origin=origin,
                exact_path="src/a.c",
                limit=10,
                raw_files=raw,
                expected_raw_token="foo",
            )
            if origin in (None, "ctx-a", "ctx-b"):
                self.assertEqual(len(direct["references"]), 1)
                row = direct["references"][0]
                expected_origins = {
                    None: ["ctx-a", "ctx-b"],
                    "ctx-a": ["ctx-a"],
                    "ctx-b": ["ctx-b"],
                }[origin]
                self.assertEqual(row["path"], "src/a.c")
                self.assertEqual(row["origins"], expected_origins)
                self.assertEqual(len(row["evidence"]), len(expected_origins))
                self.assertEqual(
                    [e["origin"] for e in row["evidence"]], expected_origins
                )
                self.assertTrue(row["primary_is_final"])
                self.assertEqual(row["status"], "resolved")
                self.assertEqual(row["target_symbol_id"], self.scip_foo_b)
            else:
                self.assertEqual(direct["references"], [])
                self.assertTrue(direct["complete"])
                self.assertTrue(direct["terminal"])
                self.assertIsNone(direct["next_cursor"])
            item = self.refs_item(
                self.scip_foo_b,
                limit=10,
                origin=origin,
                exact_path="src/a.c",
            )
            self.assert_route_context_refs_parity(
                port,
                snap,
                self.scip_foo_b,
                item,
                direct,
                origin=origin,
                exact_path="src/a.c",
                limit=10,
                raw_files=raw,
                expected_raw_token="foo",
            )

        # L1 fallback path (no SCIP coverage for pair.c) and exact prefix
        # isolation: pair.c vs pair.c.extra.c.
        for origin in (None, "ctx-a", "missing-origin"):
            status, pair = self.refs_get(
                port,
                snap,
                self.l1_foo_b,
                limit=10,
                origin=origin,
                exact_path="src/pair.c",
            )
            self.assertEqual(status, 200, pair)
            self.assert_refs_payload(
                pair,
                snapshot=snap,
                symbol_id=self.l1_foo_b,
                origin=origin,
                exact_path="src/pair.c",
                limit=10,
                raw_files=raw,
                expected_raw_token="foo",
            )
            self.assertEqual(len(pair["references"]), 2)
            for row in pair["references"]:
                self.assertEqual(row["path"], "src/pair.c")
                self.assertEqual(row["origins"], ["l1"])
                self.assertEqual(row["evidence"][0]["origin"], "l1")
                self.assertEqual(row["status"], "resolved")
                self.assertEqual(row["relation"], "primary")
            self.assert_route_context_refs_parity(
                port,
                snap,
                self.l1_foo_b,
                self.refs_item(
                    self.l1_foo_b,
                    limit=10,
                    origin=origin,
                    exact_path="src/pair.c",
                ),
                pair,
                origin=origin,
                exact_path="src/pair.c",
                limit=10,
                raw_files=raw,
                expected_raw_token="foo",
            )
        status, pair_extra = self.refs_get(
            port,
            snap,
            self.l1_foo_b,
            limit=10,
            exact_path="src/pair.c.extra.c",
        )
        self.assertEqual(status, 200, pair_extra)
        self.assert_refs_payload(
            pair_extra,
            snapshot=snap,
            symbol_id=self.l1_foo_b,
            origin=None,
            exact_path="src/pair.c.extra.c",
            limit=10,
            raw_files=raw,
            expected_raw_token="foo",
        )
        self.assertEqual(len(pair_extra["references"]), 1)
        self.assertEqual(pair_extra["references"][0]["path"], "src/pair.c.extra.c")

        # Literal CJK/space/+/% path and NFC/NFD exact paths; flipped
        # normalization, case and missing/future/dirty paths are complete empty.
        for literal_path in (
            self.unicode_path,
            self.nfc_path,
            self.nfd_path,
        ):
            status, literal = self.refs_get(
                port,
                snap,
                self.l1_foo_b,
                limit=10,
                exact_path=literal_path,
            )
            self.assertEqual(status, 200, literal)
            self.assert_refs_payload(
                literal,
                snapshot=snap,
                symbol_id=self.l1_foo_b,
                origin=None,
                exact_path=literal_path,
                limit=10,
                raw_files=raw,
                expected_raw_token="foo",
            )
            self.assertEqual(literal["exact_path"], literal_path)
            self.assertEqual(len(literal["references"]), 1)
            self.assertEqual(literal["references"][0]["path"], literal_path)
            self.assert_route_context_refs_parity(
                port,
                snap,
                self.l1_foo_b,
                self.refs_item(
                    self.l1_foo_b,
                    limit=10,
                    exact_path=literal_path,
                ),
                literal,
                origin=None,
                exact_path=literal_path,
                limit=10,
                raw_files=raw,
                expected_raw_token="foo",
            )
        for miss_path in (
            self.nfc_flipped,
            self.nfd_flipped,
            "src/case.c",
            "src/nonexistent.c",
            "src/future_only.c",
            "src/dirty_only.c",
        ):
            status, miss = self.refs_get(
                port,
                snap,
                self.l1_foo_b,
                limit=10,
                exact_path=miss_path,
            )
            self.assertEqual(status, 200, (miss_path, miss))
            self.assert_refs_payload(
                miss,
                snapshot=snap,
                symbol_id=self.l1_foo_b,
                origin=None,
                exact_path=miss_path,
                limit=10,
                raw_files=raw,
            )
            self.assertEqual(miss["references"], [], miss_path)
            self.assertTrue(miss["complete"], miss_path)
            self.assertTrue(miss["terminal"], miss_path)
            self.assertIsNone(miss["next_cursor"], miss_path)
            self.assertEqual(miss["work"]["posting_rows"], 0, miss_path)
            self.assertEqual(miss["exact_path"], miss_path)
            self.assert_route_context_refs_parity(
                port,
                snap,
                self.l1_foo_b,
                self.refs_item(
                    self.l1_foo_b, limit=10, exact_path=miss_path
                ),
                miss,
                origin=None,
                exact_path=miss_path,
                limit=10,
                raw_files=raw,
            )
        status, case_exact = self.refs_get(
            port,
            snap,
            self.l1_foo_b,
            limit=10,
            exact_path="src/Case.c",
        )
        self.assertEqual(status, 200, case_exact)
        self.assertEqual(len(case_exact["references"]), 1)
        self.assertEqual(case_exact["references"][0]["path"], "src/Case.c")

        # Raw UTF-16 vs byte coordinate oracle (emoji before identifier).
        status, utf16 = self.refs_get(
            port,
            snap,
            self.utf16_target_b,
            limit=10,
            exact_path="src/utf16.c",
        )
        self.assertEqual(status, 200, utf16)
        self.assert_refs_payload(
            utf16,
            snapshot=snap,
            symbol_id=self.utf16_target_b,
            origin=None,
            exact_path="src/utf16.c",
            limit=10,
            raw_files=raw,
            expected_raw_token="utf16_target",
        )
        self.assertEqual(len(utf16["references"]), 2)
        line0_row = next(
            row for row in utf16["references"] if row["start_line"] == 0
        )
        self.assertNotEqual(line0_row["start_byte"], line0_row["start_character"])
        self.assertEqual(line0_row["end_line"], 0)
        self.assertEqual(line0_row["start_byte"] - line0_row["start_character"], 2)
        self.assert_route_context_refs_parity(
            port,
            snap,
            self.utf16_target_b,
            self.refs_item(
                self.utf16_target_b,
                limit=10,
                exact_path="src/utf16.c",
            ),
            utf16,
            origin=None,
            exact_path="src/utf16.c",
            limit=10,
            raw_files=raw,
            expected_raw_token="utf16_target",
        )

        # Same-name different pin in exact mode too; wrong pin/404/validation
        # errors stay typed and context item errors preserve valid siblings.
        for srv, snap_value, raw_files, symbol, line in (
            (
                self.server_a,
                self.snapshot_a,
                self.raw_a,
                self.same_name_a,
                1,
            ),
            (
                self.server_b,
                self.snapshot_b,
                self.raw_b,
                self.same_name_b,
                2,
            ),
        ):
            status, same = self.refs_get(
                srv.port,
                snap_value,
                symbol,
                limit=10,
                exact_path="src/same.c",
            )
            self.assertEqual(status, 200, same)
            self.assert_refs_payload(
                same,
                snapshot=snap_value,
                symbol_id=symbol,
                origin=None,
                exact_path="src/same.c",
                limit=10,
                raw_files=raw_files,
                expected_raw_token="same_name",
            )
            self.assertEqual(len(same["references"]), 1)
            self.assertEqual(same["references"][0]["start_line"], line)
            self.assert_route_context_refs_parity(
                srv.port,
                snap_value,
                symbol,
                self.refs_item(
                    symbol, limit=10, exact_path="src/same.c"
                ),
                same,
                origin=None,
                exact_path="src/same.c",
                limit=10,
                raw_files=raw_files,
                expected_raw_token="same_name",
            )

        status, wrong_pin = self.refs_get(
            port,
            self.snapshot_a,
            self.scip_foo_b,
            limit=10,
            exact_path="src/a.c",
        )
        self.assert_typed_error(status, wrong_pin, 409, "snapshot_mismatch")
        status, missing_sym = self.refs_get(
            port,
            snap,
            999_999_999,
            limit=10,
            exact_path="src/a.c",
        )
        self.assert_typed_error(status, missing_sym, 404, "not_found")
        status, no_pin = self.refs_get(
            port,
            None,
            self.scip_foo_b,
            limit=10,
            exact_path="src/a.c",
        )
        self.assert_typed_error(status, no_pin, 400, "bad_request")
        status, bad_path = self.refs_get(
            port,
            snap,
            self.l1_foo_b,
            limit=10,
            exact_path="../escape.c",
        )
        self.assert_typed_error(status, bad_path, 400, "bad_request")
        status, offset_exact = self.refs_get(
            port,
            snap,
            self.l1_foo_b,
            limit=10,
            exact_path="src/pair.c",
            offset=1,
        )
        self.assert_typed_error(status, offset_exact, 400, "bad_request")

        bad_items = [
            {
                "kind": "file",
                "path": "src/a.c",
                "start_line": 0,
                "end_line": 1,
            },
            self.refs_item(
                self.scip_foo_b,
                limit=10,
                exact_path="src/a.c",
            ),
            self.refs_item(self.scip_foo_b, exact_path=None),
            self.refs_item(self.scip_foo_b, exact_path=5),
            self.refs_item(self.scip_foo_b, exact_path=""),
            self.refs_item(self.scip_foo_b, exact_path="../escape.c"),
            self.refs_item(
                self.scip_foo_b, limit=0, exact_path="src/a.c"
            ),
            self.refs_item(
                self.scip_foo_b, limit=1001, exact_path="src/a.c"
            ),
            self.refs_item(
                self.scip_foo_b,
                limit=10,
                exact_path="src/a.c",
                origin="ctx-a",
                # offset is only legal raw in request schema; inject raw
            ),
            self.refs_item(
                999_999_999, limit=10, exact_path="src/a.c"
            ),
            self.refs_item(
                self.l1_foo_b, limit=10, exact_path="src/pair.c"
            ),
        ]
        bad_items[8]["offset"] = 1
        status, raw_batch, batch = self.post_context_items(
            port, snap, bad_items
        )
        self.assertEqual(status, 200, batch)
        batch = self.assert_batch_envelope(raw_batch, batch, complete=True)
        self.assertTrue(batch["items"][0]["ok"])
        validate("file", batch["items"][0]["data"])
        self.assertTrue(batch["items"][1]["ok"])
        validate("refs", batch["items"][1]["data"])
        for index in (2, 3, 4, 5, 6, 7, 8):
            item = batch["items"][index]
            self.assertFalse(item["ok"], item)
            self.assertNotIn("data", item)
            validate("context_item_error", item["error"])
            self.assertEqual(item["error"]["code"], "bad_request", item)
        self.assertFalse(batch["items"][9]["ok"])
        self.assertNotIn("data", batch["items"][9])
        self.assertEqual(batch["items"][9]["error"]["code"], "not_found")
        self.assertTrue(batch["items"][10]["ok"])
        validate("refs", batch["items"][10]["data"])
        self.assertEqual(batch["work"]["refs_items_ok"], 2)
        self.assertEqual(batch["work"]["failed_items"], 8)

        status, raw_batch, batch = self.post_context_items(
            port,
            self.snapshot_a,
            [self.refs_item(self.scip_foo_b, limit=10, exact_path="src/a.c")],
        )
        self.assertEqual(status, 409, batch)
        validate("error", batch)
        self.assertEqual(batch["code"], "snapshot_mismatch")
        self.assertNotIn("items", batch)

    def test_refs_real_tcp_partial_budget_old_format22_and_cursor_isolation(
        self,
    ) -> None:
        raw = self.raw_b
        snap = self.snapshot_b
        with XrefServe(self.edge_index, self.repo) as edge:
            snap_edge = edge.snapshot_id()
            self.assertEqual(snap_edge, snap)
            # Single real occurrence partial (600 injected target tuples,
            # observed evidence capped at 512): inner partial is legal complete
            # data, top-level partial_reason stays null for this occurrence cut.
            for exact_path in (None, "src/partial.c"):
                status, partial = self.refs_get(
                    edge.port,
                    snap_edge,
                    self.partial_symbol_id,
                    limit=10,
                    origin="ctx-a",
                    exact_path=exact_path,
                )
                self.assertEqual(status, 200, partial)
                self.assert_refs_payload(
                    partial,
                    snapshot=snap_edge,
                    symbol_id=self.partial_symbol_id,
                    origin="ctx-a",
                    exact_path=exact_path,
                    limit=10,
                    expected_offset=0 if exact_path is None else None,
                    raw_files=raw,
                    expected_raw_token="foo",
                )
                self.assertEqual(len(partial["references"]), 1)
                row = partial["references"][0]
                self.assertTrue(partial["complete"])
                self.assertIsNone(partial["next_cursor"])
                self.assertTrue(partial["evidence_budget_reached"])
                self.assertFalse(partial["evidence_complete"])
                self.assertIsNone(partial["partial_reason"])
                self.assertTrue(row["evidence_partial"])
                self.assertFalse(row["primary_is_final"])
                self.assertIn("evidence budget reached", row["partial_reason"])
                self.assertEqual(len(row["evidence"]), 512)
                item = self.refs_item(
                    self.partial_symbol_id,
                    limit=10,
                    origin="ctx-a",
                    **(
                        {"exact_path": "src/partial.c"}
                        if exact_path is not None
                        else {}
                    ),
                )
                batch = self.assert_route_context_refs_parity(
                    edge.port,
                    snap_edge,
                    self.partial_symbol_id,
                    item,
                    partial,
                    origin="ctx-a",
                    exact_path=exact_path,
                    limit=10,
                    expected_offset=0 if exact_path is None else None,
                    raw_files=raw,
                    expected_raw_token="foo",
                )
                self.assertTrue(batch["complete"])

            # Exact path aggregate page budget (22 evidence tuples/occurrence):
            # page1 defers the cross-budget occurrence and reports a page-level
            # partial_reason; cursor page2 completes all 205 real occurrences.
            status, many1 = self.refs_get(
                edge.port,
                snap_edge,
                self.l1_foo_b,
                limit=200,
                exact_path="src/many.c",
            )
            self.assertEqual(status, 200, many1)
            self.assert_refs_payload(
                many1,
                snapshot=snap_edge,
                symbol_id=self.l1_foo_b,
                origin=None,
                exact_path="src/many.c",
                limit=200,
                raw_files=raw,
                expected_raw_token="foo",
            )
            self.assertEqual(len(many1["references"]), 186)
            self.assertFalse(many1["complete"])
            self.assertFalse(many1["terminal"])
            self.assertTrue(many1["evidence_budget_reached"])
            self.assertTrue(many1["evidence_complete"])
            self.assertEqual(
                many1["partial_reason"], "request evidence budget reached"
            )
            self.assertIsNotNone(many1["next_cursor"])
            self.assertTrue(
                all(len(row["evidence"]) == 22 for row in many1["references"])
            )
            self.assertTrue(
                all(not row["evidence_partial"] for row in many1["references"])
            )
            self.assert_route_context_refs_parity(
                edge.port,
                snap_edge,
                self.l1_foo_b,
                self.refs_item(
                    self.l1_foo_b, limit=200, exact_path="src/many.c"
                ),
                many1,
                origin=None,
                exact_path="src/many.c",
                limit=200,
                raw_files=raw,
                expected_raw_token="foo",
            )
            pages = [many1]
            cursor = many1["next_cursor"]
            assert isinstance(cursor, str)
            while True:
                status, nxt = self.refs_get(
                    edge.port,
                    snap_edge,
                    self.l1_foo_b,
                    limit=200,
                    exact_path="src/many.c",
                    cursor=cursor,
                )
                self.assertEqual(status, 200, nxt)
                self.assert_refs_payload(
                    nxt,
                    snapshot=snap_edge,
                    symbol_id=self.l1_foo_b,
                    origin=None,
                    exact_path="src/many.c",
                    limit=200,
                    raw_files=raw,
                    expected_raw_token="foo",
                )
                pages.append(nxt)
                if nxt["complete"]:
                    break
                cursor = nxt["next_cursor"]
                assert isinstance(cursor, str)
            self.assertEqual([len(page["references"]) for page in pages], [186, 19])
            self.assertTrue(pages[-1]["terminal"])
            self.assertTrue(pages[-1]["complete"])
            self.assertIsNone(pages[-1]["next_cursor"])
            check_refs_cumulative_pages(pages, expected_count=205)

            # Legacy shape aggregate page budget over real mixed-evidence
            # occurrences (212 l1 foo occurrences; first page hits 4096 tuples
            # and emits page-level partial_reason; cursor continuation completes).
            status, legacy_many1 = self.refs_get(
                edge.port,
                snap_edge,
                self.l1_foo_b,
                limit=1000,
            )
            self.assertEqual(status, 200, legacy_many1)
            self.assert_refs_payload(
                legacy_many1,
                snapshot=snap_edge,
                symbol_id=self.l1_foo_b,
                origin=None,
                limit=1000,
                expected_offset=0,
                raw_files=raw,
                expected_raw_token="foo",
            )
            self.assertEqual(len(legacy_many1["references"]), 187)
            self.assertFalse(legacy_many1["complete"])
            self.assertTrue(legacy_many1["evidence_budget_reached"])
            self.assertTrue(legacy_many1["evidence_complete"])
            self.assertEqual(
                legacy_many1["partial_reason"], "request evidence budget reached"
            )
            self.assertEqual(legacy_many1["next_offset"], 187)
            self.assertIsNotNone(legacy_many1["next_cursor"])
            self.assert_route_context_refs_parity(
                edge.port,
                snap_edge,
                self.l1_foo_b,
                self.refs_item(self.l1_foo_b, limit=1000),
                legacy_many1,
                origin=None,
                limit=1000,
                expected_offset=0,
                raw_files=raw,
                expected_raw_token="foo",
            )
            legacy_pages = [legacy_many1]
            cursor = legacy_many1["next_cursor"]
            assert isinstance(cursor, str)
            while True:
                status, nxt = self.refs_get(
                    edge.port,
                    snap_edge,
                    self.l1_foo_b,
                    limit=1000,
                    cursor=cursor,
                )
                self.assertEqual(status, 200, nxt)
                self.assert_refs_payload(
                    nxt,
                    snapshot=snap_edge,
                    symbol_id=self.l1_foo_b,
                    origin=None,
                    limit=1000,
                    cursor_page=True,
                    raw_files=raw,
                    expected_raw_token="foo",
                )
                self.assertIsNone(nxt["next_offset"])
                legacy_pages.append(nxt)
                if nxt["complete"]:
                    break
                cursor = nxt["next_cursor"]
                assert isinstance(cursor, str)
            self.assertEqual(
                [len(page["references"]) for page in legacy_pages],
                [187, 25],
            )
            check_refs_cumulative_pages(legacy_pages, expected_count=212)

            # Cursor mode isolation and binding errors on real TCP.
            status, exact_first = self.refs_get(
                edge.port,
                snap_edge,
                self.l1_foo_b,
                limit=1,
                exact_path="src/pair.c",
            )
            self.assertEqual(status, 200, exact_first)
            exact_cursor = exact_first["next_cursor"]
            assert isinstance(exact_cursor, str)
            status, legacy_first = self.refs_get(
                edge.port,
                snap_edge,
                self.legacy_target_b,
                limit=1,
            )
            self.assertEqual(status, 200, legacy_first)
            legacy_cursor = legacy_first["next_cursor"]
            assert isinstance(legacy_cursor, str)
            for args, code in (
                (
                    dict(
                        symbol_id=self.legacy_target_b,
                        limit=1,
                        cursor=exact_cursor,
                    ),
                    "bad_request",
                ),
                (
                    dict(
                        symbol_id=self.l1_foo_b,
                        limit=1,
                        exact_path="src/pair.c",
                        cursor=legacy_cursor,
                    ),
                    "bad_request",
                ),
                (
                    dict(
                        symbol_id=self.l1_foo_b,
                        limit=1,
                        exact_path="src/pair.c.extra.c",
                        cursor=exact_cursor,
                    ),
                    "bad_request",
                ),
                (
                    dict(
                        symbol_id=self.l1_foo_b,
                        limit=1,
                        origin="ctx-a",
                        exact_path="src/pair.c",
                        cursor=exact_cursor,
                    ),
                    "bad_request",
                ),
                (
                    dict(
                        symbol_id=self.legacy_target_b,
                        limit=1,
                        exact_path="src/pair.c",
                        cursor=exact_cursor,
                    ),
                    "bad_request",
                ),
            ):
                status, err = self.refs_get(
                    edge.port, snap_edge, **args
                )
                self.assert_typed_error(status, err, 400, code)
            # Cross-pin cursor on real A server is typed 409.
            status, cross_pin = self.refs_get(
                self.server_a.port,
                self.snapshot_a,
                self.l1_foo_a,
                limit=1,
                exact_path="src/pair.c",
                cursor=exact_cursor,
            )
            self.assert_typed_error(status, cross_pin, 409, "snapshot_mismatch")

        # Old format-22 copy without explicit-origin occurrence postings:
        # legacy default/explicit-origin and exact default remain supported;
        # exact explicit-origin fails closed with typed unavailable and siblings
        # survive; no implicit rebuild/write changes the snapshot DB.
        old_current = (self.old_index / "CURRENT").read_text(
            encoding="utf-8"
        ).strip()
        with XrefServe(self.old_index, self.repo) as old:
            snap_old = old.snapshot_id()
            self.assertEqual(snap_old, snap)
            status, old_legacy_default = self.refs_get(
                old.port, snap_old, self.scip_foo_b, limit=10
            )
            self.assertEqual(status, 200, old_legacy_default)
            self.assert_refs_payload(
                old_legacy_default,
                snapshot=snap_old,
                symbol_id=self.scip_foo_b,
                origin=None,
                limit=10,
                expected_offset=0,
                raw_files=raw,
                expected_raw_token="foo",
            )
            self.assertGreater(len(old_legacy_default["references"]), 0)
            status, old_legacy_origin = self.refs_get(
                old.port,
                snap_old,
                self.scip_foo_b,
                limit=10,
                origin="ctx-a",
            )
            self.assertEqual(status, 200, old_legacy_origin)
            self.assert_refs_payload(
                old_legacy_origin,
                snapshot=snap_old,
                symbol_id=self.scip_foo_b,
                origin="ctx-a",
                limit=10,
                expected_offset=0,
                raw_files=raw,
                expected_raw_token="foo",
            )
            self.assertGreater(len(old_legacy_origin["references"]), 0)
            self.assert_route_context_refs_parity(
                old.port,
                snap_old,
                self.scip_foo_b,
                self.refs_item(
                    self.scip_foo_b, limit=10, origin="ctx-a"
                ),
                old_legacy_origin,
                origin="ctx-a",
                limit=10,
                expected_offset=0,
                raw_files=raw,
                expected_raw_token="foo",
            )
            status, old_exact_default = self.refs_get(
                old.port,
                snap_old,
                self.scip_foo_b,
                limit=10,
                exact_path="src/a.c",
            )
            self.assertEqual(status, 200, old_exact_default)
            self.assert_refs_payload(
                old_exact_default,
                snapshot=snap_old,
                symbol_id=self.scip_foo_b,
                origin=None,
                exact_path="src/a.c",
                limit=10,
                raw_files=raw,
                expected_raw_token="foo",
            )
            self.assertGreater(len(old_exact_default["references"]), 0)
            self.assert_route_context_refs_parity(
                old.port,
                snap_old,
                self.scip_foo_b,
                self.refs_item(
                    self.scip_foo_b, limit=10, exact_path="src/a.c"
                ),
                old_exact_default,
                origin=None,
                exact_path="src/a.c",
                limit=10,
                raw_files=raw,
                expected_raw_token="foo",
            )
            status, old_exact_origin = self.refs_get(
                old.port,
                snap_old,
                self.scip_foo_b,
                limit=10,
                origin="ctx-a",
                exact_path="src/a.c",
            )
            self.assert_typed_error(
                status, old_exact_origin, 409, "refs_exact_path_unavailable"
            )
            self.assertIn(
                "ref_origin_occurrence_keys", old_exact_origin["error"]
            )
            self.assertIn("rebuild", old_exact_origin["error"])

            status, raw_batch, batch = self.post_context_items(
                old.port,
                snap_old,
                [
                    self.refs_item(
                        self.scip_foo_b, limit=10, exact_path="src/a.c"
                    ),
                    self.refs_item(
                        self.scip_foo_b,
                        limit=10,
                        origin="ctx-a",
                        exact_path="src/a.c",
                    ),
                    self.refs_item(
                        self.scip_foo_b, limit=10, origin="ctx-a"
                    ),
                    self.refs_item(
                        self.scip_foo_b, limit=10, exact_path="src/a.c"
                    ),
                ],
            )
            self.assertEqual(status, 200, batch)
            batch = self.assert_batch_envelope(raw_batch, batch, complete=True)
            self.assertTrue(batch["items"][0]["ok"])
            validate("refs", batch["items"][0]["data"])
            self.assertEqual(
                batch["items"][0]["data"], old_exact_default
            )
            self.assertFalse(batch["items"][1]["ok"])
            self.assertNotIn("data", batch["items"][1])
            validate("context_item_error", batch["items"][1]["error"])
            self.assertEqual(
                batch["items"][1]["error"]["code"],
                "refs_exact_path_unavailable",
            )
            self.assertFalse(batch["items"][1]["error"]["retryable"])
            self.assertTrue(batch["items"][2]["ok"])
            validate("refs", batch["items"][2]["data"])
            self.assertTrue(batch["items"][3]["ok"])
            validate("refs", batch["items"][3]["data"])
            self.assertEqual(batch["work"]["refs_items_ok"], 3)
            self.assertEqual(batch["work"]["failed_items"], 1)

        self.assertEqual(
            (self.old_index / "CURRENT").read_text(encoding="utf-8").strip(),
            old_current,
        )
        con = sqlite3.connect(f"file:{self._db_path(self.old_index)}?mode=ro", uri=True)
        try:
            self.assertEqual(
                con.execute(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' "
                    "AND name='ref_origin_occurrence_keys'"
                ).fetchone()[0],
                0,
            )
            self.assertEqual(
                con.execute(
                    "SELECT COUNT(*) FROM meta WHERE key='ref_origin_occurrence_keys'"
                ).fetchone()[0],
                0,
            )
        finally:
            con.close()


    def test_refs_schema_mutations_semantic_oracle_and_wrapper(self) -> None:
        snap = self.snapshot_b
        port = self.server_b.port
        raw = self.raw_b
        validator = VALIDATORS["refs"]

        def recompute_response_bytes(payload: dict) -> None:
            payload["response_bytes"] = sum(
                len(
                    json.dumps(
                        row, ensure_ascii=False, separators=(",", ":")
                    ).encode("utf-8")
                )
                for row in payload["references"]
            )

        def encode_refs_cursor(payload: dict) -> str:
            body = json.dumps(
                payload, ensure_ascii=False, separators=(",", ":")
            ).encode("utf-8")
            return "refs1:" + body.hex()

        def accept(payload: dict, label: str) -> None:
            validator.validate(payload)

        def invalid(payload: dict, label: str) -> None:
            with self.assertRaises(ValidationError, msg=label):
                validator.validate(payload)

        def expect_helper_reject(
            payload: dict, label: str, **kwargs: object
        ) -> None:
            validator.validate(payload)
            with self.assertRaises(AssertionError, msg=label):
                check_refs_data_semantics(payload, **kwargs)

        # Real legal payloads: complete legacy, legacy continuation, exact
        # complete multi-row, exact continuation, exact empty, and edge partial
        # (single occurrence + page-level aggregate budget).
        status, legacy = self.refs_get(
            port, snap, self.fallback_b, limit=10
        )
        self.assertEqual(status, 200, legacy)
        status, exact = self.refs_get(
            port, snap, self.scip_foo_b, limit=10, exact_path="src/a.c"
        )
        self.assertEqual(status, 200, exact)
        status, legacy_cont = self.refs_get(
            port, snap, self.legacy_target_b, limit=2, offset=0
        )
        self.assertEqual(status, 200, legacy_cont)
        status, exact_pair = self.refs_get(
            port, snap, self.l1_foo_b, limit=10, exact_path="src/pair.c"
        )
        self.assertEqual(status, 200, exact_pair)
        status, exact_pair_extra = self.refs_get(
            port,
            snap,
            self.l1_foo_b,
            limit=10,
            exact_path="src/pair.c.extra.c",
        )
        self.assertEqual(status, 200, exact_pair_extra)
        status, exact_nfc = self.refs_get(
            port,
            snap,
            self.l1_foo_b,
            limit=10,
            exact_path=self.nfc_path,
        )
        self.assertEqual(status, 200, exact_nfc)
        status, exact_nfd = self.refs_get(
            port,
            snap,
            self.l1_foo_b,
            limit=10,
            exact_path=self.nfd_path,
        )
        self.assertEqual(status, 200, exact_nfd)
        status, exact_cont = self.refs_get(
            port, snap, self.l1_foo_b, limit=1, exact_path="src/pair.c"
        )
        self.assertEqual(status, 200, exact_cont)
        status, exact_empty = self.refs_get(
            port, snap, self.l1_foo_b, limit=10, exact_path="src/nonexistent.c"
        )
        self.assertEqual(status, 200, exact_empty)
        status, legacy_empty = self.refs_get(
            port, snap, self.never_used_b, limit=10
        )
        self.assertEqual(status, 200, legacy_empty)

        legacy_kwargs = dict(
            expected_snapshot=snap,
            expected_symbol_id=self.fallback_b,
            expected_origin=None,
            expected_limit=10,
            expected_offset=0,
            raw_files=raw,
            expected_raw_token="fallback_fn",
        )
        legacy_cont_kwargs = dict(
            expected_snapshot=snap,
            expected_symbol_id=self.legacy_target_b,
            expected_origin=None,
            expected_limit=2,
            expected_offset=0,
            raw_files=raw,
            expected_raw_token="legacy_target",
        )
        exact_kwargs = dict(
            expected_snapshot=snap,
            expected_symbol_id=self.scip_foo_b,
            expected_exact_path="src/a.c",
            expected_origin=None,
            expected_limit=10,
            raw_files=raw,
            expected_raw_token="foo",
        )
        exact_pair_kwargs = dict(
            expected_snapshot=snap,
            expected_symbol_id=self.l1_foo_b,
            expected_exact_path="src/pair.c",
            expected_origin=None,
            expected_limit=10,
            raw_files=raw,
            expected_raw_token="foo",
        )
        exact_cont_kwargs = dict(
            expected_snapshot=snap,
            expected_symbol_id=self.l1_foo_b,
            expected_exact_path="src/pair.c",
            expected_origin=None,
            expected_limit=1,
            raw_files=raw,
            expected_raw_token="foo",
        )
        exact_empty_kwargs = dict(
            expected_snapshot=snap,
            expected_symbol_id=self.l1_foo_b,
            expected_exact_path="src/nonexistent.c",
            expected_origin=None,
            expected_limit=10,
            raw_files=raw,
        )
        exact_pair_extra_kwargs = {
            **exact_pair_kwargs,
            "expected_exact_path": "src/pair.c.extra.c",
        }
        exact_nfc_kwargs = {
            **exact_pair_kwargs,
            "expected_exact_path": self.nfc_path,
        }
        exact_nfd_kwargs = {
            **exact_pair_kwargs,
            "expected_exact_path": self.nfd_path,
        }
        for payload, kwargs, label in (
            (legacy, legacy_kwargs, "legacy complete"),
            (exact, exact_kwargs, "exact multi-evidence"),
            (legacy_cont, legacy_cont_kwargs, "legacy continuation"),
            (exact_pair, exact_pair_kwargs, "exact multi-row"),
            (exact_pair_extra, exact_pair_extra_kwargs, "exact sibling path"),
            (exact_nfc, exact_nfc_kwargs, "exact nfc path"),
            (exact_nfd, exact_nfd_kwargs, "exact nfd path"),
            (exact_cont, exact_cont_kwargs, "exact continuation"),
            (exact_empty, exact_empty_kwargs, "exact empty"),
        ):
            validator.validate(payload)
            check_refs_data_semantics(payload, **kwargs)
            recompute_response_bytes(payload)

        with XrefServe(self.edge_index, self.repo) as edge:
            snap_edge = edge.snapshot_id()
            status, partial_legacy = self.refs_get(
                edge.port,
                snap_edge,
                self.partial_symbol_id,
                limit=10,
                origin="ctx-a",
            )
            self.assertEqual(status, 200, partial_legacy)
            status, partial_exact = self.refs_get(
                edge.port,
                snap_edge,
                self.partial_symbol_id,
                limit=10,
                origin="ctx-a",
                exact_path="src/partial.c",
            )
            self.assertEqual(status, 200, partial_exact)
            status, page_budget_exact = self.refs_get(
                edge.port,
                snap_edge,
                self.l1_foo_b,
                limit=200,
                exact_path="src/many.c",
            )
            self.assertEqual(status, 200, page_budget_exact)
            status, page_budget_legacy = self.refs_get(
                edge.port, snap_edge, self.l1_foo_b, limit=1000
            )
            self.assertEqual(status, 200, page_budget_legacy)
        for payload, label in (
            (partial_legacy, "real legacy occurrence partial"),
            (partial_exact, "real exact occurrence partial"),
            (page_budget_exact, "real exact page-budget partial"),
            (page_budget_legacy, "real legacy page-budget partial"),
        ):
            accept(payload, label)
        self.assertTrue(partial_legacy["evidence_budget_reached"])
        self.assertFalse(partial_legacy["evidence_complete"])
        self.assertIsNone(partial_legacy["partial_reason"])
        self.assertTrue(page_budget_exact["evidence_budget_reached"])
        self.assertTrue(page_budget_exact["evidence_complete"])
        self.assertEqual(
            page_budget_exact["partial_reason"], "request evidence budget reached"
        )

        # Every required top-level key is required and closed in both real
        # shapes; fields from the other mode are rejected.
        for payload, label in (
            (legacy, "legacy"),
            (exact, "exact"),
            (partial_legacy, "partial legacy"),
            (partial_exact, "partial exact"),
        ):
            for field in list(payload):
                bad = copy.deepcopy(payload)
                bad.pop(field)
                invalid(bad, f"{label} missing {field}")
            for extra in ("extra", "items", "error", "data"):
                bad = copy.deepcopy(payload)
                bad[extra] = {}
                invalid(bad, f"{label} extra {extra}")
        for label, payload in (
            ("legacy with exact_path", {**copy.deepcopy(legacy), "exact_path": "src/a.c"}),
            ("legacy with terminal", {**copy.deepcopy(legacy), "terminal": False}),
            ("legacy with origin", {**copy.deepcopy(legacy), "origin": None}),
            ("legacy with limit", {**copy.deepcopy(legacy), "limit": 10}),
            ("exact with next_offset", {**copy.deepcopy(exact), "next_offset": None}),
        ):
            invalid(payload, label)

        # Legacy top-level wrong types, nulls, static ranges and work closure.
        for field, value in (
            ("snapshot_id", ""),
            ("snapshot_id", 1),
            ("snapshot_id", None),
            ("requested_symbol_id", 0),
            ("requested_symbol_id", -1),
            ("requested_symbol_id", 1.5),
            ("requested_symbol_id", "1"),
            ("requested_symbol_id", None),
            ("requested_symbol_id", 9223372036854775808),
            ("references", {}),
            ("references", None),
            ("references", [None]),
            ("next_cursor", ""),
            ("next_cursor", 1),
            ("next_cursor", []),
            ("next_offset", 0),
            ("next_offset", 10001),
            ("next_offset", -1),
            ("next_offset", 1.5),
            ("next_offset", "1"),
            ("complete", "true"),
            ("complete", 1),
            ("complete", None),
            ("evidence_budget_reached", 1),
            ("evidence_complete", "false"),
            ("response_bytes", 0),
            ("response_bytes", -1),
            ("response_bytes", 2097153),
            ("response_bytes", True),
            ("response_bytes", "1"),
            ("partial_reason", ""),
            ("partial_reason", 1),
            ("partial_reason", []),
            ("work", []),
            ("work", None),
        ):
            bad = copy.deepcopy(legacy)
            bad[field] = value
            invalid(bad, f"legacy {field}={value!r}")
        for field in list(legacy["work"]):
            bad = copy.deepcopy(legacy)
            bad["work"].pop(field)
            invalid(bad, f"legacy work missing {field}")
        bad = copy.deepcopy(legacy)
        bad["work"]["extra"] = 1
        invalid(bad, "legacy work extra")
        for field, value in (
            ("ref_rows", -1),
            ("ref_rows", 1.5),
            ("ref_rows", "0"),
            ("ref_rows", None),
            ("ref_rows", 18446744073709551616),
            ("target_rows", -1),
            ("evidence_rows", -1),
        ):
            bad = copy.deepcopy(legacy)
            bad["work"][field] = value
            invalid(bad, f"legacy work {field}={value!r}")

        # Exact top-level wrong types, nulls, static ranges and work closure.
        for field, value in (
            ("snapshot_id", ""),
            ("snapshot_id", 1),
            ("snapshot_id", None),
            ("requested_symbol_id", 0),
            ("requested_symbol_id", -1),
            ("requested_symbol_id", 1.5),
            ("requested_symbol_id", "1"),
            ("requested_symbol_id", None),
            ("requested_symbol_id", 9223372036854775808),
            ("exact_path", ""),
            ("exact_path", 1),
            ("exact_path", None),
            ("exact_path", "a" * 4097),
            ("origin", 1),
            ("origin", False),
            ("origin", []),
            ("limit", 0),
            ("limit", 1001),
            ("limit", -1),
            ("limit", 1.5),
            ("limit", "10"),
            ("limit", None),
            ("references", {}),
            ("references", [{}]),
            ("next_cursor", 1),
            ("next_cursor", ""),
            ("next_cursor", "x"),
            ("terminal", 1),
            ("terminal", "true"),
            ("terminal", None),
            ("complete", 1),
            ("complete", "false"),
            ("evidence_budget_reached", 1),
            ("evidence_complete", "true"),
            ("response_bytes", 0),
            ("response_bytes", -1),
            ("response_bytes", 2097153),
            ("response_bytes", False),
            ("partial_reason", ""),
            ("partial_reason", 1),
            ("partial_reason", False),
            ("work", {}),
            ("work", None),
        ):
            bad = copy.deepcopy(exact)
            bad[field] = value
            invalid(bad, f"exact {field}={value!r}")
        for field in list(exact["work"]):
            bad = copy.deepcopy(exact)
            bad["work"].pop(field)
            invalid(bad, f"exact work missing {field}")
        bad = copy.deepcopy(exact)
        bad["work"]["extra"] = 1
        invalid(bad, "exact work extra")
        for field, value in (
            ("posting_rows", -1),
            ("ref_rows", 1.5),
            ("target_rows", "0"),
            ("evidence_rows", None),
            ("sqlite_vm_steps", 18446744073709551616),
        ):
            bad = copy.deepcopy(exact)
            bad["work"][field] = value
            invalid(bad, f"exact work {field}={value!r}")
        # Empty references iff response_bytes=0 (schema-expressible).
        for payload, label in (
            (legacy_empty, "legacy"),
            (exact_empty, "exact"),
        ):
            bad = copy.deepcopy(payload)
            bad["response_bytes"] = 1
            invalid(bad, f"{label} empty references nonzero bytes")
        bad = copy.deepcopy(legacy)
        bad["response_bytes"] = 0
        invalid(bad, "legacy nonempty references zero bytes")
        bad = copy.deepcopy(exact)
        bad["response_bytes"] = 0
        invalid(bad, "exact nonempty references zero bytes")

        # Continuation/terminal/variant consistency in both shapes.
        for label, payload in (
            ("legacy complete true keeps cursor", {**copy.deepcopy(legacy_cont), "complete": True}),
            ("legacy complete false drops cursor", {**copy.deepcopy(legacy_cont), "next_cursor": None}),
            ("legacy complete false empty refs", {**copy.deepcopy(legacy_cont), "references": []}),
            ("legacy bad next_offset", {**copy.deepcopy(legacy_cont), "next_offset": 10001}),
            (
                "legacy complete true keeps next_offset",
                {
                    **copy.deepcopy(legacy_cont),
                    "complete": True,
                    "next_cursor": None,
                },
            ),
            (
                "exact terminal true incomplete",
                {**copy.deepcopy(exact_cont), "terminal": True},
            ),
            (
                "exact complete true keeps cursor",
                {**copy.deepcopy(exact_cont), "complete": True},
            ),
            (
                "exact complete true terminal false",
                {
                    **copy.deepcopy(exact_cont),
                    "complete": True,
                    "next_cursor": None,
                },
            ),
            (
                "exact complete false drops cursor",
                {**copy.deepcopy(exact_cont), "next_cursor": None},
            ),
        ):
            invalid(payload, label)
        legal_legacy_terminal = copy.deepcopy(legacy_cont)
        legal_legacy_terminal["complete"] = True
        legal_legacy_terminal["next_cursor"] = None
        legal_legacy_terminal["next_offset"] = None
        accept(legal_legacy_terminal, "legal legacy terminal conversion")
        legal_exact_terminal = copy.deepcopy(exact_cont)
        legal_exact_terminal["complete"] = True
        legal_exact_terminal["terminal"] = True
        legal_exact_terminal["next_cursor"] = None
        accept(legal_exact_terminal, "legal exact terminal conversion")

        # Top-level evidence budget / partial reason / evidence complete coupling.
        for label, updates in (
            ("budget false partial string", {"partial_reason": "x"}),
            ("budget false complete false", {"evidence_complete": False}),
            ("budget true clean", {"evidence_budget_reached": True}),
            (
                "budget false partial and complete false",
                {"partial_reason": "x", "evidence_complete": False},
            ),
            (
                "budget true partial null complete false without row flag",
                {
                    "evidence_budget_reached": True,
                    "evidence_complete": False,
                    "partial_reason": None,
                },
            ),
            (
                "complete true with row flag",
                {"evidence_complete": True},
            ),
        ):
            bad = copy.deepcopy(legacy)
            bad.update(updates)
            if label == "complete true with row flag":
                bad["references"][0]["evidence_partial"] = True
                bad["references"][0]["partial_reason"] = "row partial"
                bad["references"][0]["primary_is_final"] = False
            invalid(bad, label)
        page_level_schema = copy.deepcopy(legacy)
        page_level_schema["partial_reason"] = "request evidence budget reached"
        page_level_schema["evidence_budget_reached"] = True
        accept(page_level_schema, "legal page-level partial schema control")
        single_row_partial_schema = copy.deepcopy(partial_legacy)
        accept(single_row_partial_schema, "legal single-occurrence partial")
        clean_partial_schema = copy.deepcopy(legacy)
        clean_partial_schema["partial_reason"] = "response byte budget reached; continue with next_cursor"
        clean_partial_schema["evidence_budget_reached"] = True
        accept(clean_partial_schema, "legal page byte partial schema control")

        # Row-level mutations derived from the real complete fallback row.
        base_row = legacy["references"][0]

        def with_row(row: dict, base: dict | None = None) -> dict:
            payload = copy.deepcopy(base or legacy)
            payload["references"][0] = row
            return payload

        for field in list(base_row):
            row = copy.deepcopy(base_row)
            row.pop(field)
            invalid(with_row(row), f"row missing {field}")
        row = copy.deepcopy(base_row)
        row["extra"] = 1
        invalid(with_row(row), "row extra field")
        for field, value in (
            ("path", ""),
            ("path", 1),
            ("path", None),
            ("kind", 1),
            ("kind", None),
            ("status", "made_up"),
            ("status", None),
            ("status", 1),
            ("relation", "made_up"),
            ("relation", None),
            ("relation", 1),
            ("target_symbol_id", 0),
            ("target_symbol_id", -1),
            ("target_symbol_id", 1.5),
            ("target_symbol_id", "1"),
            ("target_symbol_id", None),
            ("target_symbol_id", 9223372036854775808),
            ("target_rank", -1),
            ("target_rank", 1),
            ("target_rank", None),
            ("target_rank", 1.5),
            ("target_rank", "0"),
            ("origins", "l1"),
            ("origins", [1]),
            ("origins", ["l1", "l1"]),
            ("origins", []),
            ("origins", [f"o{i}" for i in range(1025)]),
            ("primary_conflict", "true"),
            ("primary_conflict", 1),
            ("primary_is_final", "true"),
            ("primary_is_final", 1),
            ("evidence", {}),
            ("evidence", None),
            ("evidence", [None]),
            (
                "evidence",
                [copy.deepcopy(base_row["evidence"][0]) for _ in range(513)],
            ),
            ("evidence_partial", "true"),
            ("evidence_partial", 1),
            ("partial_reason", ""),
            ("partial_reason", 1),
            ("untargeted_origins", "l1"),
            ("untargeted_origins", [1]),
            ("untargeted_origins", ["l1", "l1"]),
            ("candidates_truncated", "false"),
            ("candidates_truncated", 1),
            ("confidence", "exact"),
            ("confidence", "current"),
            ("confidence", 1),
            ("confidence_scope", "unknown"),
            ("confidence_scope", 1),
            ("origins_truncated", False),
            ("untargeted_origins_truncated", False),
            ("start_byte", -1),
            ("start_byte", 1.5),
            ("start_byte", "0"),
            ("start_byte", None),
            ("start_byte", 4294967296),
            ("end_byte", -1),
            ("start_line", -1),
            ("start_character", 1.5),
            ("end_line", "0"),
            ("end_character", None),
        ):
            row = copy.deepcopy(base_row)
            row[field] = value
            invalid(with_row(row), f"row {field}={value!r}")
        # Relation/target/rank/confidence coupling and row evidence minItems.
        row = copy.deepcopy(base_row)
        row["relation"] = "other"
        invalid(with_row(row), "relation other with target")
        row = copy.deepcopy(base_row)
        row["target_symbol_id"] = None
        invalid(with_row(row), "non-other with null target")
        row = copy.deepcopy(base_row)
        row["relation"] = "candidate"
        row["target_rank"] = None
        row["evidence"] = []
        invalid(with_row(row), "evidence empty non-other complete row")
        # Complete row retaining direct evidence cannot be relabelled other.
        row = copy.deepcopy(base_row)
        row["relation"] = "other"
        row["target_symbol_id"] = None
        row["target_rank"] = None
        row["confidence"] = None
        row["confidence_scope"] = None
        dropped_direct = with_row(row)
        recompute_response_bytes(dropped_direct)
        invalid(dropped_direct, "complete row dropped direct evidence to other")
        with self.assertRaises(AssertionError, msg="helper dropped direct evidence"):
            check_refs_data_semantics(dropped_direct, **legacy_kwargs)
        # Genuine other control: requested/alias evidence absent, all evidence
        # targets some other symbol id; relation/metadata all null.
        other_row = copy.deepcopy(base_row)
        other_evidence = copy.deepcopy(other_row["evidence"][0])
        other_evidence.update(
            target_symbol_id=self.fallback_b + 1,
            raw_target_symbol_id=self.fallback_b + 1,
            relation="other",
            status="resolved",
            rank=0,
        )
        other_row["evidence"] = [other_evidence]
        other_row.update(
            relation="other",
            target_symbol_id=None,
            target_rank=None,
            confidence=None,
            confidence_scope=None,
        )
        other_payload = with_row(other_row)
        recompute_response_bytes(other_payload)
        accept(other_payload, "legal true other control")
        check_refs_data_semantics(other_payload, **legacy_kwargs)
        # Direct + alias evidence coexist: production must choose direct.
        combo = copy.deepcopy(legacy)
        combo_row = combo["references"][0]
        direct_ev = copy.deepcopy(combo_row["evidence"][0])
        alias_ev = copy.deepcopy(direct_ev)
        alias_ev.update(
            relation="alias_primary",
            target_symbol_id=self.scip_foo_b,
            raw_target_symbol_id=self.scip_foo_b,
            via_alias=False,
        )
        combo_row["evidence"] = [alias_ev, direct_ev]
        combo_row["status"] = "ambiguous"
        recompute_response_bytes(combo)
        accept(combo, "legal direct+alias chooses direct control")
        check_refs_data_semantics(combo, **legacy_kwargs)
        choose_alias = copy.deepcopy(combo)
        choose_alias_row = choose_alias["references"][0]
        choose_alias_row.update(
            relation="alias_primary",
            target_symbol_id=self.scip_foo_b,
            target_rank=0,
        )
        recompute_response_bytes(choose_alias)
        invalid(choose_alias, "direct+alias complete row chooses alias")
        with self.assertRaises(
            AssertionError, msg="helper direct+alias chooses alias"
        ):
            check_refs_data_semantics(choose_alias, **legacy_kwargs)
        # Legal partial control: limited prefix has no direct/alias evidence;
        # complete-row direction constraints must not over-infer partial rows.
        partial_prefix = copy.deepcopy(legacy)
        partial_row = partial_prefix["references"][0]
        partial_row["evidence"] = []
        partial_row["evidence_partial"] = True
        partial_row["partial_reason"] = (
            "occurrence evidence budget reached; status and primary are observed values"
        )
        partial_row["primary_is_final"] = False
        partial_prefix["evidence_complete"] = False
        partial_prefix["evidence_budget_reached"] = True
        partial_prefix["partial_reason"] = None
        recompute_response_bytes(partial_prefix)
        accept(partial_prefix, "legal partial limited-prefix control")
        check_refs_data_semantics(partial_prefix, **legacy_kwargs)
        row = copy.deepcopy(base_row)
        row["confidence"] = None
        invalid(with_row(row), "confidence null with scope")
        row = copy.deepcopy(base_row)
        row["confidence_scope"] = None
        invalid(with_row(row), "scope null with confidence")
        row = copy.deepcopy(base_row)
        row["evidence_partial"] = True
        row["primary_is_final"] = False
        invalid(with_row(row), "evidence_partial true without reason")
        row = copy.deepcopy(base_row)
        row["evidence_partial"] = True
        row["partial_reason"] = "partial"
        row["primary_is_final"] = False
        # Top-level flags still say complete, so the schema's top-level
        # evidence_complete coupling rejects this row-only mutation.
        invalid(with_row(row), "row partial without top-level flag")
        row = copy.deepcopy(base_row)
        row["primary_is_final"] = False
        invalid(with_row(row), "primary_is_final false without indicators")
        row = copy.deepcopy(base_row)
        row["origins_truncated"] = True
        row["primary_is_final"] = False
        row["origins"] = []
        invalid(with_row(row), "origins_truncated row without top-level evidence_complete false")
        row = copy.deepcopy(base_row)
        row["untargeted_origins_truncated"] = False
        invalid(with_row(row), "untargeted_origins_truncated false const")
        # Legal synthetic truncation controls derived from real rows.
        trunc_origins = copy.deepcopy(legacy)
        row = trunc_origins["references"][0]
        row["origins"] = []
        row["origins_truncated"] = True
        row["primary_is_final"] = False
        trunc_origins["evidence_complete"] = False
        trunc_origins["evidence_budget_reached"] = True
        trunc_origins["partial_reason"] = (
            "response item byte budget reached; some evidence or origin arrays are truncated"
        )
        recompute_response_bytes(trunc_origins)
        accept(trunc_origins, "legal origins_truncated control")
        check_refs_data_semantics(trunc_origins, **legacy_kwargs)
        trunc_untargeted = copy.deepcopy(legacy)
        row = trunc_untargeted["references"][0]
        row["untargeted_origins"] = []
        row["untargeted_origins_truncated"] = True
        row["primary_is_final"] = False
        trunc_untargeted["evidence_complete"] = False
        trunc_untargeted["evidence_budget_reached"] = True
        trunc_untargeted["partial_reason"] = (
            "response item byte budget reached; some evidence or origin arrays are truncated"
        )
        recompute_response_bytes(trunc_untargeted)
        accept(trunc_untargeted, "legal untargeted_origins_truncated control")
        check_refs_data_semantics(trunc_untargeted, **legacy_kwargs)

        # Evidence item closed shape, enums/ranges and relation/status/rank
        # coupling.
        base_evidence = base_row["evidence"][0]

        def with_evidence(evidence_item: dict, base: dict | None = None) -> dict:
            payload = copy.deepcopy(base or legacy)
            payload["references"][0]["evidence"][0] = evidence_item
            return payload

        for field in list(base_evidence):
            item = copy.deepcopy(base_evidence)
            item.pop(field)
            invalid(with_evidence(item), f"evidence missing {field}")
        item = copy.deepcopy(base_evidence)
        item["extra"] = 1
        invalid(with_evidence(item), "evidence extra field")
        for field, value in (
            ("origin", 1),
            ("origin", None),
            ("target_symbol_id", 0),
            ("target_symbol_id", -1),
            ("target_symbol_id", "1"),
            ("target_symbol_id", None),
            ("raw_target_symbol_id", 0),
            ("raw_target_symbol_id", None),
            ("rank", -1),
            ("rank", 1.5),
            ("rank", "0"),
            ("rank", None),
            ("confidence", "exact"),
            ("confidence", None),
            ("confidence_scope", "unknown"),
            ("confidence_scope", None),
            ("status", "made_up"),
            ("status", None),
            ("relation", "mixed"),
            ("relation", "alias_mixed"),
            ("relation", "made_up"),
            ("relation", None),
            ("via_alias", "false"),
            ("via_alias", 1),
            ("via_alias", None),
        ):
            item = copy.deepcopy(base_evidence)
            item[field] = value
            invalid(with_evidence(item), f"evidence {field}={value!r}")
        item = copy.deepcopy(base_evidence)
        item["relation"] = "primary"
        item["status"] = "ambiguous"
        invalid(with_evidence(item), "evidence primary ambiguous")
        item = copy.deepcopy(base_evidence)
        item["relation"] = "primary"
        item["rank"] = 1
        invalid(with_evidence(item), "evidence primary rank 1")
        item = copy.deepcopy(base_evidence)
        item["relation"] = "candidate"
        invalid(with_evidence(item), "evidence candidate resolved rank0")
        item = copy.deepcopy(base_evidence)
        item["relation"] = "candidate"
        item["status"] = "ambiguous"
        item["rank"] = 1
        accept(with_evidence(item), "legal candidate ambiguous rank1 evidence")

        # Semantic oracle negative controls: schema accepts these payloads
        # (they are opaque strings / static coordinate ranges / unordered
        # arrays), but the independent cross-field oracle must reject them.
        for label, kwargs in (
            ("snapshot expected mismatch", {**legacy_kwargs, "expected_snapshot": "other"}),
            ("symbol expected mismatch", {**legacy_kwargs, "expected_symbol_id": self.fallback_b + 1}),
        ):
            with self.assertRaises(AssertionError, msg=label):
                check_refs_data_semantics(legacy, **kwargs)
        for label, payload, kwargs in (
            (
                "exact expected path mismatch",
                exact,
                {**exact_kwargs, "expected_exact_path": "src/other.c"},
            ),
            (
                "exact origin echo mismatch",
                exact,
                {**exact_kwargs, "expected_origin": "ctx-a"},
            ),
            (
                "exact limit echo mismatch",
                exact,
                {**exact_kwargs, "expected_limit": 11},
            ),
            (
                "exact snapshot expected mismatch",
                exact,
                {**exact_kwargs, "expected_snapshot": "other"},
            ),
            (
                "exact symbol expected mismatch",
                exact,
                {**exact_kwargs, "expected_symbol_id": self.l1_foo_b},
            ),
            (
                "legacy cursor origin mismatch",
                legacy_cont,
                {**legacy_cont_kwargs, "expected_origin": "ctx-a"},
            ),
        ):
            with self.assertRaises(AssertionError, msg=label):
                check_refs_data_semantics(payload, **kwargs)

        bad = copy.deepcopy(legacy)
        bad["response_bytes"] += 1
        expect_helper_reject(bad, "wrong response_bytes", **legacy_kwargs)
        expect_helper_reject(
            copy.deepcopy(legacy_cont),
            "legacy rows exceed request limit",
            **{**legacy_cont_kwargs, "expected_limit": 1},
        )
        bad = copy.deepcopy(exact_pair)
        bad["limit"] = 1
        expect_helper_reject(
            bad,
            "exact rows exceed request limit",
            **{**exact_pair_kwargs, "expected_limit": 1},
        )
        bad = copy.deepcopy(exact_pair)
        bad["references"] = copy.deepcopy(exact_pair_extra["references"])
        recompute_response_bytes(bad)
        expect_helper_reject(
            bad, "exact_path sibling row leak", **exact_pair_kwargs
        )
        bad = copy.deepcopy(exact_nfc)
        bad["references"] = copy.deepcopy(exact_nfd["references"])
        recompute_response_bytes(bad)
        expect_helper_reject(
            bad, "exact_path NFD row leaked into NFC", **exact_nfc_kwargs
        )

        for label, field, value in (
            ("legacy cursor snapshot", "snapshot_id", "other"),
            ("legacy cursor symbol", "symbol_id", self.legacy_target_b + 1),
            ("legacy cursor origin", "origin", "ctx-a"),
            ("legacy cursor path", "path", "src/other.c"),
            ("legacy cursor start", "start_byte", 0),
            ("legacy cursor end", "end_byte", 0),
            ("legacy cursor version", "v", 2),
        ):
            bad = copy.deepcopy(legacy_cont)
            payload = decode_refs_cursor(bad["next_cursor"])
            payload[field] = value
            bad["next_cursor"] = encode_refs_cursor(payload)
            expect_helper_reject(bad, label, **legacy_cont_kwargs)
        for label, update in (
            ("exact cursor snapshot", {"snapshot_id": "other"}),
            ("exact cursor symbol", {"symbol_id": self.scip_foo_b}),
            ("exact cursor origin", {"origin": "ctx-a"}),
            ("exact cursor path", {"path": "src/other.c"}),
            ("exact cursor start", {"start_byte": 0}),
            ("exact cursor version", {"v": 1}),
            ("exact cursor missing exact_path", {"exact_path": None}),
            ("exact cursor wrong exact_path", {"exact_path": "src/pair.c.extra.c"}),
        ):
            bad = copy.deepcopy(exact_cont)
            payload = decode_refs_cursor(bad["next_cursor"])
            payload.update(update)
            if update.get("exact_path", "keep") is None:
                payload.pop("exact_path", None)
            bad["next_cursor"] = encode_refs_cursor(payload)
            expect_helper_reject(bad, label, **exact_cont_kwargs)
        bad = copy.deepcopy(legacy_cont)
        payload = decode_refs_cursor(bad["next_cursor"])
        payload["v"] = 2
        payload["exact_path"] = "src/legacy_target.c"
        bad["next_cursor"] = encode_refs_cursor(payload)
        expect_helper_reject(bad, "v2 exact_path cursor in legacy shape", **legacy_cont_kwargs)

        # Reference order/duplicate and raw coordinate oracle negatives.
        for payload_base, kwargs, label in (
            (exact_pair, exact_pair_kwargs, "exact"),
            (legacy_cont, legacy_cont_kwargs, "legacy"),
        ):
            bad = copy.deepcopy(payload_base)
            bad["references"].reverse()
            recompute_response_bytes(bad)
            expect_helper_reject(bad, f"{label} references reversed", **kwargs)
            bad = copy.deepcopy(payload_base)
            bad["references"][1] = copy.deepcopy(bad["references"][0])
            recompute_response_bytes(bad)
            expect_helper_reject(bad, f"{label} duplicate occurrence", **kwargs)
        for label, mutate in (
            ("raw byte beyond end", lambda row: row.update(start_byte=row["end_byte"] + 1)),
            ("raw start character mismatch", lambda row: row.update(start_character=row["start_character"] + 1)),
            (
                "raw start line mismatch",
                lambda row: row.update(start_line=0, start_character=0),
            ),
            ("raw end byte mismatch", lambda row: row.update(end_byte=row["end_byte"] + 1)),
            ("raw path mismatch", lambda row: row.update(path="src/legacy_target.c")),
        ):
            bad = copy.deepcopy(legacy)
            mutate(bad["references"][0])
            recompute_response_bytes(bad)
            expect_helper_reject(bad, label, **legacy_kwargs)

        # Evidence order/identity/scalar summary/origins-set oracle negatives.
        bad = copy.deepcopy(exact)
        bad["references"][0]["evidence"].reverse()
        recompute_response_bytes(bad)
        expect_helper_reject(bad, "evidence order reversed", **exact_kwargs)
        bad = copy.deepcopy(exact)
        bad["references"][0]["evidence"][0]["via_alias"] = True
        recompute_response_bytes(bad)
        expect_helper_reject(bad, "via_alias true with equal raw/target", **exact_kwargs)
        bad = copy.deepcopy(exact)
        bad["references"][0]["evidence"][0]["raw_target_symbol_id"] += 1
        recompute_response_bytes(bad)
        expect_helper_reject(bad, "via_alias false with unequal raw/target", **exact_kwargs)
        bad = copy.deepcopy(exact)
        bad["references"][0]["evidence"][0]["relation"] = "alias_primary"
        bad["references"][0]["evidence"][0]["status"] = "resolved"
        bad["references"][0]["evidence"][0]["rank"] = 0
        recompute_response_bytes(bad)
        expect_helper_reject(bad, "alias relation targeting requested identity", **exact_kwargs)
        bad = copy.deepcopy(exact)
        bad["references"][0]["evidence"][1]["relation"] = "candidate"
        bad["references"][0]["evidence"][1]["status"] = "ambiguous"
        bad["references"][0]["evidence"][1]["rank"] = 0
        recompute_response_bytes(bad)
        expect_helper_reject(bad, "mixed evidence scalar relation mismatch", **exact_kwargs)
        bad = copy.deepcopy(exact)
        bad["references"][0]["evidence"][1]["confidence_scope"] = "import"
        recompute_response_bytes(bad)
        expect_helper_reject(bad, "mixed confidence scope scalar mismatch", **exact_kwargs)
        bad = copy.deepcopy(legacy)
        bad["references"][0]["relation"] = "other"
        bad["references"][0]["target_symbol_id"] = None
        bad["references"][0]["target_rank"] = None
        bad["references"][0]["confidence"] = None
        bad["references"][0]["confidence_scope"] = None
        recompute_response_bytes(bad)
        invalid(bad, "schema rejects complete row direct evidence relabelled other")
        with self.assertRaises(
            AssertionError, msg="helper rejects relabelled other row"
        ):
            check_refs_data_semantics(bad, **legacy_kwargs)
        bad = copy.deepcopy(legacy)
        bad["references"][0]["status"] = "ambiguous"
        recompute_response_bytes(bad)
        expect_helper_reject(bad, "status summary mismatch", **legacy_kwargs)
        bad = copy.deepcopy(exact)
        bad["references"][0]["origins"].reverse()
        recompute_response_bytes(bad)
        expect_helper_reject(bad, "origins order mismatch", **exact_kwargs)
        bad = copy.deepcopy(exact)
        bad["references"][0]["origins"] = ["ctx-a"]
        recompute_response_bytes(bad)
        expect_helper_reject(bad, "origins union mismatch", **exact_kwargs)
        bad = copy.deepcopy(exact)
        bad["references"][0]["evidence"][0]["origin"] = "ctx-0"
        recompute_response_bytes(bad)
        expect_helper_reject(bad, "evidence origin missing from origins", **exact_kwargs)
        bad = copy.deepcopy(exact)
        bad["references"][0]["target_rank"] = None
        recompute_response_bytes(bad)
        invalid(bad, "schema already rejects primary null rank")
        bad = copy.deepcopy(legacy)
        bad["references"][0]["target_rank"] = 1
        recompute_response_bytes(bad)
        invalid(bad, "schema already rejects primary nonzero rank")

        # Cumulative continuation oracle real pages and negative controls.
        status, lp1 = self.refs_get(
            port, snap, self.legacy_target_b, limit=2, offset=0
        )
        self.assertEqual(status, 200, lp1)
        status, lp2 = self.refs_get(
            port,
            snap,
            self.legacy_target_b,
            limit=2,
            cursor=lp1["next_cursor"],
        )
        self.assertEqual(status, 200, lp2)
        status, lp3 = self.refs_get(
            port,
            snap,
            self.legacy_target_b,
            limit=2,
            cursor=lp2["next_cursor"],
        )
        self.assertEqual(status, 200, lp3)
        real_pages = [lp1, lp2, lp3]
        for page in real_pages:
            validator.validate(page)
        check_refs_cumulative_pages(real_pages, expected_count=6)
        bad_pages = copy.deepcopy(real_pages)
        bad_pages[0]["complete"] = True
        bad_pages[0]["next_cursor"] = None
        bad_pages[0]["next_offset"] = None
        validator.validate(bad_pages[0])
        with self.assertRaises(AssertionError, msg="cumulative early complete"):
            check_refs_cumulative_pages(bad_pages, expected_count=6)
        bad_pages = copy.deepcopy(real_pages)
        bad_pages[1]["references"][0] = copy.deepcopy(
            bad_pages[0]["references"][0]
        )
        validator.validate(bad_pages[1])
        with self.assertRaises(AssertionError, msg="cumulative duplicate"):
            check_refs_cumulative_pages(bad_pages, expected_count=6)
        bad_pages = copy.deepcopy(real_pages)
        bad_pages[2]["references"] = bad_pages[2]["references"][:1]
        validator.validate(bad_pages[2])
        with self.assertRaises(AssertionError, msg="cumulative missing row"):
            check_refs_cumulative_pages(bad_pages, expected_count=6)
        with self.assertRaises(AssertionError, msg="cumulative reversed pages"):
            check_refs_cumulative_pages(list(reversed(copy.deepcopy(real_pages))), expected_count=6)

        # Context wrapper: refs legacy/exact validate through the closed shared
        # refs schema; relationships validates through the shared relationships
        # schema; error branch has no data.
        status, raw_batch, batch = self.post_context_items(
            port,
            snap,
            [
                self.refs_item(self.fallback_b, limit=10),
                self.refs_item(
                    self.scip_foo_b, limit=10, exact_path="src/a.c"
                ),
                {
                    "kind": "relationships",
                    "symbol_id": self.scip_foo_b,
                    "direction": "outgoing",
                },
            ],
        )
        self.assertEqual(status, 200, batch)
        batch = self.assert_batch_envelope(raw_batch, batch, complete=True)
        self.assertTrue(all(item["ok"] for item in batch["items"]), batch)
        validate("refs", batch["items"][0]["data"])
        validate("refs", batch["items"][1]["data"])
        check_refs_data_semantics(
            batch["items"][0]["data"],
            expected_snapshot=snap,
            expected_symbol_id=self.fallback_b,
            expected_origin=None,
            expected_offset=0,
            raw_files=raw,
            expected_raw_token="fallback_fn",
        )
        check_refs_data_semantics(
            batch["items"][1]["data"],
            expected_snapshot=snap,
            expected_symbol_id=self.scip_foo_b,
            expected_exact_path="src/a.c",
            expected_origin=None,
            expected_limit=10,
            raw_files=raw,
            expected_raw_token="foo",
        )
        validate("relationships", batch["items"][2]["data"])
        cv = VALIDATORS["context_response"]
        for label, mutate in (
            (
                "wrapper refs legacy missing references",
                lambda b: b["items"][0]["data"].pop("references"),
            ),
            (
                "wrapper refs legacy empty object",
                lambda b: b["items"][0].update(data={}),
            ),
            (
                "wrapper refs exact missing exact_path",
                lambda b: b["items"][1]["data"].pop("exact_path"),
            ),
            (
                "wrapper refs exact status invalid",
                lambda b: b["items"][1]["data"]["references"][0].update(
                    status="made_up"
                ),
            ),
            (
                "wrapper refs legacy extra field",
                lambda b: b["items"][0]["data"].update(extra=1),
            ),
            (
                "wrapper relationships wrong direction",
                lambda b: b["items"][2]["data"].update(direction="both"),
            ),
            (
                "wrapper relationships missing edges",
                lambda b: b["items"][2]["data"].pop("edges"),
            ),
            (
                "wrapper relationships extra field",
                lambda b: b["items"][2]["data"].update(extra=1),
            ),
        ):
            bad = copy.deepcopy(batch)
            mutate(bad)
            with self.assertRaises(ValidationError, msg=label):
                cv.validate(bad)
        bad = copy.deepcopy(batch)
        bad["items"][2]["data"] = {"any": {"nested": [1, 2, 3]}}
        with self.assertRaises(ValidationError, msg="relationships object-only invalid"):
            cv.validate(bad)
        for bad_data in ([], None, "x"):
            bad = copy.deepcopy(batch)
            bad["items"][2]["data"] = bad_data
            with self.assertRaises(ValidationError, msg=f"relationships data {bad_data!r}"):
                cv.validate(bad)
        bad = copy.deepcopy(batch)
        bad["items"][2] = {
            "index": 2,
            "kind": "relationships",
            "ok": False,
            "error": {
                "error": "x",
                "code": "bad_request",
                "retryable": False,
            },
        }
        cv.validate(bad)
        bad = copy.deepcopy(bad)
        bad["items"][2]["data"] = {}
        with self.assertRaises(ValidationError, msg="error item with data"):
            cv.validate(bad)


@unittest.skipUnless(BINARY.exists(), f"missing xref binary: {BINARY}")
class RelationshipsDataContractHttpSchemaTest(unittest.TestCase):
    """Real TCP/Git/SCIP relationships contract matrix (#189)."""

    @classmethod
    def _db_path(cls, index: Path) -> Path:
        current = (index / "CURRENT").read_text(encoding="utf-8").strip()
        return index / "generations" / current / "index.sqlite"

    @classmethod
    def _query(cls, index: Path, sql: str, params: tuple = ()):
        con = sqlite3.connect(f"file:{cls._db_path(index)}?mode=ro", uri=True)
        try:
            rows = con.execute(sql, params).fetchall()
        finally:
            con.close()
        return rows

    @staticmethod
    def _local_scip_key(raw: str, origin: str, document: str) -> str:
        return (
            f"scip|o{len(origin.encode('utf-8'))}:{origin}"
            f"|d{len(document.encode('utf-8'))}:{document}|{raw}"
        )

    @classmethod
    def _symbol_id(
        cls, index: Path, raw: str, *, origin: str | None = None, doc: str | None = None
    ) -> int:
        key = raw
        if raw.startswith("local "):
            assert origin is not None and doc is not None, (raw, origin, doc)
            key = cls._local_scip_key(raw, origin, doc)
        rows = cls._query(
            index,
            "SELECT id FROM symbols WHERE scheme='scip' AND key=? LIMIT 1",
            (key,),
        )
        assert rows, (index, raw, key)
        return rows[0][0]

    @classmethod
    def _file_id(cls, index: Path, path: str) -> int:
        rows = cls._query(index, "SELECT id FROM files WHERE path=? LIMIT 1", (path,))
        assert rows, (index, path)
        return rows[0][0]

    @classmethod
    def _expected_facts(cls) -> list[dict]:
        facts: list[dict] = []

        def add(
            origin: str,
            source_symbol: str,
            target_symbol: str,
            *,
            docs: tuple[str, ...],
            is_reference: bool = False,
            is_implementation: bool = False,
            is_type_definition: bool = False,
            is_definition: bool = False,
        ) -> None:
            facts.append(
                {
                    "origin": origin,
                    "source_symbol": source_symbol,
                    "target_symbol": target_symbol,
                    "docs": docs,
                    "is_reference": is_reference,
                    "is_implementation": is_implementation,
                    "is_type_definition": is_type_definition,
                    "is_definition": is_definition,
                }
            )

        # Origin A: 6 stored edges from REL_SOURCE_RAW (one duplicated across
        # src/rel.c and src/rel_dup.c, one conflicting-flags row) plus one
        # Unicode-source edge.
        add(
            "origin-A",
            REL_SOURCE_RAW,
            REL_TARGET_RAW,
            docs=("src/rel.c", REL_REL_DUP_PATH),
            is_reference=True,
        )
        add(
            "origin-A",
            REL_SOURCE_RAW,
            REL_TARGET_RAW,
            docs=("src/rel.c",),
            is_definition=True,
        )
        add(
            "origin-A",
            REL_SOURCE_RAW,
            REL_TARGET_BETA_RAW,
            docs=("src/rel.c",),
            is_reference=True,
            is_implementation=True,
        )
        add(
            "origin-A",
            REL_SOURCE_RAW,
            REL_UNICODE_TARGET_RAW,
            docs=("src/rel.c",),
            is_type_definition=True,
        )
        add(
            "origin-A",
            REL_SOURCE_RAW,
            REL_LOCAL_RAW,
            docs=("src/rel.c",),
            is_definition=True,
        )
        add(
            "origin-A",
            REL_SOURCE_RAW,
            REL_NOFLAG_RAW,
            docs=("src/rel.c",),
        )
        add(
            "origin-A",
            REL_UNICODE_SOURCE_RAW,
            REL_UNICODE_EDGE_TARGET_RAW,
            docs=(REL_UNICODE_PATH,),
            is_reference=True,
            is_definition=True,
        )
        # Origin B: same raw source/target spellings and flags as A rows but a
        # distinct origin and per-origin local identity.
        add(
            "origin-B",
            REL_SOURCE_RAW,
            REL_TARGET_RAW,
            docs=("src/rel.c",),
            is_reference=True,
        )
        add(
            "origin-B",
            REL_SOURCE_RAW,
            REL_LOCAL_RAW,
            docs=("src/rel.c",),
            is_definition=True,
        )
        add(
            "origin-B",
            REL_SOURCE_RAW,
            REL_TARGET_BETA_RAW,
            docs=("src/rel.c",),
            is_type_definition=True,
        )
        return facts

    @classmethod
    def _oracle_rows(cls, index: Path) -> list[dict]:
        """Validate stored rows against raw SCIP facts; return API edge oracle."""
        facts = cls._expected_facts()
        by_key = {}
        for fact in facts:
            key = (
                fact["origin"],
                fact["source_symbol"],
                fact["target_symbol"],
                fact["is_reference"],
                fact["is_implementation"],
                fact["is_type_definition"],
                fact["is_definition"],
            )
            assert key not in by_key, key
            by_key[key] = fact
        rows = cls._query(
            index,
            "SELECT r.id, r.origin, r.source_raw_symbol, r.target_raw_symbol, "
            "r.source_symbol_id, r.target_symbol_id, r.source_file_id, f.path, "
            "r.is_reference, r.is_implementation, r.is_type_definition, "
            "r.is_definition "
            "FROM symbol_relationships r LEFT JOIN files f ON f.id=r.source_file_id "
            "ORDER BY r.id",
        )
        assert len(rows) == len(facts), (len(rows), len(facts), rows)
        edges: list[dict] = []
        seen_ids: list[int] = []
        for row in rows:
            (
                row_id,
                origin,
                source_raw,
                target_raw,
                row_source_id,
                row_target_id,
                row_file_id,
                row_file_path,
                is_reference,
                is_implementation,
                is_type_definition,
                is_definition,
            ) = row
            key = (
                origin,
                source_raw,
                target_raw,
                bool(is_reference),
                bool(is_implementation),
                bool(is_type_definition),
                bool(is_definition),
            )
            fact = by_key.pop(key, None)
            assert fact is not None, ("unexpected stored relationship", row)
            file_candidates = sorted(
                (cls._file_id(index, path), path) for path in fact["docs"]
            )
            expected_file_id, expected_file_path = file_candidates[0]
            assert row_file_id == expected_file_id, (row, expected_file_id)
            assert row_file_path == expected_file_path, (row, expected_file_path)
            endpoint_doc = fact["docs"][0]
            expected_source_id = cls._symbol_id(
                index,
                source_raw,
                origin=origin,
                doc=endpoint_doc,
            )
            expected_target_id = cls._symbol_id(
                index,
                target_raw,
                origin=origin,
                doc=endpoint_doc,
            )
            assert row_source_id == expected_source_id, (row, expected_source_id)
            assert row_target_id == expected_target_id, (row, expected_target_id)
            seen_ids.append(row_id)
            edges.append(
                {
                    "relationship_id": row_id,
                    "origin": origin,
                    "source_symbol": source_raw,
                    "target_symbol": target_raw,
                    "source_symbol_id": expected_source_id,
                    "target_symbol_id": expected_target_id,
                    "source_file_id": expected_file_id,
                    "source_file": expected_file_path,
                    "is_reference": fact["is_reference"],
                    "is_implementation": fact["is_implementation"],
                    "is_type_definition": fact["is_type_definition"],
                    "is_definition": fact["is_definition"],
                }
            )
        assert not by_key, ("missing stored relationships", list(by_key.values()))
        assert all(a < b for a, b in zip(seen_ids, seen_ids[1:])), seen_ids
        edges.sort(key=lambda edge: edge["relationship_id"])
        return edges

    @classmethod
    def setUpClass(cls) -> None:
        cls.tmp = tempfile.TemporaryDirectory()
        root = Path(cls.tmp.name)
        cls.repo = root / "repo"
        cls.index_a = root / "index-a"
        cls.index_b = root / "index-b"
        cls.old_index = root / "index-old"
        cls.nullable_index = root / "index-nullable"
        cls.scip_dir = root / "scip"
        cls.scip_dir.mkdir()
        init_git_repo(cls.repo)
        cls.unicode_path = REL_UNICODE_PATH
        cls.rel_a = (
            "int shared_name(void) { return 11; }\n"
            "int rel_use(void) { return shared_name(); }\n"
        )
        cls.rel_b = (
            "int shared_name(void) { return 22; }\n"
            "int rel_use(void) { return shared_name(); }\n"
        )
        write_repo_file(cls.repo, "src/rel.c", cls.rel_a)
        write_repo_file(cls.repo, REL_REL_DUP_PATH, "int rel_dup(void) { return 0; }\n")
        write_repo_file(cls.repo, cls.unicode_path, "int unicode_fn(void) { return 1; }\n")
        write_repo_file(cls.repo, "src/l1_only.c", "int l1_only(void) { return 3; }\n")
        git_run(cls.repo, "add", "-A")
        git_run(cls.repo, "commit", "-q", "-m", "relationships contract A")
        cls.commit_a = git_run(cls.repo, "rev-parse", "HEAD")
        cls.snapshot_a = build_xref_index(cls.repo, cls.index_a)
        scip_a_path = cls.scip_dir / "relationships-origin-A.scip"
        scip_b_path = cls.scip_dir / "relationships-origin-B.scip"
        scip_a_path.write_bytes(build_relationships_contract_scip(cls.repo, "A"))
        scip_b_path.write_bytes(build_relationships_contract_scip(cls.repo, "B"))
        import_context_scip(cls.index_a, scip_a_path, "origin-A")
        import_context_scip(cls.index_a, scip_b_path, "origin-B")
        cls.snapshot_a = (cls.index_a / "CURRENT").read_text(encoding="utf-8").strip()

        write_repo_file(cls.repo, "src/rel.c", cls.rel_b)
        git_run(cls.repo, "add", "-A")
        git_run(cls.repo, "commit", "-q", "-m", "relationships contract B")
        cls.commit_b = git_run(cls.repo, "rev-parse", "HEAD")
        build_xref_index(cls.repo, cls.index_b)
        import_context_scip(cls.index_b, scip_a_path, "origin-A")
        import_context_scip(cls.index_b, scip_b_path, "origin-B")
        cls.snapshot_b = (cls.index_b / "CURRENT").read_text(encoding="utf-8").strip()
        assert cls.snapshot_a != cls.snapshot_b, (cls.snapshot_a, cls.snapshot_b)

        # Future C + dirty worktree after the fixed B generation must never
        # leak into either fixed snapshot.
        write_repo_file(
            cls.repo,
            "src/future_only.c",
            "int future_only(void) { return 77; }\n",
        )
        write_repo_file(cls.repo, "src/rel.c", "int shared_name(void) { return 99; }\n")
        git_run(cls.repo, "add", "-A")
        git_run(cls.repo, "commit", "-q", "-m", "relationships contract C future")
        cls.commit_c = git_run(cls.repo, "rev-parse", "HEAD")
        write_repo_file(
            cls.repo,
            "src/dirty_only.c",
            "int dirty_only_marker(void) { return 98; }\n",
        )
        write_repo_file(cls.repo, "src/rel.c", "int shared_name(void) { return 88; }\n")
        assert git_run(cls.repo, "status", "--porcelain") != ""

        cls.tree_a = cls._git_tree(cls.repo, cls.commit_a)
        cls.tree_b = cls._git_tree(cls.repo, cls.commit_b)
        assert "src/rel.c" in cls.tree_a and "src/rel.c" in cls.tree_b
        assert cls.unicode_path in cls.tree_b
        for future_path in ("src/future_only.c", "src/dirty_only.c"):
            assert future_path not in cls.tree_b
        raw_rel_a = git_blob(cls.repo, cls.commit_a, "src/rel.c")
        raw_rel_b = git_blob(cls.repo, cls.commit_b, "src/rel.c")
        assert b"return 11" in raw_rel_a and b"return 22" not in raw_rel_a
        assert b"return 22" in raw_rel_b and b"return 11" not in raw_rel_b
        assert b"return 88" not in raw_rel_b and b"return 99" not in raw_rel_b

        # Old format-22 copy missing only the explicit-origin composite indexes.
        copy_index_tree(cls.index_b, cls.old_index)
        old_db = cls._db_path(cls.old_index)
        con = sqlite3.connect(old_db)
        try:
            con.execute("DROP INDEX idx_relationships_source_origin")
            con.execute("DROP INDEX idx_relationships_target_origin")
            con.commit()
        finally:
            con.close()

        # Legacy/corrupt provenance copy: dangling source_file_id means SQL
        # LEFT JOIN exposes source_file=null while source_file_id remains i64.
        copy_index_tree(cls.index_b, cls.nullable_index)
        nullable_db = cls._db_path(cls.nullable_index)
        con = sqlite3.connect(nullable_db)
        try:
            con.execute("PRAGMA foreign_keys=OFF")
            con.execute(
                "UPDATE symbol_relationships SET source_file_id=999999 "
                "WHERE origin='origin-A' AND target_raw_symbol=? "
                "AND is_reference=1 AND is_implementation=0 "
                "AND is_type_definition=0 AND is_definition=0",
                (REL_TARGET_RAW,),
            )
            assert con.total_changes == 1, con.total_changes
            con.commit()
        finally:
            con.close()

        # Negative control: rebuild the same copied format-22 DB with a
        # nullable source_file_id DDL and a NULL row. The SQLite file is
        # readable, but the real CLI/Searcher loader must reject it.
        cls.nullable_ddl_index = root / "index-nullable-ddl"
        copy_index_tree(cls.index_b, cls.nullable_ddl_index)
        nullable_ddl_db = cls._db_path(cls.nullable_ddl_index)
        con = sqlite3.connect(nullable_ddl_db)
        try:
            con.execute("PRAGMA foreign_keys=OFF")
            con.executescript(
                """
                BEGIN;
                ALTER TABLE symbol_relationships RENAME TO symbol_relationships_old;
                CREATE TABLE symbol_relationships (
                  id                    INTEGER PRIMARY KEY,
                  origin                TEXT NOT NULL,
                  source_symbol_id      INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
                  target_symbol_id      INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
                  source_raw_symbol     TEXT NOT NULL,
                  target_raw_symbol     TEXT NOT NULL,
                  source_file_id        INTEGER REFERENCES files(id) ON DELETE CASCADE,
                  is_reference          INTEGER NOT NULL,
                  is_implementation     INTEGER NOT NULL,
                  is_type_definition    INTEGER NOT NULL,
                  is_definition         INTEGER NOT NULL,
                  UNIQUE(origin, source_raw_symbol, target_raw_symbol,
                         is_reference, is_implementation, is_type_definition, is_definition)
                );
                INSERT INTO symbol_relationships
                  SELECT id, origin, source_symbol_id, target_symbol_id,
                         source_raw_symbol, target_raw_symbol, source_file_id,
                         is_reference, is_implementation, is_type_definition,
                         is_definition
                  FROM symbol_relationships_old;
                DROP TABLE symbol_relationships_old;
                CREATE INDEX idx_relationships_origin ON symbol_relationships(origin);
                CREATE INDEX idx_relationships_source ON symbol_relationships(source_symbol_id);
                CREATE INDEX idx_relationships_target ON symbol_relationships(target_symbol_id);
                CREATE INDEX idx_relationships_source_origin ON symbol_relationships(source_symbol_id, origin, id);
                CREATE INDEX idx_relationships_target_origin ON symbol_relationships(target_symbol_id, origin, id);
                UPDATE symbol_relationships SET source_file_id=NULL
                  WHERE id=(SELECT MIN(id) FROM symbol_relationships);
                COMMIT;
                """
            )
        finally:
            con.close()

        cls.oracle_a = cls._oracle_rows(cls.index_a)
        cls.oracle_b = cls._oracle_rows(cls.index_b)
        assert len(cls.oracle_b) == 10, cls.oracle_b
        assert {edge["origin"] for edge in cls.oracle_b} == {"origin-A", "origin-B"}

        cls.source_b = cls._symbol_id(cls.index_b, REL_SOURCE_RAW)
        cls.source_a = cls._symbol_id(cls.index_a, REL_SOURCE_RAW)
        cls.target_external_b = cls._symbol_id(cls.index_b, REL_TARGET_RAW)
        cls.target_external_a = cls._symbol_id(cls.index_a, REL_TARGET_RAW)
        cls.unicode_source_b = cls._symbol_id(cls.index_b, REL_UNICODE_SOURCE_RAW)
        cls.unicode_source_a = cls._symbol_id(cls.index_a, REL_UNICODE_SOURCE_RAW)
        cls.local_a_b = cls._symbol_id(
            cls.index_b,
            REL_LOCAL_RAW,
            origin="origin-A",
            doc="src/rel.c",
        )
        cls.local_b_b = cls._symbol_id(
            cls.index_b,
            REL_LOCAL_RAW,
            origin="origin-B",
            doc="src/rel.c",
        )
        assert cls.local_a_b != cls.local_b_b
        assert cls.source_b != cls.unicode_source_b
        l1_rows = cls._query(
            cls.index_b,
            "SELECT s.id, s.name, s.scheme FROM symbols s "
            "JOIN symbol_locations l ON l.symbol_id=s.id "
            "JOIN files f ON f.id=l.file_id "
            "WHERE s.scheme='l1' AND s.name='shared_name' AND f.path='src/rel.c' "
            "LIMIT 1",
        )
        assert l1_rows, "L1 shared_name missing"
        cls.l1_shared_b, l1_name, l1_scheme = l1_rows[0]
        assert (l1_name, l1_scheme) == ("shared_name", "l1")
        source_row = cls._query(
            cls.index_b,
            "SELECT name, scheme, raw_symbol FROM symbols WHERE id=?",
            (cls.source_b,),
        )[0]
        assert source_row[1] == "scip" and source_row[2] == REL_SOURCE_RAW, source_row
        assert cls.l1_shared_b != cls.source_b
        l1_only_rows = cls._query(
            cls.index_b,
            "SELECT s.id FROM symbols s JOIN symbol_locations l ON l.symbol_id=s.id "
            "JOIN files f ON f.id=l.file_id "
            "WHERE s.scheme='l1' AND s.name='l1_only' AND f.path='src/l1_only.c' LIMIT 1",
        )
        assert l1_only_rows
        cls.l1_only_b = l1_only_rows[0][0]
        # External relationship-only endpoint has no fabricated location.
        assert (
            cls._query(
                cls.index_b,
                "SELECT COUNT(*) FROM symbol_locations WHERE symbol_id=?",
                (cls.target_external_b,),
            )[0][0]
            == 0
        )
        cls.unknown_symbol_id = 9223372036854775807
        assert (
            cls._query(
                cls.index_b,
                "SELECT COUNT(*) FROM symbols WHERE id=?",
                (cls.unknown_symbol_id,),
            )[0][0]
            == 0
        )
        cls.server_a = XrefServe(cls.index_a, cls.repo)
        cls.server_b = XrefServe(cls.index_b, cls.repo)
        assert cls.server_a.snapshot_id() == cls.snapshot_a
        assert cls.server_b.snapshot_id() == cls.snapshot_b

    @staticmethod
    def _git_tree(root: Path, commit: str) -> list[str]:
        result = subprocess.run(
            ["git", "ls-tree", "-r", "-z", "--name-only", commit],
            cwd=root,
            capture_output=True,
        )
        assert result.returncode == 0, result.stderr
        return [name for name in result.stdout.decode("utf-8").split("\0") if name]

    @classmethod
    def tearDownClass(cls) -> None:
        for server in (getattr(cls, "server_a", None), getattr(cls, "server_b", None)):
            if server is not None:
                server.close()
        if hasattr(cls, "tmp"):
            cls.tmp.cleanup()

    def relationships_get(
        self,
        port: int,
        snapshot: str | None,
        symbol_id: int,
        direction: str,
        *,
        origin: str | None = None,
        limit: int | None = None,
    ) -> tuple[int, object]:
        parts: list[str] = []
        if snapshot is not None:
            parts.append(f"snapshot_id={query_encode(snapshot)}")
        parts.append(f"symbol_id={query_encode(str(symbol_id))}")
        parts.append(f"direction={query_encode(direction)}")
        if origin is not None:
            parts.append(f"origin={query_encode(origin)}")
        if limit is not None:
            parts.append(f"limit={query_encode(str(limit))}")
        target = "/api/v1/relationships?" + "&".join(parts)
        status, _headers, body = http_raw(port, "GET", target)
        return status, json.loads(body) if body else None

    def post_context_items(
        self, port: int, snapshot: str, items: list[dict]
    ) -> tuple[int, bytes, object]:
        return http_post_json(
            port,
            "/api/v1/context",
            {"snapshot_id": snapshot, "items": items},
        )

    def assert_batch_envelope(
        self, raw: bytes, batch: object, *, complete: bool = True
    ) -> dict:
        self.assertIsInstance(batch, dict)
        validate("context_response", batch)
        self.assertEqual(batch["response_bytes"], len(raw))
        self.assertEqual(batch["schema_version"], 1)
        work = batch["work"]
        self.assertEqual(work["items_requested"], len(batch["items"]))
        self.assertEqual(
            work["successful_items"] + work["failed_items"] + work["skipped_items"],
            work["items_requested"],
        )
        self.assertEqual(
            work["items_processed"],
            work["successful_items"] + work["failed_items"],
        )
        kind_ok = {"file": 0, "xref": 0, "refs": 0, "relationships": 0}
        for index, item in enumerate(batch["items"]):
            self.assertEqual(item["index"], index)
            if item["ok"]:
                self.assertNotIn("error", item)
                kind_ok[item["kind"]] += 1
            else:
                self.assertNotIn("data", item)
                VALIDATORS["context_item_error"].validate(item["error"])
        self.assertEqual(work["file_items_ok"], kind_ok["file"])
        self.assertEqual(work["xref_items_ok"], kind_ok["xref"])
        self.assertEqual(work["refs_items_ok"], kind_ok["refs"])
        self.assertEqual(work["relationships_items_ok"], kind_ok["relationships"])
        self.assertIs(batch["complete"], complete)
        if complete:
            self.assertIsNone(batch["partial_reason"])
            self.assertEqual(
                batch["limit_status"],
                {"hit": False, "kind": None, "limit": None, "used": None},
            )
        return batch

    @staticmethod
    def expected_page(
        oracle: list[dict],
        symbol_id: int,
        direction: str,
        origin: str | None,
        limit: int | None,
    ) -> tuple[list[dict], bool, int]:
        rows = []
        for edge in oracle:
            if direction == "outgoing" and edge["source_symbol_id"] != symbol_id:
                continue
            if direction == "incoming" and edge["target_symbol_id"] != symbol_id:
                continue
            if origin is not None and edge["origin"] != origin:
                continue
            rows.append(edge)
        rows.sort(key=lambda edge: edge["relationship_id"])
        effective_limit = 20 if limit is None else limit
        truncated = len(rows) > effective_limit
        return copy.deepcopy(rows[:effective_limit]), truncated, effective_limit

    def assert_relationships_parity(
        self,
        port: int,
        snapshot: str,
        symbol_id: int,
        direction: str,
        *,
        origin: str | None = None,
        limit: int | None = None,
        oracle: list[dict] | None = None,
        expected_edges_override: list[dict] | None = None,
    ) -> tuple[dict, dict]:
        if oracle is None:
            oracle = self.oracle_b
        expected_edges, expected_truncated, expected_limit = self.expected_page(
            oracle, symbol_id, direction, origin, limit
        )
        if expected_edges_override is not None:
            expected_edges = expected_edges_override
        status, direct = self.relationships_get(
            port,
            snapshot,
            symbol_id,
            direction,
            origin=origin,
            limit=limit,
        )
        self.assertEqual(status, 200, direct)
        validate("relationships", direct)
        check_relationships_data_semantics(
            direct,
            expected_snapshot=snapshot,
            expected_symbol_id=symbol_id,
            expected_direction=direction,
            expected_origin=origin,
            expected_limit=limit,
            expected_edges=expected_edges,
            expected_truncated=expected_truncated,
        )
        self.assertEqual(
            set(direct),
            {
                "snapshot_id",
                "symbol_id",
                "direction",
                "origin",
                "limit",
                "edges",
                "truncated",
            },
        )
        for edge in direct["edges"]:
            self.assertEqual(
                set(edge),
                {
                    "relationship_id",
                    "origin",
                    "source_symbol",
                    "target_symbol",
                    "source_symbol_id",
                    "target_symbol_id",
                    "source_file_id",
                    "source_file",
                    "is_reference",
                    "is_implementation",
                    "is_type_definition",
                    "is_definition",
                },
            )
        item: dict[str, object] = {
            "kind": "relationships",
            "symbol_id": symbol_id,
            "direction": direction,
        }
        if origin is not None:
            item["origin"] = origin
        if limit is not None:
            item["limit"] = limit
        status, raw, batch = self.post_context_items(port, snapshot, [item])
        self.assertEqual(status, 200, batch)
        batch = self.assert_batch_envelope(raw, batch, complete=True)
        out = batch["items"][0]
        self.assertTrue(out["ok"], out)
        self.assertEqual(out["kind"], "relationships")
        self.assertEqual(out["data"], direct)
        validate("relationships", out["data"])
        check_relationships_data_semantics(
            out["data"],
            expected_snapshot=snapshot,
            expected_symbol_id=symbol_id,
            expected_direction=direction,
            expected_origin=origin,
            expected_limit=limit,
            expected_edges=expected_edges,
            expected_truncated=expected_truncated,
        )
        return direct, batch

    def test_relationships_real_tcp_git_scip_oracle_parity_and_head(self) -> None:
        snap = self.snapshot_b
        # Independent raw SCIP facts -> stored rows -> API payloads on B.
        cases = [
            (self.source_b, "outgoing", "origin-A", None, 6, False, 20),
            (self.source_b, "outgoing", "origin-B", 20, 3, False, 20),
            (self.source_b, "outgoing", None, None, 9, False, 20),
            (self.source_b, "outgoing", "origin-A", 2, 2, True, 2),
            (self.source_b, "outgoing", "origin-A", 6, 6, False, 6),
            (self.source_b, "outgoing", "origin-A", 8, 6, False, 8),
            (self.source_b, "outgoing", None, 9, 9, False, 9),
            (self.source_b, "outgoing", None, 8, 8, True, 8),
            (self.source_b, "outgoing", None, 100, 9, False, 100),
            (self.target_external_b, "incoming", None, None, 3, False, 20),
            (self.target_external_b, "incoming", "origin-A", None, 2, False, 20),
            (self.target_external_b, "incoming", "origin-B", None, 1, False, 20),
            (self.local_a_b, "incoming", None, None, 1, False, 20),
            (self.local_b_b, "incoming", None, None, 1, False, 20),
            (self.local_a_b, "incoming", "origin-B", None, 0, False, 20),
            (self.local_a_b, "outgoing", None, None, 0, False, 20),
            (self.l1_shared_b, "outgoing", None, None, 0, False, 20),
            (self.l1_shared_b, "outgoing", "origin-A", None, 0, False, 20),
            (self.l1_shared_b, "incoming", None, None, 0, False, 20),
            (self.l1_only_b, "outgoing", None, None, 0, False, 20),
            (self.l1_only_b, "incoming", None, None, 0, False, 20),
            (self.source_b, "outgoing", "unknown-origin", None, 0, False, 20),
            (self.unicode_source_b, "outgoing", "origin-A", None, 1, False, 20),
            (self.unicode_source_b, "outgoing", None, None, 1, False, 20),
        ]
        for symbol_id, direction, origin, limit, count, truncated, effective_limit in cases:
            with self.subTest(
                symbol_id=symbol_id,
                direction=direction,
                origin=origin,
                limit=limit,
            ):
                oracle = self.oracle_b if symbol_id in {
                    self.source_b,
                    self.target_external_b,
                    self.local_a_b,
                    self.local_b_b,
                    self.unicode_source_b,
                    self.l1_shared_b,
                    self.l1_only_b,
                } else self.oracle_b
                expected_edges, expected_truncated, _ = self.expected_page(
                    oracle, symbol_id, direction, origin, limit
                )
                self.assertEqual(len(expected_edges), count)
                self.assertEqual(expected_truncated, truncated)
                direct, _batch = self.assert_relationships_parity(
                    self.server_b.port,
                    snap,
                    symbol_id,
                    direction,
                    origin=origin,
                    limit=limit,
                    oracle=oracle,
                )
                self.assertEqual(direct["limit"], effective_limit)
                self.assertEqual(len(direct["edges"]), count)
                self.assertIs(direct["truncated"], truncated)
                # API output must not leak future/dirty files.
                serialized = json.dumps(direct, ensure_ascii=False)
                self.assertNotIn("future_only", serialized)
                self.assertNotIn("dirty_only", serialized)
                self.assertNotIn("start_byte", serialized)
                self.assertNotIn("evidence", serialized)
        # Identity / provenance invariants derived independently of the API.
        origin_a = [edge for edge in self.oracle_b if edge["origin"] == "origin-A"]
        origin_b = [edge for edge in self.oracle_b if edge["origin"] == "origin-B"]
        self.assertEqual(len(origin_a), 7)
        self.assertEqual(len(origin_b), 3)
        duplicate_edges = [
            edge
            for edge in origin_a
            if edge["target_symbol"] == REL_TARGET_RAW
            and edge["is_reference"] is True
            and edge["is_definition"] is False
        ]
        self.assertEqual(len(duplicate_edges), 1)
        rel_file_id = self._file_id(self.index_b, "src/rel.c")
        dup_file_id = self._file_id(self.index_b, REL_REL_DUP_PATH)
        expected_min_file = (
            "src/rel.c" if rel_file_id < dup_file_id else REL_REL_DUP_PATH
        )
        self.assertEqual(duplicate_edges[0]["source_file"], expected_min_file)
        conflict_edges = [
            edge for edge in origin_a if edge["target_symbol"] == REL_TARGET_RAW
        ]
        self.assertEqual(len(conflict_edges), 2)
        self.assertEqual(
            {(edge["is_reference"], edge["is_definition"]) for edge in conflict_edges},
            {(True, False), (False, True)},
        )
        local_edges = [
            edge
            for edge in self.oracle_b
            if edge["target_symbol"] == REL_LOCAL_RAW
        ]
        self.assertEqual(len(local_edges), 2)
        self.assertEqual(
            {edge["origin"] for edge in local_edges},
            {"origin-A", "origin-B"},
        )
        self.assertNotEqual(
            local_edges[0]["target_symbol_id"], local_edges[1]["target_symbol_id"]
        )
        for edge in self.oracle_b:
            self.assertIn(edge["source_file"], self.tree_b)
        unicode_edges = [
            edge
            for edge in self.oracle_b
            if edge["source_symbol"] == REL_UNICODE_SOURCE_RAW
        ]
        self.assertEqual(len(unicode_edges), 1)
        self.assertEqual(unicode_edges[0]["source_file"], self.unicode_path)
        self.assertEqual(unicode_edges[0]["target_symbol"], REL_UNICODE_EDGE_TARGET_RAW)
        self.assertTrue(unicode_edges[0]["is_reference"])
        self.assertTrue(unicode_edges[0]["is_definition"])
        self.assertFalse(unicode_edges[0]["is_implementation"])
        self.assertFalse(unicode_edges[0]["is_type_definition"])
        # Same-name different identity: L1 shared_name vs SCIP source symbol.
        self.assertEqual(
            self._query(
                self.index_b,
                "SELECT name FROM symbols WHERE id=?",
                (self.l1_shared_b,),
            )[0][0],
            "shared_name",
        )
        self.assertEqual(
            self._query(
                self.index_b,
                "SELECT raw_symbol FROM symbols WHERE id=?",
                (self.source_b,),
            )[0][0],
            REL_SOURCE_RAW,
        )
        self.assertIn("shared_name", REL_SOURCE_RAW)
        self.assertNotEqual(self.l1_shared_b, self.source_b)
        # A/B fixed generation isolation and wrong-pin errors.
        direct_a, _ = self.assert_relationships_parity(
            self.server_a.port,
            self.snapshot_a,
            self.source_a,
            "outgoing",
            origin="origin-A",
            oracle=self.oracle_a,
        )
        self.assertEqual(len(direct_a["edges"]), 6)
        self.assertEqual(direct_a["snapshot_id"], self.snapshot_a)
        self.assertIn("src/rel.c", self.tree_a)
        self.assertIn(self.unicode_path, self.tree_a)
        status, wrong_pin = self.relationships_get(
            self.server_b.port,
            self.snapshot_a,
            self.source_b,
            "outgoing",
        )
        self.assertEqual(status, 409, wrong_pin)
        validate("error", wrong_pin)
        self.assertEqual(wrong_pin["code"], "snapshot_mismatch")
        self.assertFalse(wrong_pin["retryable"])
        self.assertNotIn("data", wrong_pin)
        status, wrong_pin_a = self.relationships_get(
            self.server_a.port,
            self.snapshot_b,
            self.source_a,
            "outgoing",
        )
        self.assertEqual(status, 409, wrong_pin_a)
        validate("error", wrong_pin_a)
        self.assertEqual(wrong_pin_a["code"], "snapshot_mismatch")
        # GET trims snapshot_id before comparison; context keeps raw pins.
        status, padded = self.relationships_get(
            self.server_b.port,
            f"  {snap}  ",
            self.source_b,
            "outgoing",
            origin="origin-A",
        )
        self.assertEqual(status, 200, padded)
        validate("relationships", padded)
        self.assertEqual(padded["snapshot_id"], snap)
        status, raw_pad, pad_batch = self.post_context_items(
            self.server_b.port,
            f"  {snap}  ",
            [
                {
                    "kind": "relationships",
                    "symbol_id": self.source_b,
                    "direction": "outgoing",
                }
            ],
        )
        self.assertEqual(status, 409, pad_batch)
        validate("error", pad_batch)
        self.assertEqual(pad_batch["code"], "snapshot_mismatch")
        self.assertNotIn("data", pad_batch)
        # This route is GET-only: axum default HEAD runs GET semantics and
        # strips the body (no explicit 405/Allow: GET like refs).
        valid_target = (
            "/api/v1/relationships?"
            + urllib.parse.urlencode(
                {
                    "snapshot_id": snap,
                    "symbol_id": self.source_b,
                    "direction": "outgoing",
                    "origin": "origin-A",
                    "limit": 2,
                }
            )
        )
        status, get_headers, get_body = http_raw(self.server_b.port, "GET", valid_target)
        self.assertEqual(status, 200, get_body[:200])
        head_status, head_headers, head_body = http_raw(
            self.server_b.port, "HEAD", valid_target
        )
        self.assertEqual(head_status, 200, head_headers)
        self.assertEqual(head_body, b"")
        self.assertEqual(head_headers.get("content-type"), get_headers.get("content-type"))
        self.assertEqual(head_headers.get("content-length"), str(len(get_body)))
        for bad_target, expected_status in (
            (
                "/api/v1/relationships?"
                + urllib.parse.urlencode(
                    {
                        "snapshot_id": snap,
                        "symbol_id": self.source_b,
                        "direction": "both",
                    }
                ),
                400,
            ),
            ("/api/v1/relationships?symbol_id=1&direction=outgoing", 400),
            (
                "/api/v1/relationships?"
                + urllib.parse.urlencode(
                    {
                        "snapshot_id": snap,
                        "symbol_id": self.unknown_symbol_id,
                        "direction": "outgoing",
                    }
                ),
                404,
            ),
        ):
            head_status, head_headers, head_body = http_raw(
                self.server_b.port, "HEAD", bad_target
            )
            self.assertEqual(head_status, expected_status, head_headers)
            self.assertEqual(head_body, b"")
            self.assertEqual(head_headers.get("content-type"), "application/json")

    def test_relationships_real_tcp_errors_old_format_nullable_and_context_isolation(
        self,
    ) -> None:
        port = self.server_b.port
        snap = self.snapshot_b
        # GET typed errors without data.
        for snapshot, symbol_id, direction, origin, limit, expected_status, code in (
            (None, self.source_b, "outgoing", None, None, 400, "bad_request"),
            ("   ", self.source_b, "outgoing", None, None, 400, "bad_request"),
            (snap, self.source_b, "both", None, None, 400, "bad_request"),
            (snap, self.source_b, "", None, None, 400, "bad_request"),
            (snap, self.source_b, "outgoing", None, 0, 400, "bad_request"),
            (snap, self.source_b, "outgoing", None, 101, 400, "bad_request"),
            (snap, self.unknown_symbol_id, "outgoing", None, None, 404, "not_found"),
        ):
            status, payload = self.relationships_get(
                port,
                snapshot,
                symbol_id,
                direction,
                origin=origin,
                limit=limit,
            )
            self.assertEqual(status, expected_status, payload)
            validate("error", payload)
            self.assertEqual(payload["code"], code)
            self.assertFalse(payload["retryable"])
            self.assertNotIn("data", payload)
        # Malformed limits are rejected by query extraction.
        for raw_limit in ("-1", "abc", "18446744073709551616"):
            target = (
                "/api/v1/relationships?"
                + f"snapshot_id={query_encode(snap)}&symbol_id={self.source_b}"
                + f"&direction=outgoing&limit={raw_limit}"
            )
            status, _headers, body = http_raw(port, "GET", target)
            self.assertEqual(status, 400, (raw_limit, body[:300]))
            payload = json.loads(body)
            validate("error", payload)
            self.assertEqual(payload["code"], "bad_request")
            self.assertNotIn("data", payload)
        huge_bad_direction = "x" * 512
        status, payload = self.relationships_get(
            port, snap, self.source_b, huge_bad_direction
        )
        self.assertEqual(status, 400, payload)
        validate("error", payload)
        self.assertEqual(payload["error"], "direction must be incoming or outgoing")
        self.assertNotIn(huge_bad_direction, payload["error"])
        # Context item errors are isolated, never carry data, and never echo
        # the unbounded invalid direction into the error message.
        items = [
            {
                "kind": "relationships",
                "symbol_id": self.source_b,
                "direction": "outgoing",
                "origin": "origin-A",
                "limit": 2,
            },
            {
                "kind": "relationships",
                "symbol_id": self.source_b,
                "direction": "both",
            },
            {
                "kind": "relationships",
                "symbol_id": self.source_b,
                "direction": huge_bad_direction,
            },
            {
                "kind": "relationships",
                "symbol_id": self.source_b,
                "direction": "outgoing",
                "limit": 0,
            },
            {
                "kind": "relationships",
                "symbol_id": self.source_b,
                "direction": "outgoing",
                "limit": 101,
            },
            {
                "kind": "relationships",
                "symbol_id": self.unknown_symbol_id,
                "direction": "outgoing",
            },
            {
                "kind": "relationships",
                "symbol_id": self.target_external_b,
                "direction": "incoming",
                "origin": "origin-B",
            },
        ]
        status, raw, batch = self.post_context_items(port, snap, items)
        self.assertEqual(status, 200, batch)
        batch = self.assert_batch_envelope(raw, batch, complete=True)
        self.assertTrue(batch["items"][0]["ok"], batch["items"][0])
        self.assertTrue(batch["items"][6]["ok"], batch["items"][6])
        validate("relationships", batch["items"][0]["data"])
        validate("relationships", batch["items"][6]["data"])
        expected_page, truncated, limit = self.expected_page(
            self.oracle_b, self.source_b, "outgoing", "origin-A", 2
        )
        check_relationships_data_semantics(
            batch["items"][0]["data"],
            expected_snapshot=snap,
            expected_symbol_id=self.source_b,
            expected_direction="outgoing",
            expected_origin="origin-A",
            expected_limit=2,
            expected_edges=expected_page,
            expected_truncated=truncated,
        )
        for index in (1, 2, 3, 4):
            item = batch["items"][index]
            self.assertFalse(item["ok"], item)
            self.assertNotIn("data", item)
            validate("context_item_error", item["error"])
            self.assertEqual(item["error"]["code"], "bad_request")
            self.assertFalse(item["error"]["retryable"])
            self.assertNotIn(huge_bad_direction, item["error"]["error"])
        self.assertEqual(batch["items"][5]["error"]["code"], "not_found")
        self.assertNotIn("data", batch["items"][5])
        self.assertEqual(batch["items"][6]["data"]["direction"], "incoming")
        self.assertEqual(batch["items"][6]["data"]["origin"], "origin-B")
        self.assertEqual(len(batch["items"][6]["data"]["edges"]), 1)

        # Old format-22 copied snapshot lacking explicit-origin composite
        # indexes: unfiltered works; explicit origin is typed conflict; context
        # isolates the item error without data.
        with XrefServe(self.old_index, self.repo) as old_server:
            old_snap = old_server.snapshot_id()
            self.assertEqual(old_snap, snap)
            status, old_unfiltered = self.relationships_get(
                old_server.port,
                old_snap,
                self.source_b,
                "outgoing",
                limit=20,
            )
            self.assertEqual(status, 200, old_unfiltered)
            validate("relationships", old_unfiltered)
            expected_all, truncated_all, _ = self.expected_page(
                self.oracle_b, self.source_b, "outgoing", None, 20
            )
            check_relationships_data_semantics(
                old_unfiltered,
                expected_snapshot=old_snap,
                expected_symbol_id=self.source_b,
                expected_direction="outgoing",
                expected_origin=None,
                expected_limit=20,
                expected_edges=expected_all,
                expected_truncated=truncated_all,
            )
            status, old_out = self.relationships_get(
                old_server.port,
                old_snap,
                self.source_b,
                "outgoing",
                origin="origin-A",
            )
            self.assertEqual(status, 409, old_out)
            validate("error", old_out)
            self.assertEqual(old_out["code"], "relationship_origin_index_missing")
            self.assertFalse(old_out["retryable"])
            self.assertIn("idx_relationships_source_origin", old_out["error"])
            self.assertIn("fresh index", old_out["error"])
            self.assertIn("re-import SCIP", old_out["error"])
            self.assertNotIn("data", old_out)
            status, old_in = self.relationships_get(
                old_server.port,
                old_snap,
                self.target_external_b,
                "incoming",
                origin="origin-A",
            )
            self.assertEqual(status, 409, old_in)
            validate("error", old_in)
            self.assertEqual(old_in["code"], "relationship_origin_index_missing")
            self.assertIn("idx_relationships_target_origin", old_in["error"])
            status, old_in_ok = self.relationships_get(
                old_server.port,
                old_snap,
                self.target_external_b,
                "incoming",
                limit=20,
            )
            self.assertEqual(status, 200, old_in_ok)
            validate("relationships", old_in_ok)
            status, raw_old, old_batch = self.post_context_items(
                old_server.port,
                old_snap,
                [
                    {
                        "kind": "relationships",
                        "symbol_id": self.source_b,
                        "direction": "outgoing",
                        "limit": 2,
                    },
                    {
                        "kind": "relationships",
                        "symbol_id": self.source_b,
                        "direction": "outgoing",
                        "origin": "origin-A",
                    },
                    {
                        "kind": "relationships",
                        "symbol_id": self.target_external_b,
                        "direction": "incoming",
                        "origin": "origin-A",
                    },
                    {
                        "kind": "relationships",
                        "symbol_id": self.target_external_b,
                        "direction": "incoming",
                    },
                ],
            )
            self.assertEqual(status, 200, old_batch)
            old_batch = self.assert_batch_envelope(raw_old, old_batch, complete=True)
            self.assertTrue(old_batch["items"][0]["ok"])
            self.assertTrue(old_batch["items"][3]["ok"])
            validate("relationships", old_batch["items"][0]["data"])
            validate("relationships", old_batch["items"][3]["data"])
            for index in (1, 2):
                item = old_batch["items"][index]
                self.assertFalse(item["ok"], item)
                self.assertNotIn("data", item)
                validate("context_item_error", item["error"])
                self.assertEqual(
                    item["error"]["code"], "relationship_origin_index_missing"
                )
                self.assertFalse(item["error"]["retryable"])
                self.assertIn("fresh index", item["error"]["error"])
                self.assertIn("re-import SCIP", item["error"]["error"])
            self.assertEqual(old_batch["work"]["failed_items"], 2)
            self.assertEqual(old_batch["work"]["relationships_items_ok"], 2)

        # Corrupt/legacy dangling provenance: source_file null with
        # source_file_id=999999 is legal closed data and GET/context parity.
        with XrefServe(self.nullable_index, self.repo) as nullable_server:
            nullable_snap = nullable_server.snapshot_id()
            self.assertEqual(nullable_snap, snap)
            expected_edges, expected_truncated, _ = self.expected_page(
                self.oracle_b, self.source_b, "outgoing", "origin-A", 20
            )
            changed = [
                edge
                for edge in expected_edges
                if edge["origin"] == "origin-A"
                and edge["target_symbol"] == REL_TARGET_RAW
                and edge["is_reference"] is True
                and edge["is_definition"] is False
            ]
            self.assertEqual(len(changed), 1, changed)
            for edge in expected_edges:
                if (
                    edge["origin"] == "origin-A"
                    and edge["target_symbol"] == REL_TARGET_RAW
                    and edge["is_reference"] is True
                    and edge["is_definition"] is False
                ):
                    edge["source_file_id"] = 999999
                    edge["source_file"] = None
            direct, _ = self.assert_relationships_parity(
                nullable_server.port,
                nullable_snap,
                self.source_b,
                "outgoing",
                origin="origin-A",
                limit=20,
                oracle=self.oracle_b,
                expected_edges_override=expected_edges,
            )
            null_edges = [edge for edge in direct["edges"] if edge["source_file"] is None]
            self.assertEqual(len(null_edges), 1)
            self.assertEqual(null_edges[0]["source_file_id"], 999999)
            self.assertIsNone(null_edges[0]["source_file"])

        # Negative control: a readable copied DB with nullable source_file_id
        # DDL + NULL row must be rejected by the real CLI/Searcher loader.
        loader = subprocess.run(
            [
                str(BINARY),
                "serve",
                "-i",
                str(self.nullable_ddl_index),
                "-r",
                str(self.repo),
                "-p",
                str(free_port()),
                "--bind",
                "127.0.0.1",
            ],
            capture_output=True,
            text=True,
            timeout=20,
        )
        loader_output = (loader.stdout or "") + (loader.stderr or "")
        self.assertNotEqual(loader.returncode, 0, loader_output)
        self.assertIn(
            "symbol_relationships.source_file_id must be NOT NULL",
            loader_output,
        )

    def test_relationships_schema_mutations_and_semantic_oracle(self) -> None:
        port = self.server_b.port
        snap = self.snapshot_b
        status, full = self.relationships_get(
            port, snap, self.source_b, "outgoing", origin="origin-A", limit=20
        )
        self.assertEqual(status, 200, full)
        status, limited = self.relationships_get(
            port, snap, self.source_b, "outgoing", origin="origin-A", limit=2
        )
        self.assertEqual(status, 200, limited)
        status, exact_limit = self.relationships_get(
            port, snap, self.source_b, "outgoing", origin="origin-A", limit=6
        )
        self.assertEqual(status, 200, exact_limit)
        status, empty = self.relationships_get(
            port, snap, self.l1_only_b, "outgoing", limit=20
        )
        self.assertEqual(status, 200, empty)
        self.assertEqual(len(full["edges"]), 6)
        self.assertEqual(len(limited["edges"]), 2)
        self.assertEqual(len(exact_limit["edges"]), 6)
        self.assertEqual(empty["edges"], [])
        validator = VALIDATORS["relationships"]
        for payload in (full, limited, exact_limit, empty):
            validator.validate(payload)
        # source_file_id is required non-null i64; only source_file may be
        # null for a loadable dangling id (integer id + null joined path).
        edge_base = copy.deepcopy(full["edges"][0])
        for source_file in (None, "src/rel.c"):
            legal = copy.deepcopy(empty)
            legal["limit"] = 1
            legal["edges"] = [copy.deepcopy(edge_base)]
            legal["edges"][0]["source_file_id"] = 7
            legal["edges"][0]["source_file"] = source_file
            validator.validate(legal)
        for source_file in (None, "src/rel.c"):
            bad = copy.deepcopy(empty)
            bad["limit"] = 1
            bad["edges"] = [copy.deepcopy(edge_base)]
            bad["edges"][0]["source_file_id"] = None
            bad["edges"][0]["source_file"] = source_file
            with self.assertRaises(
                ValidationError, msg=f"null source_file_id with {source_file!r}"
            ):
                validator.validate(bad)
        # Truncated=true requires non-empty edges; empty requires false.
        bad = copy.deepcopy(empty)
        bad["truncated"] = True
        with self.assertRaises(ValidationError, msg="truncated true empty"):
            validator.validate(bad)
        legal_true = copy.deepcopy(limited)
        validator.validate(legal_true)
        legal_false_empty = copy.deepcopy(empty)
        legal_false_empty["truncated"] = False
        validator.validate(legal_false_empty)
        # Required/extra/type/static bounds mutations.
        for field in list(full):
            bad = copy.deepcopy(full)
            bad.pop(field)
            with self.assertRaises(ValidationError, msg=f"missing top {field}"):
                validator.validate(bad)
        for extra in ("extra", "data", "budget", "partial_reason", "next_cursor"):
            bad = copy.deepcopy(full)
            bad[extra] = None
            with self.assertRaises(ValidationError, msg=f"extra top {extra}"):
                validator.validate(bad)
        for field, value in (
            ("snapshot_id", ""),
            ("snapshot_id", 1),
            ("symbol_id", "1"),
            ("symbol_id", True),
            ("symbol_id", 9223372036854775808),
            ("direction", "both"),
            ("direction", []),
            ("origin", 1),
            ("origin", True),
            ("limit", 0),
            ("limit", 101),
            ("limit", "20"),
            ("limit", True),
            ("edges", {}),
            ("truncated", "false"),
            ("truncated", 0),
        ):
            bad = copy.deepcopy(full)
            bad[field] = value
            with self.assertRaises(
                ValidationError, msg=f"bad top {field}={value!r}"
            ):
                validator.validate(bad)
        # Legal numeric extremes: full Rust i64 range for ids is not an
        # artificial positivity assumption; limit bounds 1 and 100 are legal.
        for field in (
            "symbol_id",
            "relationship_id",
            "source_symbol_id",
            "target_symbol_id",
            "source_file_id",
        ):
            for value in (-9223372036854775808, 0, 9223372036854775807):
                legal = copy.deepcopy(full)
                if field == "symbol_id":
                    legal["symbol_id"] = value
                else:
                    legal["edges"][0][field] = value
                validator.validate(legal)
        for limit in (1, 100):
            legal = copy.deepcopy(empty)
            legal["limit"] = limit
            validator.validate(legal)
        # Edge required/extra/wrong-type mutations.
        for field in list(edge_base):
            bad = copy.deepcopy(full)
            bad["edges"][0].pop(field)
            with self.assertRaises(ValidationError, msg=f"missing edge {field}"):
                validator.validate(bad)
        for extra in ("extra", "start_byte", "end_byte", "start_line", "evidence", "target_file"):
            bad = copy.deepcopy(full)
            bad["edges"][0][extra] = 1
            with self.assertRaises(ValidationError, msg=f"edge extra {extra}"):
                validator.validate(bad)
        for field, value in (
            ("relationship_id", None),
            ("relationship_id", "1"),
            ("relationship_id", 9223372036854775808),
            ("origin", None),
            ("origin", 1),
            ("source_symbol", None),
            ("source_symbol", 1),
            ("target_symbol", None),
            ("target_symbol", 1),
            ("source_symbol_id", None),
            ("source_symbol_id", "1"),
            ("target_symbol_id", None),
            ("target_symbol_id", "1"),
            ("source_file_id", "1"),
            ("source_file_id", None),
            ("source_file_id", 9223372036854775808),
            ("source_file", 1),
            ("source_file", True),
            ("is_reference", 0),
            ("is_reference", "false"),
            ("is_implementation", 1),
            ("is_type_definition", None),
            ("is_definition", 0),
        ):
            bad = copy.deepcopy(full)
            bad["edges"][0][field] = value
            with self.assertRaises(
                ValidationError, msg=f"bad edge {field}={value!r}"
            ):
                validator.validate(bad)
        # Semantic helper positive controls.
        expected_full = full["edges"]
        expected_limited = limited["edges"]
        expected_exact = exact_limit["edges"]
        for payload, expected_edges, truncated in (
            (full, expected_full, False),
            (limited, expected_limited, True),
            (exact_limit, expected_exact, False),
            (empty, [], False),
        ):
            check_relationships_data_semantics(
                payload,
                expected_snapshot=snap,
                expected_symbol_id=payload["symbol_id"],
                expected_direction=payload["direction"],
                expected_origin=payload["origin"],
                expected_limit=payload["limit"],
                expected_edges=expected_edges,
                expected_truncated=truncated,
            )
        # Unconditional selector membership checks: basic direction/origin
        # invariants hold even when expected_edges is not supplied.
        status, incoming_filtered = self.relationships_get(
            port,
            snap,
            self.target_external_b,
            "incoming",
            origin="origin-A",
            limit=20,
        )
        self.assertEqual(status, 200, incoming_filtered)
        validator.validate(incoming_filtered)
        self.assertEqual(len(incoming_filtered["edges"]), 2)
        check_relationships_data_semantics(
            incoming_filtered,
            expected_snapshot=snap,
            expected_symbol_id=self.target_external_b,
            expected_direction="incoming",
            expected_origin="origin-A",
            expected_limit=20,
            expected_truncated=False,
        )
        status, incoming_unfiltered = self.relationships_get(
            port,
            snap,
            self.target_external_b,
            "incoming",
            limit=20,
        )
        self.assertEqual(status, 200, incoming_unfiltered)
        validator.validate(incoming_unfiltered)
        check_relationships_data_semantics(
            incoming_unfiltered,
            expected_snapshot=snap,
            expected_symbol_id=self.target_external_b,
            expected_direction="incoming",
            expected_origin=None,
            expected_limit=20,
            expected_truncated=False,
        )
        check_relationships_data_semantics(
            empty,
            expected_snapshot=snap,
            expected_symbol_id=self.l1_only_b,
            expected_direction="outgoing",
            expected_origin=None,
            expected_limit=20,
            expected_truncated=False,
        )
        check_relationships_data_semantics(
            limited,
            expected_snapshot=snap,
            expected_symbol_id=self.source_b,
            expected_direction="outgoing",
            expected_origin="origin-A",
            expected_limit=2,
            expected_truncated=True,
        )
        # Self-loop remains legal when its selector endpoint matches.
        self_loop = copy.deepcopy(incoming_filtered)
        self_loop["edges"] = [copy.deepcopy(incoming_filtered["edges"][0])]
        self_loop["edges"][0]["source_symbol_id"] = self.target_external_b
        self_loop["edges"][0]["target_symbol_id"] = self.target_external_b
        self_loop["limit"] = 20
        self_loop["truncated"] = False
        validator.validate(self_loop)
        check_relationships_data_semantics(
            self_loop,
            expected_snapshot=snap,
            expected_symbol_id=self.target_external_b,
            expected_direction="incoming",
            expected_origin="origin-A",
            expected_limit=20,
            expected_truncated=False,
        )
        for label, payload, exp_symbol, exp_dir, exp_origin in (
            (
                "helper incoming edge wrong target",
                copy.deepcopy(incoming_filtered),
                self.target_external_b,
                "incoming",
                "origin-A",
            ),
            (
                "helper incoming edge wrong origin",
                copy.deepcopy(incoming_filtered),
                self.target_external_b,
                "incoming",
                "origin-A",
            ),
            (
                "helper outgoing edge wrong source",
                copy.deepcopy(full),
                self.source_b,
                "outgoing",
                "origin-A",
            ),
            (
                "helper outgoing edge wrong origin",
                copy.deepcopy(full),
                self.source_b,
                "outgoing",
                "origin-A",
            ),
        ):
            if label.endswith("wrong target"):
                payload["edges"][0]["target_symbol_id"] = self.source_b
            elif label.endswith("wrong source"):
                payload["edges"][0]["source_symbol_id"] = self.unicode_source_b
            else:
                payload["edges"][0]["origin"] = "origin-B"
            validator.validate(payload)
            with self.subTest(helper_selector_negative=label):
                with self.assertRaises(AssertionError, msg=label):
                    check_relationships_data_semantics(
                        payload,
                        expected_snapshot=snap,
                        expected_symbol_id=exp_symbol,
                        expected_direction=exp_dir,
                        expected_origin=exp_origin,
                        expected_limit=20,
                        expected_truncated=False,
                    )
        # Semantic helper negative controls: these remain schema-valid where
        # applicable but must be rejected by the independent helper.
        semantic_bad = []
        bad = copy.deepcopy(full)
        bad["snapshot_id"] = "wrong-snapshot"
        semantic_bad.append(("snapshot echo", bad, snap, self.source_b, "outgoing", "origin-A", 20, None, False))
        bad = copy.deepcopy(full)
        bad["symbol_id"] = self.unknown_symbol_id
        semantic_bad.append(("symbol echo", bad, snap, self.source_b, "outgoing", "origin-A", 20, None, False))
        bad = copy.deepcopy(full)
        bad["direction"] = "incoming"
        semantic_bad.append(("direction echo", bad, snap, self.source_b, "outgoing", "origin-A", 20, None, False))
        bad = copy.deepcopy(full)
        bad["origin"] = "origin-B"
        semantic_bad.append(("origin echo", bad, snap, self.source_b, "outgoing", "origin-A", 20, None, False))
        bad = copy.deepcopy(full)
        bad["limit"] = 50
        semantic_bad.append(("limit echo", bad, snap, self.source_b, "outgoing", "origin-A", 20, None, False))
        bad = copy.deepcopy(full)
        bad["limit"] = 5
        validator.validate(bad)
        semantic_bad.append(("len > limit", bad, snap, self.source_b, "outgoing", "origin-A", 5, None, None))
        bad = copy.deepcopy(limited)
        bad["limit"] = 3
        validator.validate(bad)
        semantic_bad.append(("truncated len != limit", bad, snap, self.source_b, "outgoing", "origin-A", 3, None, True))
        bad = copy.deepcopy(limited)
        validator.validate(bad)
        semantic_bad.append(("truncated expected false", bad, snap, self.source_b, "outgoing", "origin-A", 2, None, False))
        bad = copy.deepcopy(full)
        validator.validate(bad)
        semantic_bad.append(("untruncated expected true", bad, snap, self.source_b, "outgoing", "origin-A", 20, None, True))
        bad = copy.deepcopy(full)
        bad["edges"][1]["relationship_id"] = bad["edges"][0]["relationship_id"]
        validator.validate(bad)
        semantic_bad.append(("duplicate relationship id", bad, snap, self.source_b, "outgoing", "origin-A", 20, None, False))
        bad = copy.deepcopy(full)
        bad["edges"][0], bad["edges"][1] = bad["edges"][1], bad["edges"][0]
        validator.validate(bad)
        semantic_bad.append(("reversed relationship order", bad, snap, self.source_b, "outgoing", "origin-A", 20, None, False))
        for label, payload, exp_snap, exp_sym, exp_dir, exp_origin, exp_limit, exp_edges, exp_trunc in semantic_bad:
            with self.subTest(semantic_negative=label):
                with self.assertRaises(AssertionError, msg=label):
                    check_relationships_data_semantics(
                        payload,
                        expected_snapshot=exp_snap,
                        expected_symbol_id=exp_sym,
                        expected_direction=exp_dir,
                        expected_origin=exp_origin,
                        expected_limit=exp_limit,
                        expected_edges=exp_edges,
                        expected_truncated=exp_trunc,
                    )
        for field, value in (
            ("origin", "origin-B"),
            ("source_symbol", "tampered"),
            ("target_symbol", "tampered"),
            ("source_symbol_id", 999),
            ("target_symbol_id", 999),
            ("source_file_id", 999),
            ("source_file", "tampered.c"),
            ("is_reference", not full["edges"][0]["is_reference"]),
        ):
            tampered = copy.deepcopy(expected_full)
            tampered[0][field] = value
            with self.subTest(expected_edge_tamper=field):
                with self.assertRaises(AssertionError, msg=f"expected {field}"):
                    check_relationships_data_semantics(
                        full,
                        expected_snapshot=snap,
                        expected_symbol_id=self.source_b,
                        expected_direction="outgoing",
                        expected_origin="origin-A",
                        expected_limit=20,
                        expected_edges=tampered,
                        expected_truncated=False,
                    )
        # Context wrapper nested mutations and error branch no data.
        status, raw_batch, batch = self.post_context_items(
            port,
            snap,
            [
                {
                    "kind": "relationships",
                    "symbol_id": self.source_b,
                    "direction": "outgoing",
                    "origin": "origin-A",
                    "limit": 2,
                }
            ],
        )
        self.assertEqual(status, 200, batch)
        batch = self.assert_batch_envelope(raw_batch, batch, complete=True)
        validate("relationships", batch["items"][0]["data"])
        cv = VALIDATORS["context_response"]
        for label, mutate in (
            ("nested direction both", lambda b: b["items"][0]["data"].update(direction="both")),
            ("nested missing edges", lambda b: b["items"][0]["data"].pop("edges")),
            ("nested extra", lambda b: b["items"][0]["data"].update(extra=1)),
            ("nested edge extra", lambda b: b["items"][0]["data"]["edges"][0].update(range=[1, 2])),
            ("nested edge null source_symbol", lambda b: b["items"][0]["data"]["edges"][0].update(source_symbol=None)),
        ):
            bad_batch = copy.deepcopy(batch)
            mutate(bad_batch)
            with self.assertRaises(ValidationError, msg=label):
                cv.validate(bad_batch)
        bad_batch = copy.deepcopy(batch)
        bad_batch["items"][0] = {
            "index": 0,
            "kind": "relationships",
            "ok": False,
            "error": {
                "error": "direction must be incoming or outgoing",
                "code": "bad_request",
                "retryable": False,
            },
        }
        cv.validate(bad_batch)
        bad_batch["items"][0]["data"] = {}
        with self.assertRaises(ValidationError, msg="error item with data"):
            cv.validate(bad_batch)

    def test_openapi_relationships_path_and_contract_refs(self) -> None:
        spec = openapi_spec()
        self.assertEqual(
            set(spec["paths"]),
            {
                "/api/v1/search",
                "/api/v1/file",
                "/api/v1/file/find",
                "/api/v1/xref",
                "/api/v1/refs",
                "/api/v1/relationships",
                "/api/v1/workspace",
                "/api/v1/xref/spans",
                "/api/v1/context",
                "/api/v1/file/history/pages",
                "/api/v1/directory/history/pages",
            },
        )
        op = spec["paths"]["/api/v1/relationships"]["get"]
        self.assertEqual(op["operationId"], "listRelationships")
        self.assertIn("GET only", op["description"])
        self.assertIn("HEAD", op["description"])
        self.assertIn("no explicit HEAD 405 handler", op["description"])
        self.assertEqual(
            op["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "./schemas/relationships-response.schema.json",
        )
        self.assertEqual(
            set(op["responses"]),
            {"200", "400", "404", "409", "500", "503"},
        )
        self.assertNotIn("405", op["responses"])
        self.assertNotIn("413", op["responses"])
        conflict = op["responses"]["409"]["content"]["application/json"]["schema"]
        codes = conflict["allOf"][1]["properties"]["code"]["enum"]
        self.assertEqual(
            set(codes), {"snapshot_mismatch", "relationship_origin_index_missing"}
        )
        self.assertEqual(
            conflict["allOf"][1]["properties"]["retryable"]["const"], False
        )
        params = {param["name"]: param for param in op["parameters"]}
        self.assertEqual(
            set(params), {"snapshot_id", "symbol_id", "direction", "origin", "limit"}
        )
        for required in ("snapshot_id", "symbol_id", "direction"):
            self.assertTrue(params[required].get("required"), required)
        self.assertEqual(
            params["direction"]["schema"]["enum"], ["incoming", "outgoing"]
        )
        self.assertEqual(
            params["limit"]["schema"],
            {"type": "integer", "minimum": 1, "maximum": 100, "default": 20},
        )
        self.assertEqual(
            params["symbol_id"]["schema"]["minimum"], -9223372036854775808
        )
        self.assertEqual(
            params["symbol_id"]["schema"]["maximum"], 9223372036854775807
        )
        # Context wrapper references the shared closed schema exactly for
        # kind=relationships success items.
        success_item = SCHEMAS["context_response"]["$defs"]["successItem"]
        relationship_branch = [
            branch
            for branch in success_item["allOf"]
            if branch["if"]["properties"]["kind"]["const"] == "relationships"
        ]
        self.assertEqual(len(relationship_branch), 1)
        self.assertEqual(
            relationship_branch[0]["then"]["properties"]["data"]["$ref"],
            "./relationships-response.schema.json",
        )
        # OpenAPI and context-response descriptions no longer call
        # relationships data object-only.
        self.assertNotIn("object-only", OPENAPI.read_text(encoding="utf-8"))
        self.assertNotIn(
            "object-only",
            (SCHEMA_DIR / "context-response.schema.json").read_text(encoding="utf-8"),
        )


@unittest.skipUnless(BINARY.exists(), f"missing xref binary: {BINARY}")
class WorkspaceContractHttpSchemaTest(unittest.TestCase):
    """Real TCP/Git/.repo manifest workspace identity/provenance contract (#190)."""

    @staticmethod
    def _init_mount(root: Path, branch: str, content: str) -> str:
        init_git_repo(root)
        git_run(root, "symbolic-ref", "HEAD", f"refs/heads/{branch}")
        write_repo_file(root, "src/same.c", content)
        git_run(root, "add", "-A")
        git_run(root, "commit", "-q", "-m", f"initial {branch}")
        return git_run(root, "rev-parse", "HEAD")

    @staticmethod
    def _edit_manifest(index: Path, generation: str, mutate) -> None:
        path = index / "generations" / generation / "manifest.json"
        manifest = json.loads(path.read_text(encoding="utf-8"))
        mutate(manifest)
        path.write_text(
            json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8"
        )

    @classmethod
    def _compile_git_wrapper(cls, root: Path) -> Path:
        wrapper_dir = root / "git-wrapper"
        wrapper_dir.mkdir()
        source = root / "git_wrapper.rs"
        source.write_text(
            r"""
use std::env;
use std::fs;
use std::path::Path;
use std::process::{exit, Command};

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.len() >= 3 && args[0] == "-C" && args[2] == "status" {
        let state_file = env::var("OPENXREF_WRAPPER_STATE").expect("state env");
        let count: u32 = fs::read_to_string(&state_file)
            .unwrap_or_default()
            .trim()
            .parse()
            .unwrap_or(0)
            + 1;
        fs::write(&state_file, count.to_string()).expect("write state");
        if count == 2 {
            let mode = env::var("OPENXREF_WRAPPER_MODE").expect("mode env");
            let repo = Path::new(&args[1]);
            if mode == "grow" {
                fs::write(repo.join("late.c"), "int late(void) { return 1; }\n")
                    .expect("write late.c");
            } else if mode == "reduce" {
                let _ = fs::remove_file(repo.join("early.c"));
            }
        }
    }
    let real_git = env::var("OPENXREF_REAL_GIT").expect("real git env");
    let status = Command::new(real_git).args(&args).status().expect("run git");
    exit(status.code().unwrap_or(1));
}
""",
            encoding="utf-8",
        )
        target = wrapper_dir / ("git.exe" if os.name == "nt" else "git")
        rustc = shutil.which("rustc")
        assert rustc, "rustc is required for deterministic capture-time change fixture"
        result = subprocess.run(
            [rustc, "--edition=2021", str(source), "-o", str(target)],
            capture_output=True,
            text=True,
            timeout=60,
        )
        assert result.returncode == 0, (result.stdout, result.stderr)
        return wrapper_dir

    @classmethod
    def _build_with_status_change(
        cls, wrapper_dir: Path, repo: Path, index: Path, state: Path, mode: str
    ) -> str:
        real_git = shutil.which("git")
        assert real_git, "git must be available"
        state.write_text("0", encoding="utf-8")
        env = os.environ.copy()
        env["PATH"] = str(wrapper_dir) + os.pathsep + env.get("PATH", "")
        env["OPENXREF_REAL_GIT"] = real_git
        env["OPENXREF_WRAPPER_STATE"] = str(state)
        env["OPENXREF_WRAPPER_MODE"] = mode
        return build_xref_index_with_args(repo, index, (), env=env)

    @classmethod
    def _runtime_build(cls, server: XrefServe) -> dict:
        status, _headers, caps = server.get("/api/v1/capabilities")
        assert status == 200, caps
        return {
            "version": caps["build"]["version"],
            "commit": caps["build"]["commit"],
            "dirty": caps["build"]["dirty"],
            "index_format": caps["index_format"],
        }

    @classmethod
    def _captured_files(cls, index: Path, generation: str) -> int:
        db = index / "generations" / generation / "index.sqlite"
        con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
        try:
            return con.execute("SELECT COUNT(*) FROM files").fetchone()[0]
        finally:
            con.close()

    @classmethod
    def _expected(
        cls, server: XrefServe, index: Path, snapshot: str | None = None
    ) -> tuple[dict, str, int]:
        generation = snapshot or (
            index / "CURRENT"
        ).read_text(encoding="utf-8").strip()
        manifest = workspace_manifest(index, generation)
        runtime_build = cls._runtime_build(server)
        expected = expected_workspace_from_manifest(
            index, generation, manifest, runtime_build
        )
        captured = cls._captured_files(index, generation)
        return expected, generation, captured

    def workspace_get(
        self,
        port: int,
        snapshot: str | None = None,
        *,
        include_snapshot: bool = False,
    ) -> tuple[int, dict[str, str], bytes, object]:
        target = "/api/v1/workspace"
        if include_snapshot:
            target += "?snapshot_id=" + query_encode(snapshot or "")
        status, headers, body = http_raw(port, "GET", target)
        return status, headers, body, json.loads(body) if body else None

    @classmethod
    def setUpClass(cls) -> None:
        cls.tmp = tempfile.TemporaryDirectory()
        root = Path(cls.tmp.name)
        cls.root = root
        cls.ws_repo = root / "workspace"
        cls.ws_index = root / "workspace-index"
        cls.ws_subset_index = root / "workspace-subset-index"
        cls.plain_repo = root / "plain-git"
        cls.plain_clean_index = root / "plain-clean-index"
        cls.plain_dirty_index = root / "plain-dirty-index"
        cls.plain_dir = root / "plain-dir"
        cls.non_git_index = root / "non-git-index"

        write_repo_file(
            cls.ws_repo,
            ".repo/manifest.xml",
            '<manifest><include name="default.xml"/></manifest>',
        )
        write_repo_file(
            cls.ws_repo,
            ".repo/manifests/default.xml",
            """<manifest>
  <project name="shared/project" path="mount-one" revision="declared/one"/>
  <project name="shared/project" path="mount-two" revision="declared/two"/>
  <project name="unique/project" path="mount-three" revision="declared/three"/>
  <project name="vendor/project" path="vendor/non-git" revision="declared/vendor"/>
  <project name="missing/project" path="missing-mount" revision="declared/missing"/>
</manifest>
""",
        )
        write_repo_file(
            cls.ws_repo,
            ".repo/local_manifests/local.xml",
            '<manifest><extend-project name="unique/project" revision="local/override-one"/></manifest>',
        )
        cls.mount_one_src = "int same(void) { return 1; }\n"
        cls.mount_two_src = "int same(void) { return 2; }\n"
        cls.mount_two_b_src = "int same(void) { return 22; }\n"
        cls.mount_three_src = "int three(void) { return 3; }\n"
        cls.commit_m1 = cls._init_mount(
            cls.ws_repo / "mount-one", "actual-one", cls.mount_one_src
        )
        cls.commit_m2 = cls._init_mount(
            cls.ws_repo / "mount-two", "actual-two", cls.mount_two_src
        )
        cls.commit_m3 = cls._init_mount(
            cls.ws_repo / "mount-three", "actual-three", cls.mount_three_src
        )
        write_repo_file(
            cls.ws_repo, "vendor/non-git/src/same.c", "int vendor(void) { return 5; }\n"
        )
        write_repo_file(cls.ws_repo, "loose.c", "int loose(void) { return 6; }\n")

        cls.snap_a = build_xref_index(cls.ws_repo, cls.ws_index)
        cls.manifest_a = workspace_manifest(cls.ws_index, cls.snap_a)
        cls.snap_subset = build_xref_index_with_args(
            cls.ws_repo,
            cls.ws_subset_index,
            ("--mount", "mount-one/"),
        )
        cls.manifest_subset = workspace_manifest(cls.ws_subset_index, cls.snap_subset)
        assert cls.manifest_subset["workspace_repositories"]["selection"] == {
            "schema_version": 1,
            "kind": "openxref-manifest-mount-subset",
            "mode": "explicit_mounts",
            "selected_mounts": ["mount-one"],
            "captured_files": 1,
        }, cls.manifest_subset["workspace_repositories"]

        # Validate independent raw Git/captured-file/manifest oracle for A.
        repos_a = {
            repo["mount"]: repo
            for repo in cls.manifest_a["workspace_repositories"]["repositories"]
        }
        assert set(repos_a) == {
            "mount-one",
            "mount-two",
            "mount-three",
            "vendor/non-git",
            "missing-mount",
        }
        assert repos_a["mount-one"]["name"] == "shared/project"
        assert repos_a["mount-two"]["name"] == "shared/project"
        assert repos_a["mount-one"]["source_revision"]["commit"] == cls.commit_m1
        assert repos_a["mount-two"]["source_revision"]["commit"] == cls.commit_m2
        assert repos_a["mount-three"]["source_revision"]["commit"] == cls.commit_m3
        assert repos_a["mount-three"]["revision_override"] == {
            "source": "local_manifest",
            "form": "extend_project",
            "declared_revision": "local/override-one",
        }
        assert repos_a["vendor/non-git"]["source_revision"]["kind"] == "directory"
        assert repos_a["missing-mount"]["files"] == 0
        assert repos_a["missing-mount"]["source_revision"]["kind"] == "unknown"
        assert set(repos_a["missing-mount"]["source_revision"]["capture"]) == {
            "captured_files",
            "source_fingerprint",
        }
        assert cls.manifest_a["source_revision"]["kind"] == "directory"
        assert cls.manifest_a["source_revision"]["status"] == "unknown"
        assert (
            cls.manifest_a["source_revision"]["capture"]["captured_files"]
            == cls._captured_files(cls.ws_index, cls.snap_a)
        )
        assert b"return 1" in git_blob(cls.ws_repo / "mount-one", cls.commit_m1, "src/same.c")
        assert b"return 2" in git_blob(cls.ws_repo / "mount-two", cls.commit_m2, "src/same.c")
        assert b"return 3" in git_blob(cls.ws_repo / "mount-three", cls.commit_m3, "src/same.c")

        cls.ws_a_copy = root / "ws-a-copy"
        copy_index_tree(cls.ws_index, cls.ws_a_copy)

        # Generation B: mount-one HEAD moves (empty commit), mount-two becomes
        # dirty without committing, local override changes.
        git_run(cls.ws_repo / "mount-one", "commit", "-q", "--allow-empty", "-m", "B")
        cls.commit_m1_b = git_run(cls.ws_repo / "mount-one", "rev-parse", "HEAD")
        assert cls.commit_m1_b != cls.commit_m1
        write_repo_file(cls.ws_repo / "mount-two", "src/same.c", cls.mount_two_b_src)
        write_repo_file(
            cls.ws_repo,
            ".repo/local_manifests/local.xml",
            '<manifest><extend-project name="unique/project" revision="local/override-two"/></manifest>',
        )
        time.sleep(0.02)
        cls.snap_b = build_xref_index(cls.ws_repo, cls.ws_index)
        assert cls.snap_b != cls.snap_a
        cls.manifest_b = workspace_manifest(cls.ws_index, cls.snap_b)
        repos_b = {
            repo["mount"]: repo
            for repo in cls.manifest_b["workspace_repositories"]["repositories"]
        }
        assert repos_b["mount-one"]["source_revision"]["commit"] == cls.commit_m1_b
        assert repos_b["mount-two"]["source_revision"]["status"] == "dirty"
        assert repos_b["mount-two"]["source_revision"]["commit"] is None
        assert repos_b["mount-two"]["source_revision"]["observed_head"] == cls.commit_m2
        assert repos_b["mount-two"]["source_revision"]["dirty"] is True
        assert repos_b["mount-three"]["revision_override"]["declared_revision"] == "local/override-two"
        assert repos_b["mount-three"]["source_revision"]["commit"] == cls.commit_m3

        # Generation C: commit mount-two dirty content, change override again.
        git_run(cls.ws_repo / "mount-two", "add", "-A")
        git_run(cls.ws_repo / "mount-two", "commit", "-q", "-m", "C")
        cls.commit_m2_b = git_run(cls.ws_repo / "mount-two", "rev-parse", "HEAD")
        assert cls.commit_m2_b != cls.commit_m2
        assert b"return 22" in git_blob(cls.ws_repo / "mount-two", cls.commit_m2_b, "src/same.c")
        write_repo_file(
            cls.ws_repo,
            ".repo/local_manifests/local.xml",
            '<manifest><extend-project name="unique/project" revision="local/override-three"/></manifest>',
        )
        time.sleep(0.02)
        cls.snap_c = build_xref_index(cls.ws_repo, cls.ws_index)
        assert cls.snap_c not in (cls.snap_a, cls.snap_b)
        cls.manifest_c = workspace_manifest(cls.ws_index, cls.snap_c)
        assert (cls.ws_index / "CURRENT").read_text(encoding="utf-8").strip() == cls.snap_c
        repos_c = {
            repo["mount"]: repo
            for repo in cls.manifest_c["workspace_repositories"]["repositories"]
        }
        assert repos_c["mount-one"]["source_revision"]["commit"] == cls.commit_m1_b
        assert repos_c["mount-two"]["source_revision"]["status"] == "clean"
        assert repos_c["mount-two"]["source_revision"]["commit"] == cls.commit_m2_b
        assert repos_c["mount-three"]["revision_override"]["declared_revision"] == "local/override-three"

        # Move live HEAD/dirty worktree further after fixed C; A/B/C must stay
        # immutable and never read live Git.
        git_run(cls.ws_repo / "mount-one", "commit", "-q", "--allow-empty", "-m", "D live")
        cls.live_d = git_run(cls.ws_repo / "mount-one", "rev-parse", "HEAD")
        assert cls.live_d != cls.commit_m1_b
        write_repo_file(
            cls.ws_repo / "mount-two", "src/dirty_live.c", "int dirty_live(void) { return 99; }\n"
        )
        assert git_run(cls.ws_repo / "mount-two", "status", "--porcelain") != ""

        # Independent legacy/unsupported/malformed/loader-reject variants,
        # copied from the fixed A snapshot.
        cls.legacy_index = root / "ws-legacy"
        copy_index_tree(cls.ws_a_copy, cls.legacy_index)
        cls._edit_manifest(
            cls.legacy_index,
            cls.snap_a,
            lambda m: (
                m.pop("source_revision", None),
                m.pop("workspace_repositories", None),
            ),
        )
        cls.unsupported_index = root / "ws-unsupported"
        copy_index_tree(cls.ws_a_copy, cls.unsupported_index)
        cls._edit_manifest(
            cls.unsupported_index,
            cls.snap_a,
            lambda m: (
                m.__setitem__(
                    "source_revision",
                    {
                        "schema_version": 2,
                        "kind": "git",
                        "status": "clean",
                        "capture": {"malformed": True},
                    },
                ),
                m.__setitem__(
                    "workspace_repositories",
                    {
                        "schema_version": 2,
                        "kind": "openxref-workspace-repositories",
                        "repositories": [],
                    },
                ),
            ),
        )
        cls.malformed_entry_index = root / "ws-malformed-entry"
        copy_index_tree(cls.ws_a_copy, cls.malformed_entry_index)
        cls._edit_manifest(
            cls.malformed_entry_index,
            cls.snap_a,
            lambda m: m["workspace_repositories"]["repositories"][0].pop("mount", None),
        )
        cls.bad_override_index = root / "ws-bad-override"
        copy_index_tree(cls.ws_a_copy, cls.bad_override_index)
        cls._edit_manifest(
            cls.bad_override_index,
            cls.snap_a,
            lambda m: m["workspace_repositories"]["repositories"][0].__setitem__(
                "revision_override",
                {
                    "source": "local_manifest",
                    "form": "extend_project",
                    "declared_revision": "",
                },
            ),
        )
        cls.missing_repo_source_index = root / "ws-missing-repo-source"
        copy_index_tree(cls.ws_a_copy, cls.missing_repo_source_index)
        def _drop_mount_one_source(m: dict) -> None:
            for entry in m["workspace_repositories"]["repositories"]:
                if entry.get("mount") == "mount-one":
                    entry.pop("source_revision", None)
                    return
            raise AssertionError("mount-one missing")

        cls._edit_manifest(
            cls.missing_repo_source_index,
            cls.snap_a,
            _drop_mount_one_source,
        )
        cls.bad_selection_index = root / "ws-bad-selection"
        copy_index_tree(cls.ws_a_copy, cls.bad_selection_index)
        cls._edit_manifest(
            cls.bad_selection_index,
            cls.snap_a,
            lambda m: m["workspace_repositories"].__setitem__(
                "selection",
                {
                    "schema_version": 1,
                    "kind": "wrong-kind",
                    "mode": "explicit_mounts",
                    "selected_mounts": ["mount-one"],
                    "captured_files": 1,
                },
            ),
        )
        # Real loadable intermediate/partial captured shapes: production
        # normalized_source_revision clones header-valid v1 objects verbatim.
        cls.intermediate_capture_index = root / "ws-intermediate-capture"
        copy_index_tree(cls.ws_a_copy, cls.intermediate_capture_index)

        def _make_intermediate_capture(m: dict) -> None:
            top = m["source_revision"]
            partial_capture = {
                key: top["capture"][key]
                for key in (
                    "captured_files",
                    "matched_head_blobs",
                    "modified_in_index_count",
                    "head_before",
                    "head_after",
                )
            }
            partial_capture["future_capture_field"] = {"kept": True}
            new_top = {
                key: top[key]
                for key in (
                    "schema_version",
                    "kind",
                    "status",
                    "commit",
                    "observed_head",
                    "dirty",
                    "reason",
                )
            }
            new_top["capture"] = partial_capture
            new_top["future_revision_field"] = {"kept": True}
            m["source_revision"] = new_top
            for entry in m["workspace_repositories"]["repositories"]:
                if entry.get("mount") == "mount-one":
                    # Header-only captured revision (all optional fields absent).
                    entry["source_revision"] = {
                        "schema_version": 1,
                        "kind": "git",
                        "status": "clean",
                    }
                    return
            raise AssertionError("mount-one missing")

        cls._edit_manifest(
            cls.intermediate_capture_index,
            cls.snap_a,
            _make_intermediate_capture,
        )
        cls.loader_reject_index = root / "ws-loader-reject"
        copy_index_tree(cls.ws_a_copy, cls.loader_reject_index)
        cls._edit_manifest(
            cls.loader_reject_index,
            cls.snap_a,
            lambda m: m.__setitem__("format", 21),
        )

        # Plain clean Git root and dirty Git root.
        init_git_repo(cls.plain_repo)
        cls.plain_commit = cls._init_mount(
            cls.plain_repo, "main", "int plain(void) { return 1; }\n"
        )
        cls.snap_clean = build_xref_index(cls.plain_repo, cls.plain_clean_index)
        cls.manifest_clean = workspace_manifest(cls.plain_clean_index, cls.snap_clean)
        assert cls.manifest_clean["source_revision"]["status"] == "clean"
        assert cls.manifest_clean["source_revision"]["commit"] == cls.plain_commit
        assert cls.manifest_clean["source_revision"]["observed_head"] == cls.plain_commit
        assert cls.manifest_clean["source_revision"]["dirty"] is False
        write_repo_file(
            cls.plain_repo, "src/same.c", "int plain(void) { return 99; }\n"
        )
        time.sleep(0.02)
        cls.snap_dirty = build_xref_index(cls.plain_repo, cls.plain_dirty_index)
        cls.manifest_dirty = workspace_manifest(cls.plain_dirty_index, cls.snap_dirty)
        assert cls.manifest_dirty["source_revision"]["status"] == "dirty"
        assert cls.manifest_dirty["source_revision"]["commit"] is None
        assert cls.manifest_dirty["source_revision"]["observed_head"] == cls.plain_commit
        assert cls.manifest_dirty["source_revision"]["dirty"] is True

        # Non-Git directory root.
        write_repo_file(cls.plain_dir, "readme.txt", "plain directory file\n")
        cls.snap_nongit = build_xref_index(cls.plain_dir, cls.non_git_index)
        cls.manifest_nongit = workspace_manifest(cls.non_git_index, cls.snap_nongit)
        assert cls.manifest_nongit["source_revision"]["kind"] == "directory"
        assert cls.manifest_nongit["source_revision"]["status"] == "unknown"
        assert cls.manifest_nongit["source_revision"]["commit"] is None

        # Real capture-time worktree status growth/reduction (before -> after
        # observe) using an exact deterministic Git wrapper: growth produces
        # before=[] after=[late.c] => sample=[], count=1, truncated=true;
        # reduction produces before=[early.c] after=[] => sample len=1,
        # count=1, truncated=false.
        wrapper_dir = cls._compile_git_wrapper(root)
        cls.capture_grow_repo = root / "capture-grow"
        cls.capture_grow_index = root / "capture-grow-index"
        cls.capture_grow_commit = cls._init_mount(
            cls.capture_grow_repo, "main", "int grow(void) { return 1; }\n"
        )
        cls.snap_capture_grow = cls._build_with_status_change(
            wrapper_dir,
            cls.capture_grow_repo,
            cls.capture_grow_index,
            root / "capture-grow.state",
            "grow",
        )
        grow_source = workspace_manifest(
            cls.capture_grow_index, cls.snap_capture_grow
        )["source_revision"]
        assert grow_source["status"] == "unknown", grow_source
        assert grow_source["commit"] is None, grow_source
        assert grow_source["observed_head"] == cls.capture_grow_commit, grow_source
        assert grow_source["capture"]["worktree_changed_during_capture"] is True
        assert grow_source["capture"]["worktree_dirty_count"] == 1
        assert grow_source["capture"]["worktree_dirty_sample"] == []
        assert grow_source["capture"]["worktree_dirty_sample_truncated"] is True

        cls.capture_reduce_repo = root / "capture-reduce"
        cls.capture_reduce_index = root / "capture-reduce-index"
        cls.capture_reduce_commit = cls._init_mount(
            cls.capture_reduce_repo, "main", "int reduce(void) { return 1; }\n"
        )
        write_repo_file(
            cls.capture_reduce_repo, "early.c", "int early(void) { return 2; }\n"
        )
        cls.snap_capture_reduce = cls._build_with_status_change(
            wrapper_dir,
            cls.capture_reduce_repo,
            cls.capture_reduce_index,
            root / "capture-reduce.state",
            "reduce",
        )
        reduce_source = workspace_manifest(
            cls.capture_reduce_index, cls.snap_capture_reduce
        )["source_revision"]
        assert reduce_source["status"] == "unknown", reduce_source
        assert reduce_source["commit"] is None, reduce_source
        assert reduce_source["observed_head"] == cls.capture_reduce_commit, reduce_source
        assert reduce_source["capture"]["worktree_changed_during_capture"] is True
        assert reduce_source["capture"]["worktree_dirty_count"] == 1
        assert len(reduce_source["capture"]["worktree_dirty_sample"]) == 1
        assert reduce_source["capture"]["worktree_dirty_sample_truncated"] is False

    @classmethod
    def tearDownClass(cls) -> None:
        if hasattr(cls, "tmp"):
            cls.tmp.cleanup()

    def assert_workspace_response(
        self,
        data: object,
        *,
        expected: dict,
        expected_captured_files: int,
    ) -> dict:
        self.assertIsInstance(data, dict)
        validate("workspace", data)
        check_workspace_data_semantics(
            data,
            expected=expected,
            expected_captured_files=expected_captured_files,
        )
        return data

    def test_workspace_real_tcp_git_manifests_pins_head_and_provenance_oracle(
        self,
    ) -> None:
        with XrefServe(
            self.ws_index, self.ws_repo, ("--snapshot", self.snap_a)
        ) as server_a:
            expected_a, gen_a, captured_a = self._expected(
                server_a, self.ws_index, self.snap_a
            )
            self.assertEqual(gen_a, self.snap_a)
            status, _headers, _body, no_pin = self.workspace_get(server_a.port)
            self.assertEqual(status, 200, no_pin)
            payload_a = self.assert_workspace_response(
                no_pin, expected=expected_a, expected_captured_files=captured_a
            )
            status, _headers, _body, pinned = self.workspace_get(
                server_a.port, self.snap_a, include_snapshot=True
            )
            self.assertEqual(status, 200, pinned)
            self.assertEqual(pinned, payload_a)
            # Repositories oracle: same project name at two distinct mounts,
            # actual commits from raw Git, override declaration separate,
            # non-Git/full-capture and missing/minimal-capture legal shapes.
            repos = {repo["mount"]: repo for repo in payload_a["repositories"]}
            self.assertEqual(repos["mount-one"]["name"], "shared/project")
            self.assertEqual(repos["mount-two"]["name"], "shared/project")
            self.assertNotEqual(
                repos["mount-one"]["revision"], repos["mount-two"]["revision"]
            )
            self.assertEqual(repos["mount-one"]["revision"], self.commit_m1)
            self.assertEqual(repos["mount-two"]["revision"], self.commit_m2)
            self.assertEqual(repos["mount-three"]["revision"], self.commit_m3)
            self.assertEqual(
                repos["mount-three"]["revision_override"]["declared_revision"],
                "local/override-one",
            )
            self.assertNotEqual(
                repos["mount-three"]["revision"],
                repos["mount-three"]["revision_override"]["declared_revision"],
            )
            self.assertEqual(
                repos["vendor/non-git"]["source_revision"]["kind"], "directory"
            )
            self.assertEqual(repos["missing-mount"]["files"], 0)
            self.assertEqual(
                set(repos["missing-mount"]["source_revision"]["capture"]),
                {"captured_files", "source_fingerprint"},
            )
            self.assertEqual(payload_a["source_revision"]["kind"], "directory")
            self.assertEqual(payload_a["source_revision"]["status"], "unknown")
            self.assertEqual(payload_a["selection"], None)
            payload_text = json.dumps(payload_a, ensure_ascii=False)
            for forbidden in (
                "declared/one",
                "declared/two",
                "declared/three",
                str(self.root),
            ):
                self.assertNotIn(forbidden, payload_text)
            # File counts agree with independent SQLite file counts per mount.
            for mount, repo in repos.items():
                if mount == "missing-mount":
                    continue
                con = sqlite3.connect(
                    f"file:{self.ws_index / 'generations' / self.snap_a / 'index.sqlite'}?mode=ro",
                    uri=True,
                )
                try:
                    count = con.execute(
                        "SELECT COUNT(*) FROM files WHERE path LIKE ?",
                        (mount + "/%",),
                    ).fetchone()[0]
                finally:
                    con.close()
                self.assertEqual(repo["files"], count, mount)
            # Pin handling is byte-literal and errors stay typed/no paths.
            for raw_pin in ("", "   ", self.snap_c, " " + self.snap_a + " "):
                status, _headers, _body, err = self.workspace_get(
                    server_a.port, raw_pin, include_snapshot=True
                )
                self.assertEqual(status, 409, (raw_pin, err))
                validate("error", err)
                self.assertEqual(err["code"], "snapshot_mismatch")
                self.assertFalse(err["retryable"])
                self.assertNotIn("data", err)
                self.assertNotIn(str(self.root), json.dumps(err, ensure_ascii=False))
            # GET-only route default HEAD: GET status/headers with empty body.
            status, get_headers, get_body, _ = self.workspace_get(server_a.port)
            self.assertEqual(status, 200)
            head_status, head_headers, head_body = http_raw(
                server_a.port, "HEAD", "/api/v1/workspace"
            )
            self.assertEqual(head_status, 200, head_headers)
            self.assertEqual(head_body, b"")
            self.assertEqual(
                head_headers.get("content-type"), get_headers.get("content-type")
            )
            self.assertEqual(head_headers.get("content-length"), str(len(get_body)))
            head_status, head_headers, head_body = http_raw(
                server_a.port,
                "HEAD",
                "/api/v1/workspace?snapshot_id=" + query_encode(self.snap_c),
            )
            self.assertEqual(head_status, 409, head_headers)
            self.assertEqual(head_body, b"")

        with XrefServe(
            self.ws_index, self.ws_repo, ("--snapshot", self.snap_b)
        ) as server_b:
            expected_b, _gen_b, captured_b = self._expected(
                server_b, self.ws_index, self.snap_b
            )
            status, _headers, _body, payload_b_raw = self.workspace_get(server_b.port)
            self.assertEqual(status, 200, payload_b_raw)
            payload_b = self.assert_workspace_response(
                payload_b_raw, expected=expected_b, expected_captured_files=captured_b
            )
            repos_b = {repo["mount"]: repo for repo in payload_b["repositories"]}
            self.assertEqual(
                repos_b["mount-one"]["revision_status"], "clean"
            )
            self.assertEqual(
                repos_b["mount-one"]["revision"], self.commit_m1_b
            )
            self.assertEqual(
                repos_b["mount-two"]["revision_status"], "dirty"
            )
            self.assertEqual(repos_b["mount-two"]["revision"], "unknown")
            self.assertIsNone(repos_b["mount-two"]["source_revision"]["commit"])
            self.assertEqual(
                repos_b["mount-two"]["observed_head"], self.commit_m2
            )
            self.assertEqual(
                repos_b["mount-three"]["revision_override"]["declared_revision"],
                "local/override-two",
            )

        with XrefServe(self.ws_index, self.ws_repo) as server_c:
            expected_c, gen_c, captured_c = self._expected(
                server_c, self.ws_index
            )
            self.assertEqual(gen_c, self.snap_c)
            status, _headers, _body, payload_c_raw = self.workspace_get(server_c.port)
            self.assertEqual(status, 200, payload_c_raw)
            payload_c = self.assert_workspace_response(
                payload_c_raw, expected=expected_c, expected_captured_files=captured_c
            )
            repos_c = {repo["mount"]: repo for repo in payload_c["repositories"]}
            self.assertEqual(repos_c["mount-two"]["revision"], self.commit_m2_b)
            self.assertEqual(
                repos_c["mount-three"]["revision_override"]["declared_revision"],
                "local/override-three",
            )
            # Live HEAD moved to D and mount-two worktree is dirty after C;
            # fixed C still reports captured C HEAD/clean state.
            self.assertEqual(
                repos_c["mount-one"]["revision"], self.commit_m1_b
            )
            self.assertNotEqual(repos_c["mount-one"]["revision"], self.live_d)
            self.assertEqual(repos_c["mount-two"]["revision_status"], "clean")

        with XrefServe(self.ws_subset_index, self.ws_repo) as server_subset:
            expected_subset, gen_subset, captured_subset = self._expected(
                server_subset, self.ws_subset_index
            )
            self.assertEqual(gen_subset, self.snap_subset)
            status, _headers, _body, payload_subset_raw = self.workspace_get(
                server_subset.port
            )
            self.assertEqual(status, 200, payload_subset_raw)
            payload_subset = self.assert_workspace_response(
                payload_subset_raw,
                expected=expected_subset,
                expected_captured_files=captured_subset,
            )
            self.assertEqual(
                payload_subset["selection"],
                {
                    "schema_version": 1,
                    "kind": "openxref-manifest-mount-subset",
                    "mode": "explicit_mounts",
                    "selected_mounts": ["mount-one"],
                    "captured_files": 1,
                },
            )
            self.assertEqual(
                [repo["mount"] for repo in payload_subset["repositories"]],
                ["mount-one"],
            )

        with XrefServe(self.plain_clean_index, self.plain_repo) as server_clean:
            expected_clean, _, captured_clean = self._expected(
                server_clean, self.plain_clean_index
            )
            status, _headers, _body, clean_raw = self.workspace_get(
                server_clean.port
            )
            self.assertEqual(status, 200, clean_raw)
            clean_payload = self.assert_workspace_response(
                clean_raw,
                expected=expected_clean,
                expected_captured_files=captured_clean,
            )
            top = clean_payload["source_revision"]
            self.assertEqual(top["kind"], "git")
            self.assertEqual(top["status"], "clean")
            self.assertEqual(top["commit"], self.plain_commit)
            self.assertEqual(top["observed_head"], self.plain_commit)
            self.assertIs(top["dirty"], False)

        with XrefServe(self.plain_dirty_index, self.plain_repo) as server_dirty:
            expected_dirty, _, captured_dirty = self._expected(
                server_dirty, self.plain_dirty_index
            )
            status, _headers, _body, dirty_raw = self.workspace_get(
                server_dirty.port
            )
            self.assertEqual(status, 200, dirty_raw)
            dirty_payload = self.assert_workspace_response(
                dirty_raw,
                expected=expected_dirty,
                expected_captured_files=captured_dirty,
            )
            top = dirty_payload["source_revision"]
            self.assertEqual(top["kind"], "git")
            self.assertEqual(top["status"], "dirty")
            self.assertIsNone(top["commit"])
            self.assertEqual(top["observed_head"], self.plain_commit)
            self.assertIs(top["dirty"], True)

        with XrefServe(self.non_git_index, self.plain_dir) as server_nongit:
            expected_nongit, _, captured_nongit = self._expected(
                server_nongit, self.non_git_index
            )
            status, _headers, _body, nongit_raw = self.workspace_get(
                server_nongit.port
            )
            self.assertEqual(status, 200, nongit_raw)
            nongit_payload = self.assert_workspace_response(
                nongit_raw,
                expected=expected_nongit,
                expected_captured_files=captured_nongit,
            )
            self.assertEqual(
                nongit_payload["source_revision"]["kind"], "directory"
            )
            self.assertEqual(
                nongit_payload["source_revision"]["status"], "unknown"
            )

    def test_workspace_legacy_unsupported_malformed_and_loader_rejection(
        self,
    ) -> None:
        def fetch_expected(index: Path, repo: Path):
            with XrefServe(index, repo) as server:
                expected, _generation, captured = self._expected(server, index)
                status, _headers, _body, payload = self.workspace_get(server.port)
                self.assertEqual(status, 200, payload)
                payload = self.assert_workspace_response(
                    payload, expected=expected, expected_captured_files=captured
                )
                return payload

        legacy = fetch_expected(self.legacy_index, self.ws_repo)
        self.assertEqual(legacy["selection"], None)
        self.assertEqual(legacy["source_revision"]["kind"], "unknown")
        self.assertEqual(legacy["source_revision"]["status"], "unknown")
        self.assertIn("legacy generation manifest", legacy["source_revision"]["reason"])
        self.assertEqual(
            [repo["name"] for repo in legacy["repositories"]],
            ["shared/project", "unique/project", "vendor/project"],
        )
        for repo in legacy["repositories"]:
            self.assertIsNone(repo["mount"])
            self.assertEqual(repo["revision"], "unknown")
            self.assertEqual(repo["revision_status"], "unknown")
            self.assertIsNone(repo["observed_head"])
            self.assertIsNone(repo["dirty"])
            self.assertIsNone(repo["revision_override"])
            self.assertEqual(repo["source_revision"]["kind"], "unknown")
            self.assertNotIn("capture", repo["source_revision"])

        unsupported = fetch_expected(self.unsupported_index, self.ws_repo)
        self.assertEqual(unsupported["selection"], None)
        self.assertEqual(unsupported["source_revision"]["kind"], "unknown")
        self.assertIn(
            "unsupported source_revision block", unsupported["source_revision"]["reason"]
        )
        self.assertNotIn("capture", unsupported["source_revision"])
        self.assertIn(
            "unsupported workspace_repositories block",
            unsupported["repositories"][0]["reason"],
        )
        self.assertNotIn("malformed", json.dumps(unsupported))

        malformed_entry = fetch_expected(self.malformed_entry_index, self.ws_repo)
        self.assertEqual(malformed_entry["selection"], None)
        self.assertEqual(
            malformed_entry["source_revision"]["kind"], "directory"
        )
        self.assertIn(
            "malformed workspace_repositories entry",
            malformed_entry["repositories"][0]["reason"],
        )
        self.assertTrue(all(repo["mount"] is None for repo in malformed_entry["repositories"]))

        bad_override = fetch_expected(self.bad_override_index, self.ws_repo)
        self.assertIn(
            "unsupported workspace_repositories revision_override block",
            bad_override["repositories"][0]["reason"],
        )
        self.assertTrue(all(repo["mount"] is None for repo in bad_override["repositories"]))

        missing_repo_source = fetch_expected(
            self.missing_repo_source_index, self.ws_repo
        )
        repos_by_mount = {
            repo["mount"]: repo for repo in missing_repo_source["repositories"]
        }
        self.assertEqual(repos_by_mount["missing-mount"]["revision_status"], "unknown")
        self.assertEqual(repos_by_mount["mount-one"]["revision_status"], "unknown")
        self.assertEqual(
            repos_by_mount["mount-one"]["reason"],
            "repository source_revision block is missing",
        )
        self.assertEqual(
            repos_by_mount["mount-one"]["source_revision"]["kind"], "unknown"
        )
        self.assertNotIn("capture", repos_by_mount["mount-one"]["source_revision"])
        self.assertEqual(
            repos_by_mount["mount-two"]["source_revision"]["commit"], self.commit_m2
        )
        self.assertEqual(
            repos_by_mount["mount-three"]["revision_override"]["declared_revision"],
            "local/override-one",
        )

        bad_selection = fetch_expected(self.bad_selection_index, self.ws_repo)
        self.assertIsNone(bad_selection["selection"])
        self.assertEqual(
            {repo["mount"] for repo in bad_selection["repositories"]},
            {"mount-one", "mount-two", "mount-three", "vendor/non-git", "missing-mount"},
        )
        self.assertEqual(bad_selection["source_revision"]["kind"], "directory")

        # #192: loadable partial/header-only/extra source_revision metadata is
        # fail-closed normalized: top-level and that repository become the
        # exact 7-field unknown fallback, extra/future fields are dropped, and
        # unrelated repositories stay intact. The partial clean declaration
        # never appears as trusted clean/commit.
        intermediate = fetch_expected(
            self.intermediate_capture_index, self.ws_repo
        )
        self.assertNotIn("future_revision_field", json.dumps(intermediate))
        self.assertNotIn("future_capture_field", json.dumps(intermediate))
        self.assertEqual(
            set(intermediate["source_revision"]),
            WORKSPACE_UNKNOWN_SOURCE_KEYS,
        )
        self.assertEqual(intermediate["source_revision"]["kind"], "unknown")
        self.assertEqual(intermediate["source_revision"]["status"], "unknown")
        self.assertIn(
            "unsupported source_revision block",
            intermediate["source_revision"]["reason"],
        )
        intermediate_repos = {
            repo["mount"]: repo for repo in intermediate["repositories"]
        }
        mount_one_source = intermediate_repos["mount-one"]["source_revision"]
        self.assertEqual(set(mount_one_source), WORKSPACE_UNKNOWN_SOURCE_KEYS)
        self.assertEqual(mount_one_source["kind"], "unknown")
        self.assertEqual(mount_one_source["status"], "unknown")
        self.assertEqual(
            mount_one_source["reason"],
            "repository source_revision block is unsupported",
        )
        self.assertEqual(
            intermediate_repos["mount-one"]["reason"],
            "repository source_revision block is unsupported",
        )
        self.assertEqual(
            intermediate_repos["mount-one"]["revision_status"], "unknown"
        )
        self.assertEqual(intermediate_repos["mount-one"]["revision"], "unknown")
        self.assertIsNone(intermediate_repos["mount-one"]["observed_head"])
        self.assertIsNone(intermediate_repos["mount-one"]["dirty"])
        self.assertEqual(
            intermediate_repos["mount-one"]["name"], "shared/project"
        )
        self.assertEqual(intermediate_repos["mount-one"]["mount"], "mount-one")
        self.assertEqual(intermediate_repos["mount-one"]["files"], 1)
        self.assertEqual(
            intermediate_repos["mount-two"]["revision"], self.commit_m2
        )
        self.assertEqual(
            intermediate_repos["mount-three"]["revision"], self.commit_m3
        )
        self.assertEqual(
            intermediate_repos["mount-three"]["revision_override"][
                "declared_revision"
            ],
            "local/override-one",
        )

        # Real capture-time worktree status growth/reduction (before -> after)
        # controls: sample comes from before, count=max(before,after), so
        # growth can produce truncated=true with an empty/short sample.
        grow_payload = fetch_expected(
            self.capture_grow_index, self.capture_grow_repo
        )
        grow_source = grow_payload["source_revision"]
        self.assertEqual(grow_source["kind"], "git")
        self.assertEqual(grow_source["status"], "unknown")
        self.assertIsNone(grow_source["commit"])
        self.assertEqual(grow_source["observed_head"], self.capture_grow_commit)
        self.assertIsNone(grow_source["dirty"])
        self.assertIs(
            grow_source["capture"]["worktree_changed_during_capture"], True
        )
        self.assertEqual(grow_source["capture"]["worktree_dirty_count"], 1)
        self.assertEqual(grow_source["capture"]["worktree_dirty_sample"], [])
        self.assertIs(
            grow_source["capture"]["worktree_dirty_sample_truncated"], True
        )
        reduce_payload = fetch_expected(
            self.capture_reduce_index, self.capture_reduce_repo
        )
        reduce_source = reduce_payload["source_revision"]
        self.assertEqual(reduce_source["kind"], "git")
        self.assertEqual(reduce_source["status"], "unknown")
        self.assertIsNone(reduce_source["commit"])
        self.assertEqual(reduce_source["observed_head"], self.capture_reduce_commit)
        self.assertIsNone(reduce_source["dirty"])
        self.assertIs(
            reduce_source["capture"]["worktree_changed_during_capture"], True
        )
        self.assertEqual(reduce_source["capture"]["worktree_dirty_count"], 1)
        self.assertEqual(len(reduce_source["capture"]["worktree_dirty_sample"]), 1)
        self.assertIs(
            reduce_source["capture"]["worktree_dirty_sample_truncated"], False
        )
        self.assertEqual(
            reduce_source["capture"]["untracked_in_index_count"], 1
        )
        self.assertEqual(
            reduce_source["capture"]["untracked_in_index"], ["early.c"]
        )

        # Real CLI loader precondition rejection (incompatible format) is
        # distinct from loadable metadata degradation above.
        loader = subprocess.run(
            [
                str(BINARY),
                "serve",
                "-i",
                str(self.loader_reject_index),
                "-r",
                str(self.ws_repo),
                "-p",
                str(free_port()),
                "--bind",
                "127.0.0.1",
            ],
            capture_output=True,
            text=True,
            timeout=20,
        )
        loader_output = (loader.stdout or "") + (loader.stderr or "")
        self.assertNotEqual(loader.returncode, 0, loader_output)
        self.assertIn("incompatible index format 21 (expected 22)", loader_output)

    def test_workspace_192_malformed_metadata_fails_closed_over_real_http(
        self,
    ) -> None:
        case_count = 0

        def fetch_case(
            label: str,
            source_index: Path,
            repo: Path,
            generation: str,
            mutate,
        ) -> dict:
            nonlocal case_count
            case_count += 1
            index = self.root / f"ws192-{case_count:02d}-{label.replace(' ', '-')}"
            copy_index_tree(source_index, index)
            self._edit_manifest(index, generation, mutate)
            with XrefServe(index, repo, ("--snapshot", generation)) as server:
                expected, gen, captured = self._expected(server, index, generation)
                self.assertEqual(gen, generation)
                status, headers, _body, payload = self.workspace_get(
                    server.port, generation, include_snapshot=True
                )
                self.assertEqual(status, 200, payload)
                payload = self.assert_workspace_response(
                    payload, expected=expected, expected_captured_files=captured
                )
                head_status, head_headers, head_body = server.raw(
                    "HEAD",
                    "/api/v1/workspace?snapshot_id=" + query_encode(generation),
                )
                self.assertEqual(head_status, 200, head_headers)
                self.assertEqual(head_body, b"")
                self.assertEqual(
                    head_headers.get("content-type"), headers.get("content-type")
                )
                return payload

        # Top-level clean captured fixtures: bad OID/fingerprint/count/extra
        # never remain a trusted clean commit; every case becomes the exact
        # 7-field unknown fallback while profiles/repositories stay intact.
        top_clean_cases = [
            (
                "top-clean-bad-oid",
                lambda m: (
                    m["source_revision"].__setitem__("commit", "deadbeef"),
                    m["source_revision"].__setitem__("observed_head", "deadbeef"),
                    m["source_revision"]["capture"].__setitem__(
                        "head_before", "deadbeef"
                    ),
                    m["source_revision"]["capture"].__setitem__(
                        "head_after", "deadbeef"
                    ),
                ),
            ),
            (
                "top-clean-bad-fingerprint",
                lambda m: m["source_revision"]["capture"].__setitem__(
                    "source_fingerprint", "not-blake3"
                ),
            ),
            (
                "top-clean-bad-count",
                lambda m: m["source_revision"]["capture"].__setitem__(
                    "captured_files", 2
                ),
            ),
            (
                "top-clean-extra-field",
                lambda m: m["source_revision"].__setitem__(
                    "future_revision_field", {"kept": True}
                ),
            ),
        ]
        for label, mutate in top_clean_cases:
            payload = fetch_case(
                label,
                self.plain_clean_index,
                self.plain_repo,
                self.snap_clean,
                mutate,
            )
            self.assertEqual(
                set(payload["source_revision"]), WORKSPACE_UNKNOWN_SOURCE_KEYS
            )
            self.assertEqual(payload["source_revision"]["kind"], "unknown")
            self.assertEqual(payload["source_revision"]["status"], "unknown")
            self.assertIn(
                "unsupported source_revision block",
                payload["source_revision"]["reason"],
            )
            self.assertNotIn("future_revision_field", json.dumps(payload))
            self.assertNotIn("deadbeef", json.dumps(payload))
            self.assertNotIn("not-blake3", json.dumps(payload))

        # Stable dirty payload (before==after worktree status) cannot have a
        # shorter worktree sample with truncated=true; production must reject
        # the inconsistent shape instead of emitting it as trusted dirty.
        dirty_stable = fetch_case(
            "top-dirty-stable-short-sample",
            self.plain_dirty_index,
            self.plain_repo,
            self.snap_dirty,
            lambda m: (
                m["source_revision"]["capture"].__setitem__(
                    "worktree_dirty_sample", []
                ),
                m["source_revision"]["capture"].__setitem__(
                    "worktree_dirty_sample_truncated", True
                ),
            ),
        )
        self.assertEqual(
            set(dirty_stable["source_revision"]),
            WORKSPACE_UNKNOWN_SOURCE_KEYS,
        )
        self.assertEqual(dirty_stable["source_revision"]["kind"], "unknown")
        self.assertEqual(dirty_stable["source_revision"]["status"], "unknown")
        self.assertIn(
            "unsupported source_revision block",
            dirty_stable["source_revision"]["reason"],
        )

        # Top-level invalid kind/status/version on the workspace fixture.
        for label, mutate, reason in (
            (
                "top-invalid-kind",
                lambda m: m["source_revision"].__setitem__(
                    "kind", "mercurial"
                ),
                "unsupported source_revision block",
            ),
            (
                "top-invalid-status",
                lambda m: m["source_revision"].__setitem__(
                    "status", "ready"
                ),
                "unsupported source_revision block",
            ),
            (
                "top-version-2",
                lambda m: m.__setitem__(
                    "source_revision",
                    {"schema_version": 2, "kind": "git", "status": "clean"},
                ),
                "unsupported source_revision block",
            ),
        ):
            payload = fetch_case(
                label, self.ws_a_copy, self.ws_repo, self.snap_a, mutate
            )
            self.assertEqual(
                set(payload["source_revision"]), WORKSPACE_UNKNOWN_SOURCE_KEYS
            )
            self.assertIn(reason, payload["source_revision"]["reason"])
            repos = {
                repo["mount"]: repo for repo in payload["repositories"]
            }
            self.assertEqual(repos["mount-one"]["revision"], self.commit_m1)
            self.assertEqual(repos["mount-two"]["revision"], self.commit_m2)
            self.assertEqual(
                repos["mount-three"]["revision_override"]["declared_revision"],
                "local/override-one",
            )

        # Per-repository malformed source_revision is independently degraded:
        # the entry, mount, files, override and unrelated repos are preserved.
        repo_cases = [
            (
                "mount-two-bad-oid",
                "mount-two",
                lambda m: _workspace_edit_repo(
                    m,
                    "mount-two",
                    lambda e: (
                        e["source_revision"].__setitem__("commit", "deadbeef"),
                        e["source_revision"].__setitem__(
                            "observed_head", "deadbeef"
                        ),
                        e["source_revision"]["capture"].__setitem__(
                            "head_before", "deadbeef"
                        ),
                        e["source_revision"]["capture"].__setitem__(
                            "head_after", "deadbeef"
                        ),
                    ),
                ),
            ),
            (
                "mount-two-bad-fingerprint",
                "mount-two",
                lambda m: _workspace_edit_repo(
                    m,
                    "mount-two",
                    lambda e: e["source_revision"]["capture"].__setitem__(
                        "source_fingerprint", "Z" * 64
                    ),
                ),
            ),
            (
                "mount-two-bad-count",
                "mount-two",
                lambda m: _workspace_edit_repo(
                    m,
                    "mount-two",
                    lambda e: e["source_revision"]["capture"].__setitem__(
                        "captured_files", 2
                    ),
                ),
            ),
            (
                "mount-two-extra-capture",
                "mount-two",
                lambda m: _workspace_edit_repo(
                    m,
                    "mount-two",
                    lambda e: e["source_revision"]["capture"].__setitem__(
                        "future_capture_field", 1
                    ),
                ),
            ),
            (
                "mount-three-extra-source",
                "mount-three",
                lambda m: _workspace_edit_repo(
                    m,
                    "mount-three",
                    lambda e: e["source_revision"].__setitem__(
                        "future_revision_field", {"kept": True}
                    ),
                ),
            ),
            (
                "mount-one-partial-clean",
                "mount-one",
                lambda m: _workspace_edit_repo(
                    m,
                    "mount-one",
                    lambda e: e.__setitem__(
                        "source_revision",
                        {"schema_version": 1, "kind": "git", "status": "clean"},
                    ),
                ),
            ),
        ]
        for label, mount, mutate in repo_cases:
            payload = fetch_case(
                label, self.ws_a_copy, self.ws_repo, self.snap_a, mutate
            )
            repos = {repo["mount"]: repo for repo in payload["repositories"]}
            bad = repos[mount]
            self.assertEqual(
                set(bad["source_revision"]), WORKSPACE_UNKNOWN_SOURCE_KEYS
            )
            self.assertEqual(
                bad["source_revision"]["reason"],
                "repository source_revision block is unsupported",
            )
            self.assertEqual(bad["revision"], "unknown")
            self.assertEqual(bad["revision_status"], "unknown")
            self.assertIsNone(bad["observed_head"])
            self.assertIsNone(bad["dirty"])
            self.assertEqual(bad["reason"], bad["source_revision"]["reason"])
            self.assertEqual(bad["files"], 1)
            if mount == "mount-three":
                self.assertEqual(
                    bad["revision_override"]["declared_revision"],
                    "local/override-one",
                )
            for other, commit in (
                ("mount-one", self.commit_m1),
                ("mount-two", self.commit_m2),
                ("mount-three", self.commit_m3),
            ):
                if other != mount:
                    self.assertEqual(repos[other]["revision"], commit)
            self.assertEqual(
                repos["missing-mount"]["source_revision"]["kind"], "unknown"
            )
            self.assertEqual(
                set(repos["missing-mount"]["source_revision"]["capture"]),
                WORKSPACE_MINIMAL_CAPTURE_KEYS,
            )
            self.assertNotIn("future_", json.dumps(payload))

        # Entry/override malformed metadata uses the existing whole-block
        # legacy fallback; valid same-name mounts and override stay in the
        # positive baseline above.
        entry_cases = [
            (
                "block-bogus-mode",
                "unsupported workspace_repositories block",
                lambda m: m["workspace_repositories"].__setitem__(
                    "mode", "bogus"
                ),
            ),
            (
                "block-missing-mode",
                "unsupported workspace_repositories block",
                lambda m: m["workspace_repositories"].pop("mode"),
            ),
            (
                "entry-files-count-mismatch",
                "malformed workspace_repositories entry",
                lambda m: _workspace_edit_repo(
                    m,
                    "mount-one",
                    lambda e: e.__setitem__("files", 2),
                ),
            ),
            (
                "entry-empty-name",
                "malformed workspace_repositories entry",
                lambda m: _workspace_edit_repo(
                    m,
                    "mount-one",
                    lambda e: e.__setitem__("name", ""),
                ),
            ),
            (
                "entry-control-name",
                "malformed workspace_repositories entry",
                lambda m: _workspace_edit_repo(
                    m,
                    "mount-one",
                    lambda e: e.__setitem__("name", "bad\u0007name"),
                ),
            ),
            (
                "entry-duplicate-mount",
                "malformed workspace_repositories entry",
                lambda m: _workspace_edit_repo(
                    m,
                    "mount-two",
                    lambda e: e.__setitem__("mount", "mount-one"),
                ),
            ),
            (
                "entry-bad-override-control",
                "unsupported workspace_repositories revision_override block",
                lambda m: _workspace_edit_repo(
                    m,
                    "mount-three",
                    lambda e: e["revision_override"].__setitem__(
                        "declared_revision", "local/\u0007override"
                    ),
                ),
            ),
            (
                "entry-bad-override-utf8-bytes",
                "unsupported workspace_repositories revision_override block",
                lambda m: _workspace_edit_repo(
                    m,
                    "mount-three",
                    lambda e: e["revision_override"].__setitem__(
                        "declared_revision", "é" * 513
                    ),
                ),
            ),
            (
                "entry-bad-override-blank",
                "unsupported workspace_repositories revision_override block",
                lambda m: _workspace_edit_repo(
                    m,
                    "mount-three",
                    lambda e: e["revision_override"].__setitem__(
                        "declared_revision", "   "
                    ),
                ),
            ),
        ]
        for label, reason, mutate in entry_cases:
            payload = fetch_case(
                label, self.ws_a_copy, self.ws_repo, self.snap_a, mutate
            )
            self.assertIsNone(payload["selection"])
            self.assertFalse(payload["repositories"] == [])
            for repo in payload["repositories"]:
                self.assertIsNone(repo["mount"])
                self.assertEqual(repo["revision"], "unknown")
                self.assertEqual(repo["revision_status"], "unknown")
                self.assertIsNone(repo["observed_head"])
                self.assertIsNone(repo["dirty"])
                self.assertIsNone(repo["revision_override"])
                self.assertIn(reason, repo["reason"])
                self.assertEqual(
                    set(repo["source_revision"]), WORKSPACE_UNKNOWN_SOURCE_KEYS
                )
                self.assertIn(reason, repo["source_revision"]["reason"])
            self.assertEqual(payload["source_revision"]["kind"], "directory")

        # Selection malformed/inconsistent metadata becomes null while the
        # normalized repositories remain authoritative; null is also the
        # normal no-selection shape.
        selection_cases = [
            (
                "selection-extra",
                lambda m: m["workspace_repositories"]["selection"].__setitem__(
                    "extra", 1
                ),
            ),
            (
                "selection-duplicate",
                lambda m: m["workspace_repositories"]["selection"].__setitem__(
                    "selected_mounts", ["mount-one", "mount-one"]
                ),
            ),
            (
                "selection-unknown-mount",
                lambda m: m["workspace_repositories"]["selection"].__setitem__(
                    "selected_mounts", ["mount-one", "mount-nine"]
                ),
            ),
            (
                "selection-count-mismatch",
                lambda m: m["workspace_repositories"]["selection"].__setitem__(
                    "captured_files", 2
                ),
            ),
            (
                "selection-missing-field",
                lambda m: m["workspace_repositories"]["selection"].pop(
                    "captured_files"
                ),
            ),
            (
                "selection-wrong-kind",
                lambda m: m["workspace_repositories"]["selection"].__setitem__(
                    "kind", "wrong"
                ),
            ),
        ]
        for label, mutate in selection_cases:
            payload = fetch_case(
                label,
                self.ws_subset_index,
                self.ws_repo,
                self.snap_subset,
                mutate,
            )
            self.assertIsNone(payload["selection"])
            repos = {repo["mount"]: repo for repo in payload["repositories"]}
            self.assertEqual(set(repos), {"mount-one"})
            self.assertEqual(repos["mount-one"]["revision"], self.commit_m1)
        payload = fetch_case(
            "selection-null-normal",
            self.ws_subset_index,
            self.ws_repo,
            self.snap_subset,
            lambda m: m["workspace_repositories"].__setitem__("selection", None),
        )
        self.assertIsNone(payload["selection"])
        self.assertEqual(
            [repo["mount"] for repo in payload["repositories"]], ["mount-one"]
        )

        # P1 coordinated count tampering (per-repo files + its source capture
        # counts + selection.captured_files) still contradicts fixed snapshot
        # actual mount/total file counts and fails closed to legacy + null,
        # never reporting inflated files/clean/selection counts.
        payload = fetch_case(
            "coordinated-count-tamper",
            self.ws_subset_index,
            self.ws_repo,
            self.snap_subset,
            lambda m: (
                _workspace_edit_repo(
                    m,
                    "mount-one",
                    lambda e: (
                        e.__setitem__("files", 2),
                        e["source_revision"]["capture"].__setitem__(
                            "captured_files", 2
                        ),
                        e["source_revision"]["capture"].__setitem__(
                            "matched_head_blobs", 2
                        ),
                    ),
                ),
                m["workspace_repositories"]["selection"].__setitem__(
                    "captured_files", 3
                ),
            ),
        )
        self.assertIsNone(payload["selection"])
        self.assertEqual(
            payload["source_revision"]["capture"]["captured_files"], 1
        )
        for repo in payload["repositories"]:
            self.assertIsNone(repo["mount"])
            self.assertEqual(repo["revision"], "unknown")
            self.assertEqual(repo["revision_status"], "unknown")
        self.assertNotIn('"revision_status": "clean"', json.dumps(payload))

        # Legal non-selection workspace with an unowned root file (loose.c)
        # remains valid: mount file counts sum below top-level captured count.
        baseline = fetch_case(
            "baseline-unowned-root-file",
            self.ws_a_copy,
            self.ws_repo,
            self.snap_a,
            lambda _m: None,
        )
        self.assertIsNone(baseline["selection"])
        self.assertEqual(
            sum(repo["files"] for repo in baseline["repositories"]), 4
        )
        self.assertEqual(
            baseline["source_revision"]["capture"]["captured_files"], 5
        )
        baseline_repos = {
            repo["mount"]: repo for repo in baseline["repositories"]
        }
        self.assertEqual(baseline_repos["mount-one"]["name"], "shared/project")
        self.assertEqual(baseline_repos["mount-two"]["name"], "shared/project")
        self.assertEqual(baseline_repos["mount-one"]["files"], 1)
        self.assertEqual(baseline_repos["mount-two"]["files"], 1)
        self.assertNotEqual(
            baseline_repos["mount-one"]["revision"],
            baseline_repos["mount-two"]["revision"],
        )

    def test_workspace_schema_mutations_semantic_oracle_and_openapi(self) -> None:
        validator = VALIDATORS["workspace"]
        with XrefServe(self.ws_index, self.ws_repo) as server_c:
            expected_base, _, captured_base = self._expected(server_c, self.ws_index)
            status, _headers, _body, base_raw = self.workspace_get(server_c.port)
            self.assertEqual(status, 200, base_raw)
            base = self.assert_workspace_response(
                base_raw, expected=expected_base, expected_captured_files=captured_base
            )
        with XrefServe(self.legacy_index, self.ws_repo) as server_legacy:
            expected_legacy, _, captured_legacy = self._expected(
                server_legacy, self.legacy_index
            )
            status, _headers, _body, legacy_raw = self.workspace_get(
                server_legacy.port
            )
            self.assertEqual(status, 200, legacy_raw)
            validator.validate(legacy_raw)
            check_workspace_data_semantics(
                legacy_raw,
                expected=expected_legacy,
                expected_captured_files=captured_legacy,
            )
        with XrefServe(self.plain_clean_index, self.plain_repo) as server_clean:
            expected_clean, _, captured_clean = self._expected(
                server_clean, self.plain_clean_index
            )
            status, _headers, _body, clean_raw = self.workspace_get(server_clean.port)
            self.assertEqual(status, 200, clean_raw)
            clean_base = self.assert_workspace_response(
                clean_raw,
                expected=expected_clean,
                expected_captured_files=captured_clean,
            )
        with XrefServe(self.ws_subset_index, self.ws_repo) as server_subset:
            expected_subset, _, captured_subset = self._expected(
                server_subset, self.ws_subset_index
            )
            status, _headers, _body, subset_raw = self.workspace_get(
                server_subset.port
            )
            self.assertEqual(status, 200, subset_raw)
            subset_base = self.assert_workspace_response(
                subset_raw,
                expected=expected_subset,
                expected_captured_files=captured_subset,
            )
        with XrefServe(self.plain_dirty_index, self.plain_repo) as server_dirty:
            expected_dirty, _, captured_dirty = self._expected(
                server_dirty, self.plain_dirty_index
            )
            status, _headers, _body, dirty_raw = self.workspace_get(
                server_dirty.port
            )
            self.assertEqual(status, 200, dirty_raw)
            dirty_base = self.assert_workspace_response(
                dirty_raw,
                expected=expected_dirty,
                expected_captured_files=captured_dirty,
            )

        def expect_invalid(label: str, payload: object) -> None:
            with self.assertRaises(ValidationError, msg=label):
                validator.validate(payload)

        def expect_rejected(
            label: str,
            payload: object,
            *,
            expected: dict,
            captured: int,
        ) -> None:
            try:
                validator.validate(payload)
            except ValidationError:
                return
            with self.assertRaises(AssertionError, msg=label):
                check_workspace_data_semantics(
                    payload,
                    expected=expected,
                    expected_captured_files=captured,
                )

        # Top-level closed required/type/extra mutations.
        for field in list(base):
            bad = copy.deepcopy(base)
            bad.pop(field)
            expect_invalid(f"workspace missing {field}", bad)
        for extra in ("extra", "error", "data"):
            bad = copy.deepcopy(base)
            bad[extra] = None
            expect_invalid(f"workspace extra {extra}", bad)
        for field, value in (
            ("snapshot_id", ""),
            ("snapshot_id", 1),
            ("generation", ""),
            ("generation", 1),
            ("repositories", {}),
            ("selection", []),
            ("source_revision", []),
            ("runtime_build", []),
        ):
            bad = copy.deepcopy(base)
            bad[field] = value
            expect_invalid(f"workspace {field}={value!r}", bad)

        # Source revision variants and static coupling.
        clean_top = clean_base["source_revision"]
        for label, mutate in (
            ("clean missing commit", lambda s: s.pop("commit")),
            ("clean missing capture", lambda s: s.pop("capture")),
            ("clean minimal capture", lambda s: s.__setitem__("capture", {"captured_files": 1, "source_fingerprint": "0" * 64})),
            ("clean commit null", lambda s: s.__setitem__("commit", None)),
            ("clean observed null", lambda s: s.__setitem__("observed_head", None)),
            ("clean dirty true", lambda s: s.__setitem__("dirty", True)),
            ("clean short commit", lambda s: s.__setitem__("commit", "deadbeef")),
            ("clean nonhex commit", lambda s: s.__setitem__("commit", "z" * 40)),
            ("clean status dirty", lambda s: s.__setitem__("status", "dirty")),
            ("clean extra field", lambda s: s.__setitem__("extra", 1)),
            ("clean kind directory", lambda s: s.__setitem__("kind", "directory")),
            ("clean reason empty", lambda s: s.__setitem__("reason", "")),
        ):
            bad = copy.deepcopy(clean_base)
            mutate(bad["source_revision"])
            expect_rejected(
                f"source {label}",
                bad,
                expected=expected_clean,
                captured=captured_clean,
            )
        for label, mutate in (
            ("capture missing field", lambda c: c.pop("matched_head_blobs")),
            ("capture extra field", lambda c: c.__setitem__("extra", 1)),
            ("capture sample too long", lambda c: c.__setitem__("modified_in_index", [f"p{i}" for i in range(51)])),
            ("capture fingerprint bad", lambda c: c.__setitem__("source_fingerprint", "xyz")),
            ("capture negative count", lambda c: c.__setitem__("captured_files", -1)),
            ("capture head short", lambda c: c.__setitem__("head_before", "deadbeef")),
            ("capture bool count", lambda c: c.__setitem__("matched_head_blobs", True)),
        ):
            bad = copy.deepcopy(clean_base)
            mutate(bad["source_revision"]["capture"])
            expect_rejected(
                f"capture {label}",
                bad,
                expected=expected_clean,
                captured=captured_clean,
            )
        minimal_repo_index = next(
            i
            for i, repo in enumerate(base["repositories"])
            if repo["mount"] == "missing-mount"
        )
        for label, mutate in (
            ("minimal missing captured_files", lambda c: c.pop("captured_files")),
            ("minimal extra field", lambda c: c.__setitem__("extra", 1)),
            ("minimal fingerprint bad", lambda c: c.__setitem__("source_fingerprint", "abc")),
            ("minimal status clean", lambda s: (s.__setitem__("status", "clean"), s["capture"].__setitem__("extra", 1))),
        ):
            bad = copy.deepcopy(base)
            if label == "minimal status clean":
                mutate(bad["repositories"][minimal_repo_index]["source_revision"])
            else:
                mutate(bad["repositories"][minimal_repo_index]["source_revision"]["capture"])
            expect_rejected(
                f"source {label}",
                bad,
                expected=expected_base,
                captured=captured_base,
            )
        unknown_source = legacy_raw["source_revision"]
        self.assertNotIn("capture", unknown_source)
        for label, mutate in (
            ("unknown extra capture", lambda s: s.__setitem__("capture", {"captured_files": 0})),
            ("unknown subject kind git", lambda s: s.__setitem__("kind", "git")),
            ("unknown dirty false", lambda s: s.__setitem__("dirty", False)),
            ("unknown observed head", lambda s: s.__setitem__("observed_head", "0" * 40)),
            ("unknown reason empty", lambda s: s.__setitem__("reason", "")),
        ):
            bad = copy.deepcopy(legacy_raw)
            mutate(bad["source_revision"])
            expect_rejected(
                f"source {label}",
                bad,
                expected=expected_legacy,
                captured=captured_legacy,
            )

        # Repository fields and clean/dirty/unknown coupling.
        base_clean_repo_index = next(
            i
            for i, repo in enumerate(base["repositories"])
            if repo["mount"] == "mount-one"
        )
        # #190 post-#192 strict schema: header-only/partial/extra captured
        # shapes are no longer accepted as legal contract (production also
        # normalizes them to the exact 7-field unknown fallback). Directory
        # clean-zero coupling is static too; dynamic count/equality controls
        # below remain helper/oracle responsibilities.
        partial_capture_source = copy.deepcopy(clean_base["source_revision"])
        partial_capture_source["capture"].pop("matched_head_blobs")
        extra_capture_source = copy.deepcopy(clean_base["source_revision"])
        extra_capture_source["capture"]["future_capture_field"] = 1
        extra_source_field = copy.deepcopy(clean_base["source_revision"])
        extra_source_field["future_revision_field"] = {"kept": True}
        for label, source_value in (
            (
                "header-only clean",
                {"schema_version": 1, "kind": "git", "status": "clean"},
            ),
            ("partial full capture", partial_capture_source),
            ("extra capture field", extra_capture_source),
            ("extra source field", extra_source_field),
        ):
            bad = copy.deepcopy(clean_base)
            bad["source_revision"] = copy.deepcopy(source_value)
            expect_invalid(f"strict top source {label}", bad)
            bad = copy.deepcopy(base)
            bad["repositories"][base_clean_repo_index][
                "source_revision"
            ] = copy.deepcopy(source_value)
            expect_invalid(f"strict repo source {label}", bad)
        bad = copy.deepcopy(base)
        bad["source_revision"]["capture"]["modified_in_index_truncated"] = True
        expect_invalid("strict directory truncation flag", bad)
        bad = copy.deepcopy(base)
        bad["source_revision"]["capture"]["head_changed_during_capture"] = True
        expect_invalid("strict directory head-change flag", bad)
        repo_base = copy.deepcopy(base["repositories"][base_clean_repo_index])
        for field in list(repo_base):
            bad = copy.deepcopy(base)
            bad["repositories"][base_clean_repo_index].pop(field)
            expect_invalid(f"repo missing {field}", bad)
        bad = copy.deepcopy(base)
        bad["repositories"][base_clean_repo_index]["extra"] = 1
        expect_invalid("repo extra", bad)
        for field, value in (
            ("name", ""),
            ("name", 1),
            ("mount", ""),
            ("mount", 1),
            ("files", -1),
            ("files", 1.5),
            ("files", "1"),
            ("files", True),
        ):
            bad = copy.deepcopy(base)
            bad["repositories"][base_clean_repo_index][field] = value
            expect_invalid(f"repo {field}={value!r}", bad)
        for label, mutate in (
            ("clean repo revision unknown", lambda r: r.__setitem__("revision", "unknown")),
            ("clean repo revision short", lambda r: r.__setitem__("revision", "deadbeef")),
            ("clean repo observed null", lambda r: r.__setitem__("observed_head", None)),
            ("clean repo dirty true", lambda r: r.__setitem__("dirty", True)),
            ("clean repo status dirty", lambda r: r.__setitem__("revision_status", "dirty")),
            ("clean repo source dirty", lambda r: r["source_revision"].__setitem__("status", "dirty")),
            ("clean repo source commit null", lambda r: r["source_revision"].__setitem__("commit", None)),
            ("clean repo source kind directory", lambda r: r["source_revision"].__setitem__("kind", "directory")),
            ("dirty repo revision commit", lambda r: (r.__setitem__("revision_status", "dirty"), r.__setitem__("revision", "0" * 40))),
            ("dirty repo observed null", lambda r: (r.__setitem__("revision_status", "dirty"), r.__setitem__("observed_head", None))),
            ("dirty repo dirty false", lambda r: (r.__setitem__("revision_status", "dirty"), r.__setitem__("dirty", False))),
            ("dirty repo source commit nonnull", lambda r: (r.__setitem__("revision_status", "dirty"), r["source_revision"].__setitem__("status", "dirty"), r["source_revision"].__setitem__("commit", "0" * 40))),
            ("unknown repo revision commit", lambda r: (r.__setitem__("revision_status", "unknown"), r.__setitem__("revision", "0" * 40))),
            ("unknown repo dirty false", lambda r: (r.__setitem__("revision_status", "unknown"), r.__setitem__("dirty", False))),
            ("unknown repo status clean", lambda r: r.__setitem__("revision_status", "unknown")),
        ):
            bad = copy.deepcopy(base)
            mutate(bad["repositories"][base_clean_repo_index])
            expect_rejected(
                f"repo {label}",
                bad,
                expected=expected_base,
                captured=captured_base,
            )
        for label, override in (
            ("override empty declared", {"source": "local_manifest", "form": "extend_project", "declared_revision": ""}),
            ("override wrong source", {"source": "main_manifest", "form": "extend_project", "declared_revision": "x"}),
            ("override wrong form", {"source": "local_manifest", "form": "remove_project", "declared_revision": "x"}),
            ("override extra field", {"source": "local_manifest", "form": "extend_project", "declared_revision": "x", "extra": 1}),
            ("override declared nonstring", {"source": "local_manifest", "form": "extend_project", "declared_revision": 1}),
            ("override declared too long", {"source": "local_manifest", "form": "extend_project", "declared_revision": "x" * 1025}),
        ):
            bad = copy.deepcopy(base)
            bad["repositories"][base_clean_repo_index]["revision_override"] = override
            expect_invalid(f"repo {label}", bad)
        # Schema maxLength counts code points and cannot express UTF-8 bytes,
        # blank-only or Cc controls; the semantic helper must reject those
        # schema-valid override declarations without needing an expected copy.
        for label, override in (
            ("override declared blank", {"source": "local_manifest", "form": "extend_project", "declared_revision": "   "}),
            ("override declared control", {"source": "local_manifest", "form": "extend_project", "declared_revision": "local/\u0007rev"}),
            ("override declared utf8 bytes", {"source": "local_manifest", "form": "extend_project", "declared_revision": "é" * 513}),
        ):
            bad = copy.deepcopy(base)
            bad["repositories"][base_clean_repo_index]["revision_override"] = override
            validator.validate(bad)
            with self.subTest(workspace_override_negative=label):
                with self.assertRaises(AssertionError):
                    check_workspace_data_semantics(bad)
        # Legacy repository mount=null is legal only with exact unknown
        # source/derived fields; null mount with clean identity is rejected.
        bad = copy.deepcopy(base)
        bad["repositories"][base_clean_repo_index]["mount"] = None
        expect_invalid("null mount with clean repository", bad)
        bad = copy.deepcopy(legacy_raw)
        validator.validate(bad)

        # Selection strict structure and uniqueness.
        for field in list(subset_base["selection"]):
            bad = copy.deepcopy(subset_base)
            bad["selection"].pop(field)
            expect_invalid(f"selection missing {field}", bad)
        bad = copy.deepcopy(subset_base)
        bad["selection"]["extra"] = 1
        expect_invalid("selection extra", bad)
        for label, mutate in (
            ("selection version", lambda s: s.__setitem__("schema_version", 2)),
            ("selection kind", lambda s: s.__setitem__("kind", "wrong")),
            ("selection mode", lambda s: s.__setitem__("mode", "all")),
            ("selection empty mounts", lambda s: s.__setitem__("selected_mounts", [])),
            ("selection empty mount string", lambda s: s.__setitem__("selected_mounts", [""])),
            ("selection nonstring mount", lambda s: s.__setitem__("selected_mounts", [1])),
            ("selection duplicate mount", lambda s: s.__setitem__("selected_mounts", ["mount-one", "mount-one"])),
            ("selection captured negative", lambda s: s.__setitem__("captured_files", -1)),
            ("selection captured string", lambda s: s.__setitem__("captured_files", "1")),
            ("selection captured bool", lambda s: s.__setitem__("captured_files", True)),
        ):
            bad = copy.deepcopy(subset_base)
            mutate(bad["selection"])
            expect_invalid(f"selection {label}", bad)
        bad = copy.deepcopy(subset_base)
        bad["selection"] = None
        validator.validate(bad)

        # runtime_build closed fields/types/bounds.
        for field in list(base["runtime_build"]):
            bad = copy.deepcopy(base)
            bad["runtime_build"].pop(field)
            expect_invalid(f"runtime missing {field}", bad)
        bad = copy.deepcopy(base)
        bad["runtime_build"]["extra"] = 1
        expect_invalid("runtime extra", bad)
        for field, value in (
            ("version", 1),
            ("commit", None),
            ("dirty", True),
            ("index_format", -1),
            ("index_format", 1.5),
            ("index_format", 4294967296),
        ):
            bad = copy.deepcopy(base)
            bad["runtime_build"][field] = value
            expect_invalid(f"runtime {field}={value!r}", bad)

        # Semantic helper positive controls (with and without full expected).
        self.assert_workspace_response(
            base, expected=base, expected_captured_files=captured_base
        )
        for legal_payload in (base, legacy_raw, clean_base, subset_base):
            validate("workspace", legal_payload)
            check_workspace_data_semantics(legal_payload)
        check_workspace_data_semantics(
            base, expected=expected_base, expected_captured_files=captured_base
        )

        # Schema-valid semantic negative controls.
        semantic_mutations: list[tuple[str, dict, dict, int]] = []

        bad = copy.deepcopy(base)
        bad["snapshot_id"] = "wrong-generation"
        bad["generation"] = "wrong-generation"
        validator.validate(bad)
        semantic_mutations.append(("cross-generation identity", bad, expected_base, captured_base))

        bad = copy.deepcopy(base)
        bad["repositories"][0]["name"] = "tampered/project"
        validator.validate(bad)
        semantic_mutations.append(("tampered repo name", bad, expected_base, captured_base))

        bad = copy.deepcopy(base)
        mount_one_index = next(
            i for i, repo in enumerate(bad["repositories"]) if repo["mount"] == "mount-one"
        )
        mount_two_index = next(
            i for i, repo in enumerate(bad["repositories"]) if repo["mount"] == "mount-two"
        )
        bad["repositories"][mount_one_index], bad["repositories"][mount_two_index] = (
            bad["repositories"][mount_two_index],
            bad["repositories"][mount_one_index],
        )
        validator.validate(bad)
        semantic_mutations.append(("swapped same-name mounts", bad, expected_base, captured_base))

        bad = copy.deepcopy(base)
        bad["repositories"][0]["files"] += 1
        validator.validate(bad)
        semantic_mutations.append(("repo file count", bad, expected_base, captured_base))

        bad = copy.deepcopy(clean_base)
        bad["source_revision"]["commit"] = "0" * 40
        bad["source_revision"]["observed_head"] = "0" * 40
        bad["source_revision"]["capture"]["head_before"] = "0" * 40
        bad["source_revision"]["capture"]["head_after"] = "0" * 40
        validator.validate(bad)
        semantic_mutations.append(("wrong clean commit", bad, expected_clean, captured_clean))

        bad = copy.deepcopy(clean_base)
        runtime_commit = bad["runtime_build"]["commit"]
        bad["source_revision"]["commit"] = runtime_commit
        bad["source_revision"]["observed_head"] = runtime_commit
        bad["source_revision"]["capture"]["head_before"] = runtime_commit
        bad["source_revision"]["capture"]["head_after"] = runtime_commit
        validator.validate(bad)
        semantic_mutations.append(("runtime_build commit as source", bad, expected_clean, captured_clean))

        bad = copy.deepcopy(clean_base)
        bad["runtime_build"]["commit"] = "1" * 40
        validator.validate(bad)
        semantic_mutations.append(("tampered runtime build", bad, expected_clean, captured_clean))

        bad = copy.deepcopy(base)
        bad["source_revision"]["capture"]["captured_files"] += 1
        validator.validate(bad)
        semantic_mutations.append(("top capture count mismatch", bad, expected_base, captured_base))

        # Schema-valid clean capture count/head coupling is still rejected by
        # the helper/oracle (schema cannot compare dynamic values).
        bad = copy.deepcopy(clean_base)
        bad["source_revision"]["capture"]["captured_files"] += 1
        validator.validate(bad)
        semantic_mutations.append(("clean capture count mismatch", bad, expected_clean, captured_clean))

        bad = copy.deepcopy(clean_base)
        bad["source_revision"]["capture"]["matched_head_blobs"] += 1
        validator.validate(bad)
        semantic_mutations.append(("clean matched count mismatch", bad, expected_clean, captured_clean))

        bad = copy.deepcopy(clean_base)
        bad["source_revision"]["capture"]["head_before"] = "0" * 40
        validator.validate(bad)
        semantic_mutations.append(("clean capture head mismatch", bad, expected_clean, captured_clean))

        bad = copy.deepcopy(base)
        clean_repo_index = next(
            i
            for i, repo in enumerate(bad["repositories"])
            if repo["revision_status"] == "clean"
        )
        bad["repositories"][clean_repo_index]["revision"] = "0" * 40
        validator.validate(bad)
        semantic_mutations.append(("repo revision scalar mismatch", bad, expected_base, captured_base))

        bad = copy.deepcopy(subset_base)
        bad["selection"]["captured_files"] += 1
        validator.validate(bad)
        semantic_mutations.append(("selection count mismatch", bad, expected_subset, captured_subset))

        bad = copy.deepcopy(subset_base)
        bad["selection"]["selected_mounts"] = ["mount-one"]
        bad["repositories"][0]["files"] += 1
        validator.validate(bad)
        semantic_mutations.append(("selection repo count mismatch", bad, expected_subset, captured_subset))

        for label, payload, expected, captured in semantic_mutations:
            with self.subTest(workspace_semantic_negative=label):
                with self.assertRaises(AssertionError, msg=label):
                    check_workspace_data_semantics(
                        payload,
                        expected=expected,
                        expected_captured_files=captured,
                    )
        # #190 P2-1: selection captured count must match the actual total even
        # without a full expected payload (top capture count or explicit
        # expected_captured_files); coordinated response-only tamper of repo
        # files + source capture counts + selection count stays schema-valid
        # and must be rejected by the helper.
        bad = copy.deepcopy(subset_base)
        subset_repo = bad["repositories"][0]
        subset_repo["files"] = 2
        subset_repo["source_revision"]["capture"]["captured_files"] = 2
        subset_repo["source_revision"]["capture"]["matched_head_blobs"] = 2
        bad["selection"]["captured_files"] = 2
        validator.validate(bad)
        with self.subTest(workspace_semantic_negative="selection actual count without expected"):
            with self.assertRaises(AssertionError):
                check_workspace_data_semantics(bad)
            with self.assertRaises(AssertionError):
                check_workspace_data_semantics(
                    bad, expected_captured_files=captured_subset
                )

        # Non-selection allows unowned root files (sum < actual), but repo
        # counts still cannot exceed the actual fixed captured total.
        bad = copy.deepcopy(base)
        vendor_index = next(
            i
            for i, repo in enumerate(bad["repositories"])
            if repo["mount"] == "vendor/non-git"
        )
        bad["repositories"][vendor_index]["files"] = 3
        bad["repositories"][vendor_index]["source_revision"]["capture"][
            "captured_files"
        ] = 3
        validator.validate(bad)
        with self.subTest(workspace_semantic_negative="non-selection repo sum exceeds actual"):
            with self.assertRaises(AssertionError):
                check_workspace_data_semantics(bad)
            with self.assertRaises(AssertionError):
                check_workspace_data_semantics(
                    bad, expected_captured_files=captured_base
                )

        # #190 P2-2: mount=null is only the whole-block legacy fallback shape.
        # It may never carry clean/commit/full-capture identity; schema rejects
        # null mount with clean fields or captured source, and helper rejects a
        # mixed list of legacy null-mount + normal mounted repositories.
        bad = copy.deepcopy(base)
        bad["repositories"][base_clean_repo_index]["mount"] = None
        expect_invalid("null mount with clean identity", bad)
        bad = copy.deepcopy(base)
        legacy_candidate = bad["repositories"][base_clean_repo_index]
        legacy_candidate["mount"] = None
        legacy_candidate["revision"] = "unknown"
        legacy_candidate["revision_status"] = "unknown"
        legacy_candidate["observed_head"] = None
        legacy_candidate["dirty"] = None
        legacy_candidate["revision_override"] = None
        expect_invalid("null mount with captured source", bad)
        mixed = copy.deepcopy(base)
        legacy_source = workspace_unknown_source_revision(
            "legacy fallback reason"
        )
        mixed_repo = mixed["repositories"][0]
        mixed_repo["mount"] = None
        mixed_repo["revision"] = "unknown"
        mixed_repo["revision_status"] = "unknown"
        mixed_repo["observed_head"] = None
        mixed_repo["dirty"] = None
        mixed_repo["reason"] = legacy_source["reason"]
        mixed_repo["revision_override"] = None
        mixed_repo["source_revision"] = legacy_source
        validator.validate(mixed)
        with self.subTest(workspace_semantic_negative="mixed legacy null mount and mounted repos"):
            with self.assertRaises(AssertionError):
                check_workspace_data_semantics(mixed)

        # Stable dirty real payload: before==after status, so count/sample
        # must be the exact min(count,20) prefix. A schema-valid mutation to
        # sample=[] + truncated=true (keeping count and changed=false) must be
        # rejected by the helper with and without an expected payload; the
        # changed=true grow/reduce fixtures above remain legal short samples.
        dirty_capture = dirty_base["source_revision"]["capture"]
        self.assertIs(dirty_capture["worktree_changed_during_capture"], False)
        self.assertEqual(
            len(dirty_capture["worktree_dirty_sample"]),
            min(dirty_capture["worktree_dirty_count"], 20),
        )
        bad = copy.deepcopy(dirty_base)
        bad["source_revision"]["capture"]["worktree_dirty_sample"] = []
        bad["source_revision"]["capture"][
            "worktree_dirty_sample_truncated"
        ] = True
        validator.validate(bad)
        with self.subTest(workspace_semantic_negative="stable dirty short sample"):
            with self.assertRaises(AssertionError):
                check_workspace_data_semantics(
                    bad, expected_captured_files=captured_dirty
                )
            with self.assertRaises(AssertionError):
                check_workspace_data_semantics(bad)
        # Strict schema rejects bad OID/fingerprint formats and terminal-LF
        # pollution directly (including terminal-LF with consistent identity
        # pollution); no schema-regex $ pass-through loophole remains.
        format_mutations = []
        bad = copy.deepcopy(base)
        source = bad["repositories"][base_clean_repo_index]["source_revision"]
        source["commit"] = "deadbeef"
        source["observed_head"] = "deadbeef"
        bad["repositories"][base_clean_repo_index]["revision"] = "deadbeef"
        bad["repositories"][base_clean_repo_index]["observed_head"] = "deadbeef"
        expect_invalid("short source commit format", bad)
        format_mutations.append(("short source commit format", bad))
        bad = copy.deepcopy(base)
        source = bad["repositories"][base_clean_repo_index]["source_revision"]
        source["observed_head"] = "z" * 40
        bad["repositories"][base_clean_repo_index]["observed_head"] = "z" * 40
        expect_invalid("nonhex observed_head format", bad)
        format_mutations.append(("nonhex observed_head format", bad))
        bad = copy.deepcopy(base)
        bad["source_revision"]["capture"]["head_before"] = "deadbeef"
        expect_invalid("short capture head format", bad)
        format_mutations.append(("short capture head format", bad))
        bad = copy.deepcopy(base)
        bad["source_revision"]["capture"]["source_fingerprint"] = "not-blake3"
        expect_invalid("bad source fingerprint format", bad)
        format_mutations.append(("bad source fingerprint format", bad))
        bad = copy.deepcopy(clean_base)
        top_source = bad["source_revision"]
        top_source["commit"] += "\n"
        top_source["observed_head"] += "\n"
        top_source["capture"]["head_before"] += "\n"
        top_source["capture"]["head_after"] += "\n"
        expect_invalid("LF polluted clean top source", bad)
        format_mutations.append(("LF polluted clean top source", bad))
        bad = copy.deepcopy(base)
        repo_clean = bad["repositories"][base_clean_repo_index]
        repo_source = repo_clean["source_revision"]
        repo_source["commit"] += "\n"
        repo_source["observed_head"] += "\n"
        repo_clean["revision"] += "\n"
        repo_clean["observed_head"] += "\n"
        expect_invalid("LF polluted clean repository source", bad)
        format_mutations.append(("LF polluted clean repository source", bad))
        bad = copy.deepcopy(base)
        bad["source_revision"]["capture"]["source_fingerprint"] += "\n"
        expect_invalid("LF polluted source fingerprint", bad)
        format_mutations.append(("LF polluted source fingerprint", bad))
        for label, payload in format_mutations:
            with self.subTest(workspace_format_negative=label):
                with self.assertRaises(ValidationError, msg=label):
                    validator.validate(payload)

        # Override declaration can never masquerade as actual revision: now
        # rejected statically by the strict revision OID/unknown union.
        bad = copy.deepcopy(base)
        override_index = next(
            i
            for i, repo in enumerate(bad["repositories"])
            if repo["revision_override"] is not None
        )
        declared = bad["repositories"][override_index]["revision_override"][
            "declared_revision"
        ]
        bad["repositories"][override_index]["revision"] = declared
        expect_invalid("override as actual revision", bad)

        # OpenAPI/schema contract assertions (path set 10 -> 11 for #190).
        spec = openapi_spec()
        self.assertEqual(
            set(spec["paths"]),
            {
                "/api/v1/search",
                "/api/v1/file",
                "/api/v1/file/find",
                "/api/v1/xref",
                "/api/v1/refs",
                "/api/v1/relationships",
                "/api/v1/workspace",
                "/api/v1/xref/spans",
                "/api/v1/context",
                "/api/v1/file/history/pages",
                "/api/v1/directory/history/pages",
            },
        )
        op = spec["paths"]["/api/v1/workspace"]["get"]
        self.assertEqual(op["operationId"], "getWorkspace")
        self.assertEqual(
            op["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "./schemas/workspace-response.schema.json",
        )
        self.assertEqual(
            set(op["responses"]), {"200", "400", "409", "500", "503"}
        )
        self.assertNotIn("405", op["responses"])
        self.assertNotIn("404", op["responses"])
        self.assertIn("GET only", op["description"])
        self.assertIn("no explicit HEAD 405 handler", op["description"])
        params = {param["name"]: param for param in op["parameters"]}
        self.assertEqual(set(params), {"snapshot_id"})
        self.assertFalse(params["snapshot_id"].get("required", False))
        self.assertEqual(
            op["responses"]["409"]["content"]["application/json"]["schema"]["allOf"][1]
            ["properties"]["code"]["const"],
            "snapshot_mismatch",
        )
        self.assertIn("#190", spec["info"]["description"])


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
        refs_row = {
            "path": "a.c",
            "kind": "call",
            "status": "resolved",
            "relation": "primary",
            "target_symbol_id": 1,
            "target_rank": 0,
            "origins": ["l1"],
            "primary_conflict": False,
            "primary_is_final": True,
            "evidence": [
                {
                    "origin": "l1",
                    "target_symbol_id": 1,
                    "raw_target_symbol_id": 1,
                    "rank": 0,
                    "confidence": "heuristic",
                    "confidence_scope": "current",
                    "status": "resolved",
                    "relation": "primary",
                    "via_alias": False,
                }
            ],
            "evidence_partial": False,
            "partial_reason": None,
            "untargeted_origins": [],
            "candidates_truncated": False,
            "confidence": "heuristic",
            "confidence_scope": "current",
            "start_byte": 0,
            "end_byte": 3,
            "start_line": 0,
            "start_character": 0,
            "end_line": 0,
            "end_character": 3,
        }
        refs_data = {
            "snapshot_id": "gen-contract",
            "requested_symbol_id": 1,
            "references": [refs_row],
            "next_cursor": "opaque-page-token",
            "next_offset": None,
            "complete": False,
            "evidence_budget_reached": False,
            "evidence_complete": True,
            "response_bytes": len(
                json.dumps(
                    refs_row, ensure_ascii=False, separators=(",", ":")
                ).encode("utf-8")
            ),
            "partial_reason": None,
            "work": {"ref_rows": 1, "target_rows": 1, "evidence_rows": 1},
        }
        items = [
            {"index": 0, "kind": "file", "ok": True, "data": file_data},
            {
                "index": 1,
                "kind": "refs",
                "ok": True,
                # Inner refs page partial is legal data and must not be
                # confused with batch complete.
                "data": refs_data,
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
                "/api/v1/refs",
                "/api/v1/relationships",
                "/api/v1/workspace",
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
        # Existing paths remain present; #186 added only the already-existing
        # GET /api/v1/xref route (7 -> 8), #187 added only the already-existing
        # GET /api/v1/refs route (8 -> 9), and #189 adds only the
        # already-existing GET /api/v1/relationships route (9 -> 10) to share
        # the closed schemas.
        for route in (
            "/api/v1/search",
            "/api/v1/file",
            "/api/v1/file/find",
            "/api/v1/xref",
            "/api/v1/refs",
            "/api/v1/relationships",
            "/api/v1/workspace",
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
