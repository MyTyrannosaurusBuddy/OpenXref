#!/usr/bin/env python3
"""Fixed-snapshot file/directory navigation scale benchmark for OpenXref (#256).

This harness is deliberately benchmark/validator-only: it does not modify the
server, SQL, index format, schema or deployment.  It generates deterministic
synthetic path corpora (10k/100k, with 1M gated behind resource preflight and
--allow-1m), optionally uses the public Linux v6.12 7-file sched slice, and
exercises the fixed-pin loopback HTTP navigation routes:

  GET /api/v1/tree (legacy direct children + limit/cursor pagination)
  GET /api/v1/tree/descendants (requires serve --tree-descendants on loopback)
  GET /api/v1/file (exact literal bounded line window)
  GET /api/v1/files/basename
  GET /api/v1/files/basename-prefix
  GET /api/v1/files/prefix (keyset first page + real continuation page)
  GET /api/v1/files (legacy escaped-LIKE substring)

The oracle is computed from generated paths / raw Git trees (and Git blobs for
file windows), never from HTTP responses.  The offline verifier re-renders the
synthetic corpus from its generator descriptor (or reads the public embedded
small-fixture entries), recomputes every route oracle, every request summary,
pagination/cursor binding, scale/build/resource identity and the strict public
allowlist/redaction check from the report alone.

Public reports contain only allowlisted fields and no local absolute paths,
private roots, usernames or hostnames.  Synthetic 10k/100k is not AOSP.
"""

from __future__ import annotations

import argparse
import copy
import hashlib
import importlib.util
import json
import math
import os
import platform
import re
import shutil
import socket
import sqlite3
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.parse
from io import BytesIO
from pathlib import Path
from typing import Any

SCHEMA_VERSION = 1
KIND = "openxref-navigation-scale-benchmark"
ALLOWLIST_VERSION = 1
HARNESS_NAME = "tools/bench-navigation-scale.py"
SYNTHETIC_GENERATOR_VERSION = 1
DEFAULT_SEED = 20261229
MIN_WARM_SAMPLES = 20
DEFAULT_WARMUP = 1
DEFAULT_WARM = 20
DEFAULT_COLD = 1
DEFAULT_HTTP_TIMEOUT_S = 30.0
MAX_OUTPUT_FILE_REQUESTS = 200_000

OUTPUT_MARKER_NAME = ".openxref-navigation-scale-output.json"
OUTPUT_MARKER_KIND = "openxref-navigation-scale-output"
OUTPUT_MARKER_SCHEMA_VERSION = 1

WRONG_PIN = "wrong-pin-000000"
WRONG_CURSOR_PIN = "wrong-pin-cursor"

ROUTE_TREE = "/api/v1/tree"
ROUTE_TREE_DESC = "/api/v1/tree/descendants"
ROUTE_FILE = "/api/v1/file"
ROUTE_BASENAME = "/api/v1/files/basename"
ROUTE_BASENAME_PREFIX = "/api/v1/files/basename-prefix"
ROUTE_FILES_PREFIX = "/api/v1/files/prefix"
ROUTE_FILES_LEGACY = "/api/v1/files"

REQUIRED_ROUTES = (
    ROUTE_TREE,
    ROUTE_TREE_DESC,
    ROUTE_FILE,
    ROUTE_BASENAME,
    ROUTE_BASENAME_PREFIX,
    ROUTE_FILES_PREFIX,
    ROUTE_FILES_LEGACY,
)

ALLOWED_PARAM_KEYS = {
    "snapshot_id",
    "path",
    "depth",
    "limit",
    "cursor",
    "directory",
    "start_line",
    "end_line",
    "basename",
    "prefix",
    "offset",
}

# Public Linux v6.12 sched 7-file slice (docs/data/linux-v6.12-sched.manifest.json).
LINUX_SLICE_REPOSITORY = "torvalds/linux"
LINUX_SLICE_TAG = "v6.12"
LINUX_SLICE_COMMIT = "adc218676eef25575469234709c2d87185ca223a"
LINUX_SLICE_SOURCE_TEMPLATE = (
    "https://raw.githubusercontent.com/torvalds/linux/"
    "adc218676eef25575469234709c2d87185ca223a/{path}"
)
LINUX_SLICE_FILES = [
    {
        "path": "kernel/sched/core.c",
        "bytes": 278224,
        "sha256": "4b9bdb7831e1d2b747a9bcbf3e1c7bef187dd1c0555e6cc959fd2118046345bd",
        "git_blob_sha1": "a1c353a62c5684e3e773dd100afbddb818c480be",
        "lang": "c",
    },
    {
        "path": "kernel/sched/cpufreq_schedutil.c",
        "bytes": 25219,
        "sha256": "e50dd85b9f3605d1e8474d2684b148c3d7129ac5d248f971106f90d41f039a44",
        "git_blob_sha1": "c6ba15388ea70649f8da18d2a3fe31f7a98203da",
        "lang": "c",
    },
    {
        "path": "kernel/sched/fair.c",
        "bytes": 373040,
        "sha256": "48c485811e4d20cca0204ea75a24da71777e42a66b6ce158f8ece09132635d7d",
        "git_blob_sha1": "2d16c8545c71ed129f58e6c05820183a644fa741",
        "lang": "c",
    },
    {
        "path": "kernel/sched/pelt.c",
        "bytes": 13254,
        "sha256": "bd0ab6b131074d215ca8d60a500815e3d294c873d424532831ddc3a5810c1683",
        "git_blob_sha1": "a9c65d97b3cac61c6203b345ae47a791dc3dddc3",
        "lang": "c",
    },
    {
        "path": "kernel/sched/pelt.h",
        "bytes": 6163,
        "sha256": "73192f840d5974640a6d51090500b9f2b003d896211c3e764cea9409b6780767",
        "git_blob_sha1": "f4f6a0875c66fb7a9d74ead3fc0b6226253b7fc4",
        "lang": "c",
    },
    {
        "path": "kernel/sched/sched-pelt.h",
        "bytes": 616,
        "sha256": "1b5af2bcb2f5e1066790fa164f511638d2da08b5a3e00d90ad7b4c07d938cf45",
        "git_blob_sha1": "c529706bed11531eea6e4301f126a0aaadefce15",
        "lang": "c",
    },
    {
        "path": "kernel/sched/sched.h",
        "bytes": 104497,
        "sha256": "a34153b995cc32242235e5ed42fca15f2fe0ac6b03fbdc060120c5f87e615e68",
        "git_blob_sha1": "c03b3d7b320e9c4c87f68f7eeb53c9e2c5f419d4",
        "lang": "c++",
    },
]
LINUX_SLICE_TOTAL_BYTES = sum(f["bytes"] for f in LINUX_SLICE_FILES)
LINUX_EMBED_TEXT_PATHS = {
    "kernel/sched/pelt.c",
    "kernel/sched/pelt.h",
    "kernel/sched/sched-pelt.h",
}
LINUX_ENTRY_BY_PATH = {f["path"]: f for f in LINUX_SLICE_FILES}

SPECIAL_PATHS = [
    "root.c",
    "same/a/dup.c",
    "same/b/dup.c",
    "same/deep/x/y/dup.c",
    "fanout/fan00.c",
    "fanout/fan01.c",
    "fanout/fan02.c",
    "fanout/fan03.c",
    "prefix/alpha/a.c",
    "prefix/alpha/b.c",
    "prefix/alphabet/x.c",
    "special/space dir/a b.c",
    "special/plus/a+b.c",
    "special/plus/a b.c",
    "special/pct/100%_x.c",
    "special/wild/a_b.c",
    "special/wild/aXb.c",
    "case/File.c",
    "case/lower/file.c",
    "case/UPPER.C",
    "unicode/nfc/caf\u00e9.c",
    "unicode/nfd/cafe\u0301.c",
    "unicode/\u4e2d\u6587/\u6587\u4ef6.c",
    "deep/l01/l02/l03/l04/l05/l06/l07/l08/l09/l10/l11/l12/leaf.c",
]

SMOKE_A_PATHS = [
    "root.c",
    "same/a/dup.c",
    "same/b/dup.c",
    "fanout/f01.c",
    "fanout/f02.c",
    "fanout/f03.c",
    "fanout/f04.c",
    "fanout/f05.c",
    "fanout/f06.c",
    "prefix/alpha/a.c",
    "prefix/alpha/b.c",
    "prefix/alphabet/x.c",
    "case/File.c",
    "case/lower/file.c",
    "special/space dir/a b.c",
    "special/plus/a+b.c",
    "special/plus/a b.c",
    "special/pct/100%_x.c",
    "special/wild/a_b.c",
    "special/wild/aXb.c",
    "unicode/nfc/caf\u00e9.c",
    "unicode/nfd/cafe\u0301.c",
    "deep/l1/l2/l3/leaf.c",
    "rename/old_name.c",
    "same_path.c",
    "shared/one/shared.c",
    "shared/two/shared.c",
]

SMOKE_B_PATHS = [
    p
    for p in SMOKE_A_PATHS
    if p != "rename/old_name.c"
] + ["rename/new_name.c", "added/extra.c"]

KIND_SYNTHETIC = "synthetic-paths"
KIND_LINUX = "git-public-linux-slice"
KIND_SMOKE = "git-smoke-ab"
KIND_NAMES = {
    KIND_SYNTHETIC: "synthetic",
    KIND_LINUX: "linux",
    KIND_SMOKE: "smoke",
}


class BenchError(RuntimeError):
    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


class VerificationError(ValueError):
    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


def fail(code: str, message: str) -> None:
    raise BenchError(code, message)


# ---------------------------------------------------------------------------
# Canonical JSON / hashing / percentiles
# ---------------------------------------------------------------------------


def canonical_bytes(obj: Any) -> bytes:
    return json.dumps(
        obj, ensure_ascii=False, sort_keys=True, separators=(",", ":")
    ).encode("utf-8")


def canonical_digest(obj: Any) -> str:
    return hashlib.sha256(canonical_bytes(obj)).hexdigest()


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_text(text: str) -> str:
    return sha256_bytes(text.encode("utf-8"))


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def paths_digest(paths: list[str]) -> str:
    ordered = sorted(paths, key=lambda p: p.encode("utf-8"))
    data = "\n".join(ordered).encode("utf-8")
    if ordered:
        data += b"\n"
    return sha256_bytes(data)


def metadata_rows(entries: list[dict[str, Any]]) -> list[list[Any]]:
    rows = []
    for e in sorted(entries, key=lambda x: x["path"].encode("utf-8")):
        rows.append(
            [e["path"], e["lang"], e["size"], e["mtime"], e["sha256"]]
        )
    return rows


def metadata_digest(entries: list[dict[str, Any]]) -> str:
    return canonical_digest(metadata_rows(entries))


def percentile(values: list[float], p: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    rank = max(0, min(len(ordered) - 1, int(math.ceil(p * len(ordered))) - 1))
    return ordered[rank]


def percentile_summary(values: list[float]) -> dict[str, Any]:
    if not values:
        return {"p50_ms": None, "p95_ms": None, "max_ms": None}
    return {
        "p50_ms": round(percentile(values, 0.50), 3),
        "p95_ms": round(percentile(values, 0.95), 3),
        "max_ms": round(max(values), 3),
    }


# ---------------------------------------------------------------------------
# Deterministic synthetic corpus
# ---------------------------------------------------------------------------


def synthetic_path_for(index: int) -> str:
    if index < len(SPECIAL_PATHS):
        return SPECIAL_PATHS[index]
    if index % 50 == 0:
        return f"fanout/f{index:06d}.c"
    if index % 25 == 0:
        return f"shared/{index:06d}/shared.c"
    if index % 97 == 0:
        return (
            f"deep/d{index % 10:02d}/l1/l2/l3/l4/l5/l6/l7/l8/l9/l10/l11/l12/"
            f"leaf_{index:06d}.c"
        )
    if index % 37 == 0:
        return f"prefix/pkg{index:06d}/mod/file_{index:06d}.c"
    return f"src/m{index % 64:02d}/p{index % 16:02d}/f{index:06d}.c"


def synthetic_content_for(index: int, seed: int) -> str:
    h = hashlib.sha256(f"{seed}:{index}".encode("utf-8")).digest()
    lines = [
        f"/* synthetic navigation corpus file {index} seed {seed} */",
        f"int nav_{index}(int x) {{ return x + {h[0]}; }}",
        f"/* unicode caf\u00e9 \u4e2d\u6587 line {index} value={h[1]} */",
        f"int caller_{index}(void) {{ return nav_{index}({h[2]}); }}",
        f"/* tail line {index} marker={h[3]} */",
    ]
    return "\n".join(lines) + "\n"


def synthetic_mtime_for(index: int) -> int:
    return 1_700_000_000_000 + (index % 1000) * 1000


def synthetic_entries(files: int, seed: int) -> list[dict[str, Any]]:
    if files < 1:
        fail("invalid_files", "--files must be positive")
    entries: list[dict[str, Any]] = []
    seen: set[str] = set()
    for i in range(files):
        path = synthetic_path_for(i)
        if path in seen:
            fail("synthetic_collision", f"synthetic path collision at {i}: {path}")
        seen.add(path)
        text = synthetic_content_for(i, seed)
        entries.append(
            {
                "path": path,
                "lang": "c",
                "size": len(text.encode("utf-8")),
                "mtime": synthetic_mtime_for(i),
                "sha256": sha256_text(text),
                "text": text,
            }
        )
    return entries


def smoke_content_for(generation: str, path: str) -> str:
    h = hashlib.sha256(f"smoke:{generation}:{path}".encode("utf-8")).digest()
    lines = [
        f"/* navigation smoke generation {generation} path {path} */",
        f"int smoke_{h[0]}(void) {{ return {h[1]}; }}",
        f"/* unicode caf\u00e9 \u4e2d\u6587 smoke line {h[2]} */",
        f"/* tail {path} */",
    ]
    if path == "same_path.c" and generation == "B":
        lines.append("/* generation B changed same_path content and size */")
    return "\n".join(lines) + "\n"


def smoke_entries(generation: str, paths: list[str]) -> list[dict[str, Any]]:
    base = 1_700_001_000_000 if generation == "A" else 1_700_002_000_000
    entries = []
    for idx, path in enumerate(sorted(paths, key=lambda p: p.encode("utf-8"))):
        text = smoke_content_for(generation, path)
        entries.append(
            {
                "path": path,
                "lang": "c",
                "size": len(text.encode("utf-8")),
                "mtime": base + idx * 1000,
                "sha256": sha256_text(text),
                "text": text,
            }
        )
    return entries


def compute_features(paths: list[str]) -> dict[str, Any]:
    dirs: set[str] = set()
    max_depth = 0
    unicode_files = 0
    fanout_files = 0
    shared_basename_files = 0
    deep_files = 0
    literal_special_files = 0
    for p in paths:
        segs = p.split("/")
        max_depth = max(max_depth, len(segs))
        for i in range(1, len(segs)):
            dirs.add("/".join(segs[:i]))
        if any(ord(c) > 127 for c in p):
            unicode_files += 1
        if p.startswith("fanout/"):
            fanout_files += 1
        if p.rsplit("/", 1)[-1] == "shared.c":
            shared_basename_files += 1
        if p.startswith("deep/"):
            deep_files += 1
        if any(ch in p for ch in " %+"):
            literal_special_files += 1
    return {
        "files": len(paths),
        "directories": len(dirs),
        "max_depth": max_depth,
        "unicode_files": unicode_files,
        "fanout_files": fanout_files,
        "shared_basename_files": shared_basename_files,
        "deep_files": deep_files,
        "literal_special_files": literal_special_files,
    }


def public_entries(
    entries: list[dict[str, Any]], embed_text_paths: set[str] | None = None
) -> list[dict[str, Any]]:
    out = []
    for e in entries:
        row: dict[str, Any] = {
            "path": e["path"],
            "lang": e["lang"],
            "size": e["size"],
            "mtime": e["mtime"],
            "sha256": e["sha256"],
        }
        if embed_text_paths is None or e["path"] in embed_text_paths:
            row["text"] = e["text"]
        out.append(row)
    return out


# ---------------------------------------------------------------------------
# Independent navigation oracle (raw paths / Git-derived entries)
# ---------------------------------------------------------------------------


def clean_rel_path(raw: str) -> str | None:
    p = raw.replace("\\", "/")
    parts: list[str] = []
    for part in p.split("/"):
        if part in ("", "."):
            continue
        if part == "..":
            if not parts:
                return None
            parts.pop()
        else:
            parts.append(part)
    return "/".join(parts)


class CorpusView:
    def __init__(self, entries: list[dict[str, Any]]):
        self.entries = entries
        self.by_path = {e["path"]: e for e in entries}
        self.paths_sorted = sorted(
            [e["path"] for e in entries if e["path"] != ""],
            key=lambda p: p.encode("utf-8"),
        )
        self.children: dict[str, dict[str, Any]] = {}
        for e in entries:
            path = e["path"]
            if not path:
                continue
            segments = path.split("/")
            parent = ""
            for idx, segment in enumerate(segments):
                node = self.children.setdefault(parent, {"dirs": set(), "files": []})
                if idx + 1 == len(segments):
                    node["files"].append(e)
                    break
                node["dirs"].add(segment)
                parent = segment if parent == "" else parent + "/" + segment
        for node in self.children.values():
            node["dirs_sorted"] = sorted(
                node["dirs"], key=lambda s: s.encode("utf-8")
            )
            node["files"] = sorted(
                node["files"], key=lambda m: m["path"].encode("utf-8")
            )
        all_dirs: set[str] = set()
        for key in self.children:
            if key:
                all_dirs.add(key)
        self.dir_paths_sorted = sorted(all_dirs, key=lambda s: s.encode("utf-8"))

    def file_row(self, entry: dict[str, Any]) -> dict[str, Any]:
        return {
            "path": entry["path"],
            "lang": entry["lang"],
            "size": entry["size"],
            "mtime": entry["mtime"],
        }


def encode_tree_cursor(payload: dict[str, Any]) -> str:
    body = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode(
        "utf-8"
    )
    return "tree1:" + body.hex()


def decode_tree_cursor(raw: str) -> dict[str, Any]:
    if not isinstance(raw, str) or not raw.startswith("tree1:"):
        fail("oracle_invalid", "invalid tree cursor prefix")
    try:
        body = bytes.fromhex(raw[len("tree1:") :])
        payload = json.loads(body.decode("utf-8"))
    except Exception as exc:
        fail("oracle_invalid", f"invalid tree cursor: {exc}")
    if not isinstance(payload, dict) or payload.get("v") != 1:
        fail("oracle_invalid", "unsupported tree cursor payload")
    for key in ("snapshot_id", "dir", "after_kind", "after_path"):
        if not isinstance(payload.get(key), str):
            fail("oracle_invalid", f"invalid tree cursor field {key}")
    if payload["after_kind"] not in ("dir", "file"):
        fail("oracle_invalid", "invalid tree cursor after_kind")
    if not payload["after_path"] or "\x00" in payload["after_path"]:
        fail("oracle_invalid", "invalid tree cursor boundary")
    return payload


def encode_file_prefix_cursor(payload: dict[str, Any]) -> str:
    body = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode(
        "utf-8"
    )
    return body.hex()


def decode_file_prefix_cursor(raw: str) -> dict[str, Any]:
    if (
        not isinstance(raw, str)
        or not raw
        or len(raw) > 32 * 1024
        or len(raw) % 2 != 0
    ):
        fail("oracle_invalid", "invalid files prefix cursor length")
    try:
        body = bytes.fromhex(raw)
        payload = json.loads(body.decode("utf-8"))
    except Exception as exc:
        fail("oracle_invalid", f"invalid files prefix cursor: {exc}")
    if not isinstance(payload, dict) or payload.get("v") != 1:
        fail("oracle_invalid", "unsupported files prefix cursor version")
    for key in ("snapshot_id", "prefix", "last_path"):
        if not isinstance(payload.get(key), str):
            fail("oracle_invalid", f"invalid files prefix cursor field {key}")
    if (
        not payload["snapshot_id"]
        or not payload["last_path"]
        or not payload["last_path"].startswith(payload["prefix"])
    ):
        fail("oracle_invalid", "inconsistent files prefix cursor fields")
    return payload


def tree_entry_json(entry: dict[str, Any], as_dir: bool) -> dict[str, Any]:
    if as_dir:
        return {
            "path": entry["path"],
            "dir": True,
            "lang": None,
            "size": None,
            "mtime": None,
        }
    return {
        "path": entry["path"],
        "dir": False,
        "lang": entry["lang"],
        "size": entry["size"],
        "mtime": entry["mtime"],
    }


def tree_direct_entries(
    view: CorpusView, prefix: str
) -> tuple[list[dict[str, Any]], dict[str, Any] | None]:
    node = view.children.get(prefix)
    if node is None:
        return [], None
    entries: list[dict[str, Any]] = []
    for name in node["dirs_sorted"]:
        child = name if prefix == "" else prefix + "/" + name
        entries.append(tree_entry_json({"path": child}, True))
    for e in node["files"]:
        entries.append(tree_entry_json(e, False))
    return entries, node


def tree_legacy_oracle(
    view: CorpusView, prefix: str, depth: int
) -> dict[str, Any]:
    prefix = prefix.strip("/")
    depth = max(1, min(3, depth))
    entries: list[dict[str, Any]] = []
    if prefix in view.children:
        dir_paths: list[str] = []
        file_entries: list[dict[str, Any]] = []

        def collect(cur: str, remaining: int) -> None:
            node = view.children[cur]
            for name in node["dirs_sorted"]:
                child = name if cur == "" else cur + "/" + name
                dir_paths.append(child)
                if remaining > 1:
                    collect(child, remaining - 1)
            file_entries.extend(node["files"])

        collect(prefix, depth)
        dir_paths.sort(key=lambda s: s.encode("utf-8"))
        file_entries.sort(key=lambda e: e["path"].encode("utf-8"))
        for p in dir_paths:
            entries.append(tree_entry_json({"path": p}, True))
        for e in file_entries:
            entries.append(tree_entry_json(e, False))
    return entries, None


def tree_page_oracle(
    view: CorpusView,
    prefix: str,
    limit: int,
    cursor_raw: str | None,
    pin: str,
) -> tuple[dict[str, Any], dict[str, Any]]:
    prefix = prefix.strip("/")
    node = view.children.get(prefix)
    dirs = [name for name in (node["dirs_sorted"] if node else [])]
    files = list(node["files"]) if node else []
    dir_full = [
        (name if prefix == "" else prefix + "/" + name) for name in dirs
    ]
    total = len(dir_full) + len(files)
    if node is None:
        return (
            {
                "snapshot_id": pin,
                "entries": [],
                "complete": True,
                "next_cursor": None,
            },
            {"total": 0},
        )
    dir_pos = 0
    file_pos = 0
    if cursor_raw is not None:
        cursor = decode_tree_cursor(cursor_raw)
        if cursor["snapshot_id"] != pin or cursor["dir"] != prefix:
            fail("oracle_invalid", "tree cursor does not match request")
        if cursor["after_kind"] == "dir":
            after_path = cursor["after_path"]
            while dir_pos < len(dir_full) and not (
                dir_full[dir_pos] > after_path
            ):
                dir_pos += 1
        else:
            after_path = cursor["after_path"]
            dir_pos = len(dir_full)
            while file_pos < len(files) and not (
                files[file_pos]["path"] > after_path
            ):
                file_pos += 1
    entries: list[dict[str, Any]] = []
    while len(entries) < limit and dir_pos < len(dir_full):
        entries.append(tree_entry_json({"path": dir_full[dir_pos]}, True))
        dir_pos += 1
    while len(entries) < limit and file_pos < len(files):
        entries.append(tree_entry_json(files[file_pos], False))
        file_pos += 1
    has_more = dir_pos < len(dir_full) or file_pos < len(files)
    next_cursor = None
    if has_more:
        last = entries[-1]
        next_cursor = encode_tree_cursor(
            {
                "v": 1,
                "snapshot_id": pin,
                "dir": prefix,
                "after_kind": "dir" if last["dir"] else "file",
                "after_path": last["path"],
            }
        )
    return (
        {
            "snapshot_id": pin,
            "entries": entries,
            "complete": next_cursor is None,
            "next_cursor": next_cursor,
        },
        {"total": total},
    )


def tree_oracle(view: CorpusView, params: dict[str, Any], pin: str) -> dict[str, Any]:
    prefix = str(params.get("path", ""))
    depth = int(params.get("depth", 1))
    if "limit" in params or "cursor" in params:
        if "limit" not in params:
            fail("oracle_invalid", "tree pagination requires limit")
        limit = int(params["limit"])
        payload, info = tree_page_oracle(
            view, prefix, limit, params.get("cursor"), pin
        )
        return {
            "status": 200,
            "error_code": None,
            "payload": payload,
            "candidate_count": info["total"],
        }
    payload, _ = tree_legacy_oracle(view, prefix, depth)
    return {
        "status": 200,
        "error_code": None,
        "payload": {"snapshot_id": pin, "entries": payload},
        "candidate_count": len(payload),
    }


def tree_descendants_oracle(
    view: CorpusView, params: dict[str, Any], pin: str
) -> dict[str, Any]:
    directory = str(params.get("directory", ""))
    limit = int(params.get("limit", 20))
    if len(directory.encode("utf-8")) > 4096 or "\x00" in directory:
        return {
            "status": 400,
            "error_code": "bad_request",
            "payload": None,
            "candidate_count": 0,
        }
    canonical = clean_rel_path(directory)
    if canonical is None or not (1 <= limit <= 100):
        return {
            "status": 400,
            "error_code": "bad_request",
            "payload": None,
            "candidate_count": 0,
        }
    range_prefix = "" if canonical == "" else canonical + "/"
    dir_paths = view.dir_paths_sorted
    lo = 0
    hi = len(dir_paths)
    probes = 0
    while lo < hi:
        mid = (lo + hi) // 2
        probes += 1
        if dir_paths[mid] < range_prefix:
            lo = mid + 1
        else:
            hi = mid
    entries: list[dict[str, Any]] = []
    sequential = 0
    truncated = False
    index = lo
    while index < len(dir_paths):
        sequential += 1
        path = dir_paths[index]
        if not path.startswith(range_prefix):
            break
        if len(entries) == limit:
            truncated = True
            break
        entries.append({"path": path})
        index += 1
    work = {
        "algorithm": "sorted_directory_paths_prefix_binary_search",
        "binary_search_probes": probes,
        "sequential_paths_checked": sequential,
        "paths_accessed": probes + sequential,
        "entries_returned": len(entries),
    }
    payload = {
        "snapshot_id": pin,
        "directory": canonical,
        "limit": limit,
        "entries": entries,
        "truncated": truncated,
        "work": work,
    }
    total = sum(1 for p in dir_paths if p.startswith(range_prefix))
    return {
        "status": 200,
        "error_code": None,
        "payload": payload,
        "candidate_count": total,
    }


def file_oracle(
    view: CorpusView, params: dict[str, Any], pin: str
) -> dict[str, Any]:
    path = str(params.get("path", ""))
    entry = view.by_path.get(path)
    if entry is None:
        return {
            "status": 404,
            "error_code": "not_found",
            "payload": None,
            "candidate_count": 0,
        }
    text = entry.get("text", "")
    all_lines = text.split("\n")
    start = int(params.get("start_line", 0))
    if start > len(all_lines):
        return {
            "status": 400,
            "error_code": "bad_request",
            "payload": None,
            "candidate_count": 0,
        }
    end = int(params.get("end_line", start + 2000))
    if end < start:
        return {
            "status": 400,
            "error_code": "bad_request",
            "payload": None,
            "candidate_count": 0,
        }
    want_end = min(end, start + 5000, len(all_lines))
    lines = all_lines[start:want_end]
    payload = {
        "snapshot_id": pin,
        "path": path,
        "lang": entry["lang"],
        "encoding": "utf-8-lossy",
        "start_line": start,
        "end_line": want_end,
        "total_lines": len(all_lines),
        "lines": lines,
    }
    return {
        "status": 200,
        "error_code": None,
        "payload": payload,
        "candidate_count": len(all_lines),
    }


def basename_oracle(
    view: CorpusView, params: dict[str, Any], pin: str
) -> dict[str, Any]:
    basename = str(params.get("basename", ""))
    limit = int(params.get("limit", 20))
    matches = [
        view.by_path[p]
        for p in view.paths_sorted
        if p.rsplit("/", 1)[-1] == basename
    ]
    truncated = len(matches) > limit
    page = [view.file_row(e) for e in matches[:limit]]
    payload = {
        "snapshot_id": pin,
        "basename": basename,
        "limit": limit,
        "files": page,
        "truncated": truncated,
    }
    return {
        "status": 200,
        "error_code": None,
        "payload": payload,
        "candidate_count": len(matches),
    }


def basename_prefix_oracle(
    view: CorpusView, params: dict[str, Any], pin: str
) -> dict[str, Any]:
    prefix = str(params.get("prefix", ""))
    limit = int(params.get("limit", 20))
    matches = [
        view.by_path[p]
        for p in view.paths_sorted
        if p.rsplit("/", 1)[-1].startswith(prefix)
    ]
    matches.sort(
        key=lambda e: (
            e["path"].rsplit("/", 1)[-1].encode("utf-8"),
            e["path"].encode("utf-8"),
        )
    )
    truncated = len(matches) > limit
    page = [view.file_row(e) for e in matches[:limit]]
    payload = {
        "snapshot_id": pin,
        "prefix": prefix,
        "limit": limit,
        "files": page,
        "truncated": truncated,
    }
    return {
        "status": 200,
        "error_code": None,
        "payload": payload,
        "candidate_count": len(matches),
    }


def files_prefix_oracle(
    view: CorpusView, params: dict[str, Any], pin: str
) -> dict[str, Any]:
    prefix = str(params.get("prefix", ""))
    limit = int(params.get("limit", 20))
    raw_cursor = params.get("cursor")
    after = None
    if raw_cursor is not None:
        cursor = decode_file_prefix_cursor(str(raw_cursor))
        if cursor["snapshot_id"] != pin:
            fail("oracle_invalid", "cursor snapshot mismatch")
        if cursor["prefix"] != prefix:
            fail("oracle_invalid", "cursor prefix mismatch")
        after = cursor["last_path"]
    paths = view.paths_sorted
    lo = 0
    hi = len(paths)
    probes = 0
    while lo < hi:
        mid = (lo + hi) // 2
        probes += 1
        path = paths[mid]
        before = path <= after if after is not None else path < prefix
        if before:
            lo = mid + 1
        else:
            hi = mid
    entries: list[dict[str, Any]] = []
    sequential = 0
    truncated = False
    index = lo
    while index < len(paths):
        sequential += 1
        path = paths[index]
        if not path.startswith(prefix):
            break
        if len(entries) == limit:
            truncated = True
            break
        entries.append(view.file_row(view.by_path[path]))
        index += 1
    next_cursor = None
    if truncated:
        next_cursor = encode_file_prefix_cursor(
            {
                "v": 1,
                "snapshot_id": pin,
                "prefix": prefix,
                "last_path": entries[-1]["path"],
            }
        )
    work = {
        "algorithm": "sorted_path_prefix_binary_search",
        "binary_search_probes": probes,
        "sequential_paths_checked": sequential,
        "paths_accessed": probes + sequential,
        "entries_returned": len(entries),
        "metadata_rows_read": 0,
    }
    payload = {
        "snapshot_id": pin,
        "prefix": prefix,
        "files": entries,
        "next_cursor": next_cursor,
        "truncated": truncated,
        "complete": not truncated,
        "work": work,
    }
    total = sum(1 for p in paths if p.startswith(prefix))
    return {
        "status": 200,
        "error_code": None,
        "payload": payload,
        "candidate_count": total,
    }


def _ascii_lower(text: str) -> str:
    return "".join(
        chr(ord(c) + 32) if "A" <= c <= "Z" else c for c in text
    )


def legacy_files_oracle(
    view: CorpusView, params: dict[str, Any], pin: str
) -> dict[str, Any]:
    needle = str(params.get("path", ""))
    limit = max(1, min(500, int(params.get("limit", 100))))
    offset = int(params.get("offset", 0))
    if offset < 0 or offset > 10000:
        return {
            "status": 400,
            "error_code": "bad_request",
            "payload": None,
            "candidate_count": 0,
        }
    lower_needle = _ascii_lower(needle)
    matches = [
        view.by_path[p]
        for p in view.paths_sorted
        if lower_needle in _ascii_lower(p)
    ]
    fetch = limit + offset + 1
    fetched = matches[:fetch]
    page_entries = fetched[offset : offset + limit]
    files = [view.file_row(e) for e in page_entries]
    has_more = len(fetched) > offset + len(files)
    next_offset = None
    if has_more and len(files) > 0 and offset + len(files) <= 10000:
        next_offset = offset + len(files)
    payload = {
        "snapshot_id": pin,
        "files": files,
        "next_offset": next_offset,
        "complete": not has_more,
    }
    return {
        "status": 200,
        "error_code": None,
        "payload": payload,
        "candidate_count": len(matches),
    }


def oracle_for_query(
    view: CorpusView, route: str, params: dict[str, Any], pin: str
) -> dict[str, Any]:
    if route == ROUTE_TREE:
        return tree_oracle(view, params, pin)
    if route == ROUTE_TREE_DESC:
        return tree_descendants_oracle(view, params, pin)
    if route == ROUTE_FILE:
        return file_oracle(view, params, pin)
    if route == ROUTE_BASENAME:
        return basename_oracle(view, params, pin)
    if route == ROUTE_BASENAME_PREFIX:
        return basename_prefix_oracle(view, params, pin)
    if route == ROUTE_FILES_PREFIX:
        return files_prefix_oracle(view, params, pin)
    if route == ROUTE_FILES_LEGACY:
        return legacy_files_oracle(view, params, pin)
    fail("oracle_invalid", f"unsupported route {route}")


def work_availability(route: str, candidate_count: int) -> dict[str, Any]:
    if route in (ROUTE_FILES_PREFIX, ROUTE_TREE_DESC):
        return {
            "available": True,
            "reason": "",
            "source": "response.work",
            "oracle_candidate_count": candidate_count,
        }
    return {
        "available": False,
        "reason": "route response does not expose query work counters",
        "source": "unavailable",
        "oracle_candidate_count": candidate_count,
    }


def response_metrics(
    route: str, status: int, payload: Any
) -> dict[str, Any]:
    if status != 200 or not isinstance(payload, dict):
        return {
            "outcome": "error",
            "result_count": 0,
            "partial": False,
            "empty": False,
            "truncated": None,
            "complete": None,
            "next_cursor_present": None,
            "work": None,
        }
    if route in (ROUTE_TREE,):
        result_count = len(payload.get("entries", []))
    elif route == ROUTE_TREE_DESC:
        result_count = len(payload.get("entries", []))
    elif route == ROUTE_FILE:
        result_count = len(payload.get("lines", []))
    else:
        result_count = len(payload.get("files", []))
    truncated = payload.get("truncated") if "truncated" in payload else None
    complete = payload.get("complete") if "complete" in payload else None
    partial = bool(truncated is True or complete is False)
    next_cursor_present = (
        payload.get("next_cursor") is not None
        if "next_cursor" in payload
        else None
    )
    work = payload.get("work") if "work" in payload else None
    return {
        "outcome": "partial" if partial else "success",
        "result_count": result_count,
        "partial": partial,
        "empty": result_count == 0,
        "truncated": truncated,
        "complete": complete,
        "next_cursor_present": next_cursor_present,
        "work": work,
    }


def oracle_public_fields(expected: dict[str, Any], route: str) -> dict[str, Any]:
    status = expected["status"]
    payload = expected.get("payload")
    if status == 200:
        metrics = response_metrics(route, status, payload)
        payload_sha = canonical_digest(payload)
    else:
        metrics = response_metrics(route, status, None)
        payload_sha = None
    return {
        "expected_status": status,
        "expected_code": expected.get("error_code"),
        "expected_payload_sha256": payload_sha,
        "expected_result_count": metrics["result_count"],
        "expected_partial": metrics["partial"],
        "expected_empty": metrics["empty"],
        "expected_truncated": metrics["truncated"],
        "expected_complete": metrics["complete"],
        "expected_next_cursor_present": metrics["next_cursor_present"],
        "candidate_count": expected["candidate_count"],
        "work_availability": work_availability(route, expected["candidate_count"]),
    }


# ---------------------------------------------------------------------------
# Fixed query manifests
# ---------------------------------------------------------------------------


def spec(
    query_id: str,
    route: str,
    variant: str,
    category: str,
    tags: list[str],
    params: dict[str, Any],
    chain: dict[str, Any] | None = None,
) -> dict[str, Any]:
    item = {
        "query_id": query_id,
        "route": route,
        "variant": variant,
        "category": category,
        "tags": tags,
        "params": params,
    }
    if chain is not None:
        item["_chain"] = chain
    return item


def synthetic_query_specs() -> list[dict[str, Any]]:
    deep_prefix_dir = "deep/l01/l02/l03/l04/l05/l06/l07/l08/l09/l10/l11"
    deep_leaf = "deep/l01/l02/l03/l04/l05/l06/l07/l08/l09/l10/l11/l12/leaf.c"
    return [
        spec("s-tree-legacy-root", ROUTE_TREE, "legacy_direct_children", "high_frequency",
             ["tree", "legacy", "direct_children"], {"path": "", "depth": 1}),
        spec("s-tree-legacy-fanout", ROUTE_TREE, "legacy_direct_children", "high_fanout",
             ["tree", "legacy", "high_fanout"], {"path": "fanout", "depth": 1}),
        spec("s-tree-legacy-deep", ROUTE_TREE, "legacy_direct_children", "deep_directory",
             ["tree", "legacy", "deep_directory"], {"path": deep_prefix_dir, "depth": 1}),
        spec("s-tree-legacy-rare", ROUTE_TREE, "legacy_direct_children", "rare",
             ["tree", "legacy"], {"path": "case", "depth": 1}),
        spec("s-tree-legacy-nohit", ROUTE_TREE, "legacy_direct_children", "no_hit",
             ["tree", "legacy", "no_hit"], {"path": "no_such_dir", "depth": 1}),
        spec("s-tree-page-root", ROUTE_TREE, "paginated_chain_page1", "high_frequency",
             ["tree", "pagination", "cursor", "high_frequency"],
             {"path": "", "limit": 5},
             chain={"kind": "tree_cursor", "cont_params": {"path": "", "limit": 5}}),
        spec("s-tree-page-fanout", ROUTE_TREE, "paginated_single", "high_fanout",
             ["tree", "pagination", "high_fanout"], {"path": "fanout", "limit": 20}),
        spec("s-tree-page-nohit", ROUTE_TREE, "paginated_no_hit", "no_hit",
             ["tree", "pagination", "no_hit"], {"path": "no_such_dir", "limit": 5}),
        spec("s-desc-root", ROUTE_TREE_DESC, "top_k", "high_frequency",
             ["tree_descendants", "high_frequency"], {"directory": "", "limit": 20}),
        spec("s-desc-deep", ROUTE_TREE_DESC, "top_k", "deep_directory",
             ["tree_descendants", "deep_directory"], {"directory": "deep", "limit": 20}),
        spec("s-desc-alias", ROUTE_TREE_DESC, "alias", "deep_directory",
             ["tree_descendants", "deep_directory", "alias"],
             {"directory": "./deep//l01/../l01", "limit": 20}),
        spec("s-desc-leaf", ROUTE_TREE_DESC, "leaf", "rare",
             ["tree_descendants", "leaf"], {"directory": "prefix/alpha", "limit": 20}),
        spec("s-desc-nohit", ROUTE_TREE_DESC, "no_hit", "no_hit",
             ["tree_descendants", "no_hit"], {"directory": "no_such_dir", "limit": 20}),
        spec("s-file-space", ROUTE_FILE, "bounded_window", "unicode_space_pct_plus",
             ["file", "window", "space"], {"path": "special/space dir/a b.c", "start_line": 0, "end_line": 4}),
        spec("s-file-plus", ROUTE_FILE, "bounded_window", "unicode_space_pct_plus",
             ["file", "window", "literal_plus"], {"path": "special/plus/a+b.c", "start_line": 1, "end_line": 5}),
        spec("s-file-pct", ROUTE_FILE, "bounded_window", "unicode_space_pct_plus",
             ["file", "window", "literal_percent"], {"path": "special/pct/100%_x.c", "start_line": 0, "end_line": 3}),
        spec("s-file-unicode", ROUTE_FILE, "bounded_window", "nfc",
             ["file", "window", "nfc", "unicode"], {"path": "unicode/nfc/caf\u00e9.c", "start_line": 0, "end_line": 4}),
        spec("s-file-deep", ROUTE_FILE, "bounded_window", "deep_directory",
             ["file", "window", "deep_directory"], {"path": deep_leaf, "start_line": 0, "end_line": 3}),
        spec("s-file-missing", ROUTE_FILE, "bounded_window_missing", "no_hit",
             ["file", "window", "no_hit"], {"path": "no/such/file.c", "start_line": 0, "end_line": 3}),
        spec("s-base-shared-k20", ROUTE_BASENAME, "exact_top_k", "high_frequency",
             ["basename", "same_basename", "high_frequency"], {"basename": "shared.c", "limit": 20}),
        spec("s-base-shared-k100", ROUTE_BASENAME, "exact_top_k", "high_frequency",
             ["basename", "same_basename", "high_frequency"], {"basename": "shared.c", "limit": 100}),
        spec("s-base-dup", ROUTE_BASENAME, "exact_top_k", "same_basename",
             ["basename", "same_basename", "rare"], {"basename": "dup.c", "limit": 20}),
        spec("s-base-root", ROUTE_BASENAME, "exact_top_k", "rare",
             ["basename", "rare"], {"basename": "root.c", "limit": 20}),
        spec("s-base-case", ROUTE_BASENAME, "exact_top_k", "case",
             ["basename", "case"], {"basename": "file.c", "limit": 20}),
        spec("s-base-nfc", ROUTE_BASENAME, "exact_top_k", "nfc",
             ["basename", "nfc"], {"basename": "caf\u00e9.c", "limit": 20}),
        spec("s-base-nfd", ROUTE_BASENAME, "exact_top_k", "nfd",
             ["basename", "nfd"], {"basename": "cafe\u0301.c", "limit": 20}),
        spec("s-base-pct", ROUTE_BASENAME, "exact_top_k", "unicode_space_pct_plus",
             ["basename", "literal_percent"], {"basename": "100%_x.c", "limit": 20}),
        spec("s-base-plus", ROUTE_BASENAME, "exact_top_k", "unicode_space_pct_plus",
             ["basename", "literal_plus"], {"basename": "a+b.c", "limit": 20}),
        spec("s-base-space", ROUTE_BASENAME, "exact_top_k", "unicode_space_pct_plus",
             ["basename", "space"], {"basename": "a b.c", "limit": 20}),
        spec("s-base-nohit", ROUTE_BASENAME, "exact_top_k", "no_hit",
             ["basename", "no_hit"], {"basename": "zzz_absent.c", "limit": 20}),
        spec("s-bpref-shared", ROUTE_BASENAME_PREFIX, "top_k", "high_frequency",
             ["basename_prefix", "high_frequency"], {"prefix": "shared", "limit": 20}),
        spec("s-bpref-dup", ROUTE_BASENAME_PREFIX, "top_k", "rare",
             ["basename_prefix", "rare"], {"prefix": "dup", "limit": 20}),
        spec("s-bpref-case", ROUTE_BASENAME_PREFIX, "top_k", "case",
             ["basename_prefix", "case"], {"prefix": "File", "limit": 20}),
        spec("s-bpref-nfc", ROUTE_BASENAME_PREFIX, "top_k", "nfc",
             ["basename_prefix", "nfc"], {"prefix": "caf\u00e9", "limit": 20}),
        spec("s-bpref-nfd", ROUTE_BASENAME_PREFIX, "top_k", "nfd",
             ["basename_prefix", "nfd"], {"prefix": "cafe\u0301", "limit": 20}),
        spec("s-bpref-pct", ROUTE_BASENAME_PREFIX, "top_k", "unicode_space_pct_plus",
             ["basename_prefix", "literal_percent"], {"prefix": "100%", "limit": 20}),
        spec("s-bpref-plus", ROUTE_BASENAME_PREFIX, "top_k", "unicode_space_pct_plus",
             ["basename_prefix", "literal_plus"], {"prefix": "a+", "limit": 20}),
        spec("s-bpref-space", ROUTE_BASENAME_PREFIX, "top_k", "unicode_space_pct_plus",
             ["basename_prefix", "space"], {"prefix": "a ", "limit": 20}),
        spec("s-bpref-chinese", ROUTE_BASENAME_PREFIX, "top_k", "unicode_space_pct_plus",
             ["basename_prefix", "unicode"], {"prefix": "\u6587", "limit": 20}),
        spec("s-bpref-substring-neg", ROUTE_BASENAME_PREFIX, "not_prefix", "no_hit",
             ["basename_prefix", "no_hit", "substring_prefix_disambiguation"],
             {"prefix": "hared", "limit": 20}),
        spec("s-bpref-nohit", ROUTE_BASENAME_PREFIX, "top_k", "no_hit",
             ["basename_prefix", "no_hit"], {"prefix": "zzz_absent", "limit": 20}),
        spec("s-prefix-chain", ROUTE_FILES_PREFIX, "keyset_chain_page1", "rare",
             ["files_prefix", "keyset", "cursor"],
             {"prefix": "prefix/alpha/", "limit": 1},
             chain={"kind": "files_prefix_cursor",
                    "cont_params": {"prefix": "prefix/alpha/", "limit": 1}}),
        spec("s-prefix-src-high", ROUTE_FILES_PREFIX, "keyset_first", "high_frequency",
             ["files_prefix", "keyset", "high_frequency"], {"prefix": "src/", "limit": 20}),
        spec("s-prefix-fanout-k100", ROUTE_FILES_PREFIX, "keyset_first", "high_fanout",
             ["files_prefix", "keyset", "high_fanout"], {"prefix": "fanout/", "limit": 100}),
        spec("s-prefix-root-rare", ROUTE_FILES_PREFIX, "keyset_first", "rare",
             ["files_prefix", "keyset", "rare"], {"prefix": "root", "limit": 20}),
        spec("s-prefix-space", ROUTE_FILES_PREFIX, "keyset_first", "unicode_space_pct_plus",
             ["files_prefix", "space"], {"prefix": "special/space dir/", "limit": 20}),
        spec("s-prefix-pct", ROUTE_FILES_PREFIX, "keyset_first", "unicode_space_pct_plus",
             ["files_prefix", "literal_percent"], {"prefix": "special/pct/100%", "limit": 20}),
        spec("s-prefix-plus", ROUTE_FILES_PREFIX, "keyset_first", "unicode_space_pct_plus",
             ["files_prefix", "literal_plus"], {"prefix": "special/plus/a+", "limit": 20}),
        spec("s-prefix-nfc", ROUTE_FILES_PREFIX, "keyset_first", "nfc",
             ["files_prefix", "nfc"], {"prefix": "unicode/nfc/", "limit": 20}),
        spec("s-prefix-nfd", ROUTE_FILES_PREFIX, "keyset_first", "nfd",
             ["files_prefix", "nfd"], {"prefix": "unicode/nfd/", "limit": 20}),
        spec("s-prefix-deep", ROUTE_FILES_PREFIX, "keyset_first", "deep_directory",
             ["files_prefix", "deep_directory"], {"prefix": "deep/", "limit": 20}),
        spec("s-prefix-empty", ROUTE_FILES_PREFIX, "keyset_first", "high_frequency",
             ["files_prefix", "empty_prefix", "high_frequency"], {"prefix": "", "limit": 20}),
        spec("s-prefix-nohit", ROUTE_FILES_PREFIX, "keyset_first", "no_hit",
             ["files_prefix", "no_hit"], {"prefix": "zzz/no/such/", "limit": 20}),
        spec("s-prefix-substring-neg", ROUTE_FILES_PREFIX, "not_prefix", "no_hit",
             ["files_prefix", "no_hit", "substring_prefix_disambiguation"],
             {"prefix": "rc/m00/", "limit": 20}),
        spec("s-files-short-a", ROUTE_FILES_LEGACY, "legacy_substring", "high_frequency",
             ["files_legacy", "short_substring", "high_frequency"], {"path": "a", "limit": 100}),
        spec("s-files-shared", ROUTE_FILES_LEGACY, "legacy_substring", "high_frequency",
             ["files_legacy", "high_frequency"], {"path": "shared", "limit": 100}),
        spec("s-files-long-deep", ROUTE_FILES_LEGACY, "legacy_substring", "long_substring",
             ["files_legacy", "long_substring", "deep_directory"],
             {"path": "deep/l1/l2/l3/l4/l5/l6/l7/l8/l9/l10/l11/l12/leaf", "limit": 20}),
        spec("s-files-pct", ROUTE_FILES_LEGACY, "legacy_substring", "unicode_space_pct_plus",
             ["files_legacy", "literal_percent"], {"path": "100%_", "limit": 50}),
        spec("s-files-underscore", ROUTE_FILES_LEGACY, "legacy_substring", "unicode_space_pct_plus",
             ["files_legacy", "literal_underscore"], {"path": "a_b", "limit": 50}),
        spec("s-files-case", ROUTE_FILES_LEGACY, "legacy_substring", "case",
             ["files_legacy", "case", "ascii_case_insensitive"], {"path": "FILE.C", "limit": 50}),
        spec("s-files-nfc", ROUTE_FILES_LEGACY, "legacy_substring", "nfc",
             ["files_legacy", "nfc"], {"path": "caf\u00e9", "limit": 50}),
        spec("s-files-nfd", ROUTE_FILES_LEGACY, "legacy_substring", "nfd",
             ["files_legacy", "nfd"], {"path": "cafe\u0301", "limit": 50}),
        spec("s-files-space", ROUTE_FILES_LEGACY, "legacy_substring", "unicode_space_pct_plus",
             ["files_legacy", "space"], {"path": "space dir", "limit": 50}),
        spec("s-files-plus", ROUTE_FILES_LEGACY, "legacy_substring", "unicode_space_pct_plus",
             ["files_legacy", "literal_plus"], {"path": "a+b", "limit": 50}),
        spec("s-files-chinese", ROUTE_FILES_LEGACY, "legacy_substring", "unicode_space_pct_plus",
             ["files_legacy", "unicode"], {"path": "\u4e2d\u6587", "limit": 50}),
        spec("s-files-offset", ROUTE_FILES_LEGACY, "legacy_substring_offset", "high_frequency",
             ["files_legacy", "offset", "high_frequency"], {"path": "src/", "limit": 20, "offset": 20}),
        spec("s-files-nohit", ROUTE_FILES_LEGACY, "legacy_substring", "no_hit",
             ["files_legacy", "no_hit"], {"path": "zzz_no_such_substring_xyz", "limit": 50}),
    ]


def linux_query_specs() -> list[dict[str, Any]]:
    return [
        spec("l-tree-legacy-root", ROUTE_TREE, "legacy_direct_children", "rare",
             ["tree", "legacy"], {"path": "", "depth": 1}),
        spec("l-tree-legacy-sched", ROUTE_TREE, "legacy_direct_children", "high_frequency",
             ["tree", "legacy", "high_frequency"], {"path": "kernel/sched", "depth": 1}),
        spec("l-tree-legacy-nohit", ROUTE_TREE, "legacy_direct_children", "no_hit",
             ["tree", "legacy", "no_hit"], {"path": "missing", "depth": 1}),
        spec("l-tree-page-chain", ROUTE_TREE, "paginated_chain_page1", "high_frequency",
             ["tree", "pagination", "cursor", "high_frequency"],
             {"path": "kernel/sched", "limit": 4},
             chain={"kind": "tree_cursor",
                    "cont_params": {"path": "kernel/sched", "limit": 4}}),
        spec("l-desc-root", ROUTE_TREE_DESC, "top_k", "high_frequency",
             ["tree_descendants", "high_frequency"], {"directory": "", "limit": 20}),
        spec("l-desc-root-k1", ROUTE_TREE_DESC, "top_k_truncated", "rare",
             ["tree_descendants", "truncated"], {"directory": "", "limit": 1}),
        spec("l-desc-kernel", ROUTE_TREE_DESC, "top_k", "rare",
             ["tree_descendants"], {"directory": "kernel", "limit": 20}),
        spec("l-desc-alias", ROUTE_TREE_DESC, "alias", "rare",
             ["tree_descendants", "alias"], {"directory": "./kernel//sched/..", "limit": 20}),
        spec("l-desc-leaf", ROUTE_TREE_DESC, "leaf", "no_hit",
             ["tree_descendants", "leaf"], {"directory": "kernel/sched", "limit": 20}),
        spec("l-desc-nohit", ROUTE_TREE_DESC, "no_hit", "no_hit",
             ["tree_descendants", "no_hit"], {"directory": "missing", "limit": 20}),
        spec("l-file-pelt-h", ROUTE_FILE, "bounded_window", "high_frequency",
             ["file", "window"], {"path": "kernel/sched/pelt.h", "start_line": 0, "end_line": 5}),
        spec("l-file-pelt-c", ROUTE_FILE, "bounded_window", "rare",
             ["file", "window"], {"path": "kernel/sched/pelt.c", "start_line": 10, "end_line": 25}),
        spec("l-file-sched-pelt-h", ROUTE_FILE, "bounded_window", "rare",
             ["file", "window"], {"path": "kernel/sched/sched-pelt.h", "start_line": 1, "end_line": 4}),
        spec("l-file-missing", ROUTE_FILE, "bounded_window_missing", "no_hit",
             ["file", "window", "no_hit"], {"path": "kernel/sched/missing.c", "start_line": 0, "end_line": 3}),
        spec("l-base-pelt-h", ROUTE_BASENAME, "exact_top_k", "rare",
             ["basename"], {"basename": "pelt.h", "limit": 20}),
        spec("l-base-sched-pelt", ROUTE_BASENAME, "exact_top_k", "rare",
             ["basename"], {"basename": "sched-pelt.h", "limit": 20}),
        spec("l-base-nohit", ROUTE_BASENAME, "exact_top_k", "no_hit",
             ["basename", "no_hit"], {"basename": "missing.c", "limit": 20}),
        spec("l-bpref-pelt", ROUTE_BASENAME_PREFIX, "top_k", "rare",
             ["basename_prefix"], {"prefix": "pelt", "limit": 20}),
        spec("l-bpref-sched", ROUTE_BASENAME_PREFIX, "top_k", "rare",
             ["basename_prefix"], {"prefix": "sched", "limit": 20}),
        spec("l-bpref-substring-neg", ROUTE_BASENAME_PREFIX, "not_prefix", "no_hit",
             ["basename_prefix", "no_hit", "substring_prefix_disambiguation"],
             {"prefix": "elt", "limit": 20}),
        spec("l-bpref-nohit", ROUTE_BASENAME_PREFIX, "top_k", "no_hit",
             ["basename_prefix", "no_hit"], {"prefix": "zzz", "limit": 20}),
        spec("l-prefix-chain", ROUTE_FILES_PREFIX, "keyset_chain_page1", "rare",
             ["files_prefix", "keyset", "cursor"],
             {"prefix": "kernel/sched/pelt", "limit": 1},
             chain={"kind": "files_prefix_cursor",
                    "cont_params": {"prefix": "kernel/sched/pelt", "limit": 1}}),
        spec("l-prefix-sched", ROUTE_FILES_PREFIX, "keyset_first", "high_frequency",
             ["files_prefix", "high_frequency"], {"prefix": "kernel/sched/", "limit": 3}),
        spec("l-prefix-fair", ROUTE_FILES_PREFIX, "keyset_first", "rare",
             ["files_prefix", "rare"], {"prefix": "kernel/sched/fair", "limit": 20}),
        spec("l-prefix-nohit", ROUTE_FILES_PREFIX, "keyset_first", "no_hit",
             ["files_prefix", "no_hit"], {"prefix": "zzz/", "limit": 20}),
        spec("l-files-substr-high", ROUTE_FILES_LEGACY, "legacy_substring", "high_frequency",
             ["files_legacy", "high_frequency"], {"path": "kernel/sched", "limit": 100}),
        spec("l-files-substr-fair", ROUTE_FILES_LEGACY, "legacy_substring", "rare",
             ["files_legacy", "rare"], {"path": "fair.c", "limit": 20}),
        spec("l-files-substr-pelt", ROUTE_FILES_LEGACY, "legacy_substring", "rare",
             ["files_legacy"], {"path": "pelt", "limit": 20}),
        spec("l-files-nohit", ROUTE_FILES_LEGACY, "legacy_substring", "no_hit",
             ["files_legacy", "no_hit"], {"path": "zzz_no_such", "limit": 20}),
    ]


def smoke_query_specs() -> list[dict[str, Any]]:
    return [
        # Generation A queries.
        spec("a-tree-legacy-root", ROUTE_TREE, "legacy_direct_children", "high_frequency",
             ["tree", "legacy", "generation_a"], {"path": "", "depth": 1}),
        spec("a-tree-legacy-fanout", ROUTE_TREE, "legacy_direct_children", "high_fanout",
             ["tree", "legacy", "high_fanout", "generation_a"], {"path": "fanout", "depth": 1}),
        spec("a-tree-legacy-nohit", ROUTE_TREE, "legacy_direct_children", "no_hit",
             ["tree", "legacy", "no_hit", "generation_a"], {"path": "missing", "depth": 1}),
        spec("a-tree-page-chain", ROUTE_TREE, "paginated_chain_page1", "high_frequency",
             ["tree", "pagination", "cursor", "generation_a"],
             {"path": "", "limit": 6},
             chain={"kind": "tree_cursor", "cont_params": {"path": "", "limit": 6}}),
        spec("a-desc-root", ROUTE_TREE_DESC, "top_k", "high_frequency",
             ["tree_descendants", "generation_a"], {"directory": "", "limit": 5}),
        spec("a-desc-deep", ROUTE_TREE_DESC, "top_k", "deep_directory",
             ["tree_descendants", "deep_directory", "generation_a"], {"directory": "deep", "limit": 20}),
        spec("a-desc-leaf", ROUTE_TREE_DESC, "leaf", "rare",
             ["tree_descendants", "generation_a"], {"directory": "prefix/alpha", "limit": 20}),
        spec("a-desc-nohit", ROUTE_TREE_DESC, "no_hit", "no_hit",
             ["tree_descendants", "no_hit", "generation_a"], {"directory": "missing", "limit": 20}),
        spec("a-file-same-path", ROUTE_FILE, "bounded_window", "same_path",
             ["file", "window", "same_path", "generation_a"],
             {"path": "same_path.c", "start_line": 0, "end_line": 4}),
        spec("a-file-space", ROUTE_FILE, "bounded_window", "unicode_space_pct_plus",
             ["file", "window", "space", "generation_a"],
             {"path": "special/space dir/a b.c", "start_line": 0, "end_line": 4}),
        spec("a-file-missing", ROUTE_FILE, "bounded_window_missing", "no_hit",
             ["file", "window", "no_hit", "generation_a"],
             {"path": "no/such/file.c", "start_line": 0, "end_line": 3}),
        spec("a-base-dup", ROUTE_BASENAME, "exact_top_k", "same_basename",
             ["basename", "same_basename", "generation_a"], {"basename": "dup.c", "limit": 20}),
        spec("a-base-shared", ROUTE_BASENAME, "exact_top_k", "rare",
             ["basename", "generation_a"], {"basename": "shared.c", "limit": 20}),
        spec("a-base-case", ROUTE_BASENAME, "exact_top_k", "case",
             ["basename", "case", "generation_a"], {"basename": "file.c", "limit": 20}),
        spec("a-base-nfc", ROUTE_BASENAME, "exact_top_k", "nfc",
             ["basename", "nfc", "generation_a"], {"basename": "caf\u00e9.c", "limit": 20}),
        spec("a-base-nfd", ROUTE_BASENAME, "exact_top_k", "nfd",
             ["basename", "nfd", "generation_a"], {"basename": "cafe\u0301.c", "limit": 20}),
        spec("a-base-pct", ROUTE_BASENAME, "exact_top_k", "unicode_space_pct_plus",
             ["basename", "literal_percent", "generation_a"], {"basename": "100%_x.c", "limit": 20}),
        spec("a-base-plus", ROUTE_BASENAME, "exact_top_k", "unicode_space_pct_plus",
             ["basename", "literal_plus", "generation_a"], {"basename": "a+b.c", "limit": 20}),
        spec("a-base-space", ROUTE_BASENAME, "exact_top_k", "unicode_space_pct_plus",
             ["basename", "space", "generation_a"], {"basename": "a b.c", "limit": 20}),
        spec("a-base-nohit", ROUTE_BASENAME, "exact_top_k", "no_hit",
             ["basename", "no_hit", "generation_a"], {"basename": "zzz_absent.c", "limit": 20}),
        spec("a-bpref-dup", ROUTE_BASENAME_PREFIX, "top_k", "same_basename",
             ["basename_prefix", "generation_a"], {"prefix": "dup", "limit": 20}),
        spec("a-bpref-case", ROUTE_BASENAME_PREFIX, "top_k", "case",
             ["basename_prefix", "case", "generation_a"], {"prefix": "File", "limit": 20}),
        spec("a-bpref-nfc", ROUTE_BASENAME_PREFIX, "top_k", "nfc",
             ["basename_prefix", "nfc", "generation_a"], {"prefix": "caf\u00e9", "limit": 20}),
        spec("a-bpref-nfd", ROUTE_BASENAME_PREFIX, "top_k", "nfd",
             ["basename_prefix", "nfd", "generation_a"], {"prefix": "cafe\u0301", "limit": 20}),
        spec("a-bpref-pct", ROUTE_BASENAME_PREFIX, "top_k", "unicode_space_pct_plus",
             ["basename_prefix", "literal_percent", "generation_a"], {"prefix": "100%", "limit": 20}),
        spec("a-bpref-plus", ROUTE_BASENAME_PREFIX, "top_k", "unicode_space_pct_plus",
             ["basename_prefix", "literal_plus", "generation_a"], {"prefix": "a+", "limit": 20}),
        spec("a-bpref-space", ROUTE_BASENAME_PREFIX, "top_k", "unicode_space_pct_plus",
             ["basename_prefix", "space", "generation_a"], {"prefix": "a ", "limit": 20}),
        spec("a-bpref-substring-neg", ROUTE_BASENAME_PREFIX, "not_prefix", "no_hit",
             ["basename_prefix", "no_hit", "substring_prefix_disambiguation", "generation_a"],
             {"prefix": "hared", "limit": 20}),
        spec("a-bpref-nohit", ROUTE_BASENAME_PREFIX, "top_k", "no_hit",
             ["basename_prefix", "no_hit", "generation_a"], {"prefix": "zzz_absent", "limit": 20}),
        spec("a-prefix-chain", ROUTE_FILES_PREFIX, "keyset_chain_page1", "rare",
             ["files_prefix", "keyset", "cursor", "generation_a"],
             {"prefix": "prefix/alpha/", "limit": 1},
             chain={"kind": "files_prefix_cursor",
                    "cont_params": {"prefix": "prefix/alpha/", "limit": 1}}),
        spec("a-prefix-fanout", ROUTE_FILES_PREFIX, "keyset_first", "high_fanout",
             ["files_prefix", "keyset", "high_fanout", "generation_a"], {"prefix": "fanout/", "limit": 20}),
        spec("a-prefix-space", ROUTE_FILES_PREFIX, "keyset_first", "unicode_space_pct_plus",
             ["files_prefix", "space", "generation_a"], {"prefix": "special/space dir/", "limit": 20}),
        spec("a-prefix-pct", ROUTE_FILES_PREFIX, "keyset_first", "unicode_space_pct_plus",
             ["files_prefix", "literal_percent", "generation_a"], {"prefix": "special/pct/100%", "limit": 20}),
        spec("a-prefix-nfc", ROUTE_FILES_PREFIX, "keyset_first", "nfc",
             ["files_prefix", "nfc", "generation_a"], {"prefix": "unicode/nfc/", "limit": 20}),
        spec("a-prefix-nohit", ROUTE_FILES_PREFIX, "keyset_first", "no_hit",
             ["files_prefix", "no_hit", "generation_a"], {"prefix": "zzz/no/such/", "limit": 20}),
        spec("a-prefix-substring-neg", ROUTE_FILES_PREFIX, "not_prefix", "no_hit",
             ["files_prefix", "no_hit", "substring_prefix_disambiguation", "generation_a"],
             {"prefix": "refix/alpha/", "limit": 20}),
        spec("a-prefix-rename", ROUTE_FILES_PREFIX, "keyset_first", "rename_before",
             ["files_prefix", "rename_before", "cross_generation", "generation_a"],
             {"prefix": "rename/", "limit": 20}),
        spec("a-files-shared", ROUTE_FILES_LEGACY, "legacy_substring", "high_frequency",
             ["files_legacy", "generation_a"], {"path": "shared", "limit": 100}),
        spec("a-files-pct", ROUTE_FILES_LEGACY, "legacy_substring", "unicode_space_pct_plus",
             ["files_legacy", "literal_percent", "generation_a"], {"path": "100%_", "limit": 50}),
        spec("a-files-underscore", ROUTE_FILES_LEGACY, "legacy_substring", "unicode_space_pct_plus",
             ["files_legacy", "literal_underscore", "generation_a"], {"path": "a_b", "limit": 50}),
        spec("a-files-case", ROUTE_FILES_LEGACY, "legacy_substring", "case",
             ["files_legacy", "case", "generation_a"], {"path": "FILE.C", "limit": 50}),
        spec("a-files-nfc", ROUTE_FILES_LEGACY, "legacy_substring", "nfc",
             ["files_legacy", "nfc", "generation_a"], {"path": "caf\u00e9", "limit": 50}),
        spec("a-files-nfd", ROUTE_FILES_LEGACY, "legacy_substring", "nfd",
             ["files_legacy", "nfd", "generation_a"], {"path": "cafe\u0301", "limit": 50}),
        spec("a-files-space", ROUTE_FILES_LEGACY, "legacy_substring", "unicode_space_pct_plus",
             ["files_legacy", "space", "generation_a"], {"path": "space dir", "limit": 50}),
        spec("a-files-plus", ROUTE_FILES_LEGACY, "legacy_substring", "unicode_space_pct_plus",
             ["files_legacy", "literal_plus", "generation_a"], {"path": "a+b", "limit": 50}),
        spec("a-files-long-deep", ROUTE_FILES_LEGACY, "legacy_substring", "deep_directory",
             ["files_legacy", "deep_directory", "generation_a"],
             {"path": "deep/l1/l2/l3/leaf", "limit": 20}),
        spec("a-files-nohit", ROUTE_FILES_LEGACY, "legacy_substring", "no_hit",
             ["files_legacy", "no_hit", "generation_a"], {"path": "zzz_no_such", "limit": 50}),
        # Generation B queries: rename before/after + same-path changed metadata/content.
        spec("b-tree-legacy-root", ROUTE_TREE, "legacy_direct_children", "high_frequency",
             ["tree", "legacy", "generation_b"], {"path": "", "depth": 1}),
        spec("b-tree-legacy-added", ROUTE_TREE, "legacy_direct_children", "rare",
             ["tree", "legacy", "generation_b"], {"path": "added", "depth": 1}),
        spec("b-desc-root", ROUTE_TREE_DESC, "top_k", "high_frequency",
             ["tree_descendants", "generation_b"], {"directory": "", "limit": 5}),
        spec("b-desc-nohit", ROUTE_TREE_DESC, "no_hit", "no_hit",
             ["tree_descendants", "no_hit", "generation_b"], {"directory": "missing", "limit": 20}),
        spec("b-file-same-path", ROUTE_FILE, "bounded_window", "same_path",
             ["file", "window", "same_path", "cross_generation", "generation_b"],
             {"path": "same_path.c", "start_line": 0, "end_line": 5}),
        spec("b-file-renamed-new", ROUTE_FILE, "bounded_window", "rename_after",
             ["file", "window", "rename_after", "cross_generation", "generation_b"],
             {"path": "rename/new_name.c", "start_line": 0, "end_line": 3}),
        spec("b-base-renamed-old", ROUTE_BASENAME, "exact_top_k", "rename_before",
             ["basename", "rename_before", "cross_generation", "generation_b"],
             {"basename": "old_name.c", "limit": 20}),
        spec("b-base-renamed-new", ROUTE_BASENAME, "exact_top_k", "rename_after",
             ["basename", "rename_after", "cross_generation", "generation_b"],
             {"basename": "new_name.c", "limit": 20}),
        spec("b-bpref-renamed-new", ROUTE_BASENAME_PREFIX, "top_k", "rename_after",
             ["basename_prefix", "rename_after", "cross_generation", "generation_b"],
             {"prefix": "new_", "limit": 20}),
        spec("b-prefix-chain", ROUTE_FILES_PREFIX, "keyset_chain_page1", "rare",
             ["files_prefix", "keyset", "cursor", "generation_b"],
             {"prefix": "prefix/alpha/", "limit": 1},
             chain={"kind": "files_prefix_cursor",
                    "cont_params": {"prefix": "prefix/alpha/", "limit": 1}}),
        spec("b-prefix-rename", ROUTE_FILES_PREFIX, "keyset_first", "rename_after",
             ["files_prefix", "rename_after", "cross_generation", "generation_b"],
             {"prefix": "rename/", "limit": 20}),
        spec("b-prefix-added", ROUTE_FILES_PREFIX, "keyset_first", "rare",
             ["files_prefix", "generation_b"], {"prefix": "added/", "limit": 20}),
        spec("b-files-rename", ROUTE_FILES_LEGACY, "legacy_substring", "rename_after",
             ["files_legacy", "rename_after", "cross_generation", "generation_b"],
             {"path": "rename/", "limit": 20}),
        spec("b-files-nohit", ROUTE_FILES_LEGACY, "legacy_substring", "no_hit",
             ["files_legacy", "no_hit", "generation_b"], {"path": "zzz_no_such", "limit": 50}),
    ]


def fixture_specs(
    fixture_kind: str, generation_label: str
) -> list[dict[str, Any]]:
    if fixture_kind == KIND_SYNTHETIC:
        return synthetic_query_specs()
    if fixture_kind == KIND_LINUX:
        return linux_query_specs()
    if fixture_kind == KIND_SMOKE:
        if generation_label == "A":
            return [s for s in smoke_query_specs() if s["query_id"].startswith("a-")]
        return [s for s in smoke_query_specs() if s["query_id"].startswith("b-")]
    fail("fixture_invalid", f"unknown fixture kind {fixture_kind}")


def expand_manifest_and_oracles(
    entries: list[dict[str, Any]],
    specs: list[dict[str, Any]],
    pin: str,
    generation_label: str,
) -> tuple[list[dict[str, Any]], list[dict[str, Any]], dict[str, dict[str, Any]]]:
    view = CorpusView(entries)
    manifest_queries: list[dict[str, Any]] = []
    results: list[dict[str, Any]] = []
    expected_by_id: dict[str, dict[str, Any]] = {}
    prefix = ""

    def add_query(
        raw_spec: dict[str, Any],
        params: dict[str, Any],
        query_id: str,
        extra_result: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        full_params = dict(params)
        full_params["snapshot_id"] = pin
        expected = oracle_for_query(view, raw_spec["route"], full_params, pin)
        manifest_item = {
            "query_id": query_id,
            "route": raw_spec["route"],
            "variant": raw_spec["variant"],
            "category": raw_spec["category"],
            "tags": list(raw_spec["tags"]),
            "generation": generation_label,
            "params": full_params,
        }
        manifest_queries.append(manifest_item)
        oracle_public = oracle_public_fields(expected, raw_spec["route"])
        result_item: dict[str, Any] = {
            "query_id": query_id,
            "oracle": oracle_public,
            "capture": None,
            "requests": [],
            "summary": {},
        }
        if extra_result:
            result_item.update(extra_result)
        results.append(result_item)
        expected_by_id[query_id] = expected
        return result_item

    for raw in specs:
        qid = prefix + raw["query_id"]
        chain = raw.get("_chain")
        result = add_query(raw, raw["params"], qid)
        if chain is not None:
            expected = expected_by_id[qid]
            payload = expected["payload"]
            if not isinstance(payload, dict) or not payload.get("next_cursor"):
                fail("oracle_invalid", f"chain first page for {qid} has no next_cursor")
            cursor = payload["next_cursor"]
            cont_params = dict(chain["cont_params"])
            cont_params["cursor"] = cursor
            cont_id = qid + "-cont"
            cont_raw = {
                "route": raw["route"],
                "variant": raw["variant"].replace("page1", "page2")
                if "page1" in raw["variant"]
                else raw["variant"] + "_continuation",
                "category": raw["category"],
                "tags": list(raw["tags"]) + ["continuation"],
            }
            add_query(
                cont_raw,
                cont_params,
                cont_id,
                {"pagination_continuation_of": qid},
            )
            result["pagination"] = {
                "kind": chain["kind"],
                "next_query_id": cont_id,
                "next_cursor": cursor,
                "pages": [
                    {"page": 1, "query_id": qid},
                    {"page": 2, "query_id": cont_id},
                ],
            }
    return manifest_queries, results, expected_by_id


# ---------------------------------------------------------------------------
# HTTP/process helpers
# ---------------------------------------------------------------------------


def build_query_target(endpoint: str, params: dict[str, Any]) -> str:
    pairs = []
    for key, value in params.items():
        if value is None:
            continue
        pairs.append(
            f"{urllib.parse.quote(str(key), safe='')}="
            f"{urllib.parse.quote(str(value), safe='')}"
        )
    return endpoint + ("?" + "&".join(pairs) if pairs else "")


class _DeadlineReader:
    def __init__(self, sock: socket.socket, deadline: float):
        self.sock = sock
        self.deadline = deadline
        self.buffer = bytearray()

    def _recv_more(self) -> None:
        remaining = self.deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("request wall deadline exceeded")
        self.sock.settimeout(remaining)
        chunk = self.sock.recv(65536)
        if not chunk:
            raise ConnectionError("connection closed before full response")
        self.buffer.extend(chunk)

    def read_until(self, needle: bytes, max_bytes: int) -> bytes:
        while True:
            index = self.buffer.find(needle)
            if index != -1:
                end = index + len(needle)
                result = bytes(self.buffer[:index])
                del self.buffer[:end]
                return result
            if len(self.buffer) > max_bytes:
                raise ValueError("response header/trailer section too large")
            self._recv_more()

    def read_exact(self, count: int) -> bytes:
        if count < 0:
            raise ValueError("negative read count")
        while len(self.buffer) < count:
            self._recv_more()
        result = bytes(self.buffer[:count])
        del self.buffer[:count]
        return result

    def read_to_eof(self) -> bytes:
        while True:
            remaining = self.deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("request wall deadline exceeded")
            self.sock.settimeout(remaining)
            chunk = self.sock.recv(65536)
            if not chunk:
                break
            self.buffer.extend(chunk)
        result = bytes(self.buffer)
        self.buffer.clear()
        return result


def _send_all(sock: socket.socket, data: bytes, deadline: float) -> None:
    view = memoryview(data)
    while view:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("request wall deadline exceeded")
        sock.settimeout(remaining)
        sent = sock.send(view)
        if sent <= 0:
            raise ConnectionError("socket send failed")
        view = view[sent:]


def http_json_request(
    port: int,
    endpoint: str,
    params: dict[str, Any],
    *,
    timeout: float,
    method: str = "GET",
) -> dict[str, Any]:
    target = build_query_target(endpoint, params) if method == "GET" else endpoint
    started = time.perf_counter()
    wall_deadline = time.monotonic() + max(0.0, float(timeout))
    status = 0
    payload: Any = None
    body = b""
    error_class = "none"
    sock: socket.socket | None = None
    try:
        request_headers = [
            f"{method} {target} HTTP/1.1",
            f"Host: 127.0.0.1:{port}",
            "Accept: application/json",
            "Connection: close",
        ]
        request_bytes = (
            "\r\n".join(request_headers) + "\r\n\r\n"
        ).encode("ascii")
        remaining = wall_deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("request wall deadline exceeded")
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.settimeout(remaining)
        sock.connect(("127.0.0.1", port))
        _send_all(sock, request_bytes, wall_deadline)
        reader = _DeadlineReader(sock, wall_deadline)
        while True:
            raw = reader.read_until(b"\r\n\r\n", 65536)
            lines = raw.split(b"\r\n")
            if not lines:
                raise ValueError("empty HTTP response")
            status_parts = lines[0].decode("iso-8859-1").split(" ", 2)
            if len(status_parts) < 2 or not status_parts[0].startswith("HTTP/"):
                raise ValueError("invalid HTTP status line")
            status = int(status_parts[1])
            headers: dict[str, str] = {}
            for line in lines[1:]:
                if not line:
                    continue
                if b":" not in line:
                    raise ValueError("invalid HTTP header line")
                name, value = line.split(b":", 1)
                key = name.decode("iso-8859-1").strip().lower()
                val = value.decode("iso-8859-1").strip()
                headers[key] = val
            if 100 <= status < 200 and status != 101:
                continue
            break
        if method == "HEAD" or status in (204, 304) or 100 <= status < 200:
            body = b""
        elif "chunked" in headers.get("transfer-encoding", "").lower():
            body_buf = bytearray()
            while True:
                size_line = reader.read_until(b"\r\n", 8192)
                if not size_line:
                    raise ValueError("empty chunk size")
                size_text = size_line.split(b";", 1)[0].strip()
                size = int(size_text, 16)
                if size == 0:
                    while True:
                        trailer = reader.read_until(b"\r\n", 8192)
                        if trailer == b"":
                            break
                    break
                body_buf.extend(reader.read_exact(size))
                if reader.read_exact(2) != b"\r\n":
                    raise ValueError("invalid chunk terminator")
                if len(body_buf) > 256 * 1024 * 1024:
                    raise ValueError("response body too large")
            body = bytes(body_buf)
        elif "content-length" in headers:
            length_text = headers["content-length"].split(",", 1)[0].strip()
            length = int(length_text)
            if length < 0:
                raise ValueError("negative content-length")
            body = reader.read_exact(length)
        else:
            body = reader.read_to_eof()
        try:
            payload = json.loads(body.decode("utf-8")) if body else None
        except Exception:
            payload = None
            if status == 200:
                error_class = "invalid_json"
    except (TimeoutError, socket.timeout):
        error_class = "timeout"
    except Exception:
        error_class = "transport"
    finally:
        if sock is not None:
            try:
                sock.close()
            except Exception:
                pass
    latency_ms = round((time.perf_counter() - started) * 1000.0, 3)
    return {
        "status": status,
        "payload": payload,
        "body_bytes": len(body),
        "error_class": error_class,
        "latency_ms": latency_ms,
    }


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def start_server(
    binary: str,
    index_dir: Path,
    root: Path,
    pin: str,
    *,
    tree_descendants: bool,
    timeout: float,
    log_path: Path,
) -> tuple[subprocess.Popen, int, dict[str, Any], float]:
    port = free_port()
    log_path.parent.mkdir(parents=True, exist_ok=True)
    log = open(log_path, "wb")
    cmd = [
        binary,
        "serve",
        "-i",
        str(index_dir),
        "--root",
        str(root),
        "--snapshot",
        pin,
        "--bind",
        "127.0.0.1",
        "-p",
        str(port),
    ]
    if tree_descendants:
        cmd.append("--tree-descendants")
    started = time.perf_counter()
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.DEVNULL,
        stdout=log,
        stderr=subprocess.STDOUT,
    )

    def cleanup_failed() -> None:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except Exception:
                proc.kill()
                try:
                    proc.wait(timeout=10)
                except Exception:
                    pass

    try:
        deadline = time.monotonic() + timeout
        while True:
            if proc.poll() is not None:
                cleanup_failed()
                fail(
                    "server_exited",
                    f"xref serve exited before ready with code {proc.returncode}",
                )
            if time.monotonic() > deadline:
                cleanup_failed()
                fail("server_timeout", "xref serve did not become ready in time")
            res = http_json_request(port, "/api/v1/health", {}, timeout=2.0)
            if (
                res["status"] == 200
                and isinstance(res["payload"], dict)
                and res["payload"].get("ready") is True
                and res["payload"].get("snapshot_id") == pin
            ):
                return proc, port, res["payload"], time.perf_counter() - started
            time.sleep(0.05)
    except BaseException:
        cleanup_failed()
        raise
    finally:
        log.close()


def stop_server(proc: subprocess.Popen | None) -> None:
    if proc is None:
        return
    if proc.poll() is None:
        try:
            proc.terminate()
            proc.wait(timeout=10)
        except Exception:
            proc.kill()
            try:
                proc.wait(timeout=10)
            except Exception:
                pass


def parse_proc_status(pid: int) -> dict[str, Any] | None:
    try:
        text = Path(f"/proc/{pid}/status").read_text(
            encoding="utf-8", errors="replace"
        )
    except OSError:
        return None
    values: dict[str, Any] = {}
    for line in text.splitlines():
        if line.startswith("VmRSS:"):
            parts = line.split()
            if len(parts) >= 2 and parts[1].isdigit():
                values["rss_kb"] = int(parts[1])
        elif line.startswith("Threads:"):
            parts = line.split()
            if len(parts) >= 2 and parts[1].isdigit():
                values["threads"] = int(parts[1])
    return values or None


class ResourceSampler:
    def __init__(self, pid: int):
        self.pid = pid
        self.stop_event = threading.Event()
        self.samples: list[int] = []
        self.lock = threading.Lock()
        self.thread: threading.Thread | None = None
        self.sampled = False

    def start(self) -> None:
        if not Path(f"/proc/{self.pid}/status").exists():
            return
        first = self._read_rss()
        if first is not None:
            self.sampled = True
            with self.lock:
                self.samples.append(first)
        self.thread = threading.Thread(target=self._run, daemon=True)
        self.thread.start()

    def _read_rss(self) -> int | None:
        status = parse_proc_status(self.pid)
        if status is None:
            return None
        rss = status.get("rss_kb")
        return rss if isinstance(rss, int) else None

    def _run(self) -> None:
        while not self.stop_event.is_set():
            rss = self._read_rss()
            if rss is not None:
                with self.lock:
                    self.samples.append(rss)
            self.stop_event.wait(0.02)

    def finish(self) -> dict[str, Any]:
        self.stop_event.set()
        if self.thread is not None:
            self.thread.join(timeout=5)
        with self.lock:
            samples = list(self.samples)
        if not self.sampled or not samples:
            return {
                "sampled": False,
                "sample_count": 0,
                "rss_samples_kb": [],
                "rss_start_kb": None,
                "rss_peak_kb": None,
                "rss_end_kb": None,
                "sampling_note": "Linux /proc/<pid>/status VmRSS sampling unavailable on this host",
            }
        return {
            "sampled": True,
            "sample_count": len(samples),
            "rss_samples_kb": samples,
            "rss_start_kb": samples[0],
            "rss_peak_kb": max(samples),
            "rss_end_kb": samples[-1],
            "sampling_note": "Linux /proc/<pid>/status VmRSS sampled every 20ms",
        }


def read_cpu_model() -> str | None:
    try:
        for line in Path("/proc/cpuinfo").read_text(
            encoding="utf-8", errors="replace"
        ).splitlines():
            if line.lower().startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    model = platform.processor()
    return model or None


def environment(out_dir: Path) -> dict[str, Any]:
    ram_kb = None
    try:
        for line in Path("/proc/meminfo").read_text(
            encoding="utf-8", errors="replace"
        ).splitlines():
            if line.startswith("MemTotal:"):
                ram_kb = int(line.split()[1])
                break
    except OSError:
        pass
    probe = out_dir
    while not probe.exists() and probe.parent != probe:
        probe = probe.parent
    try:
        disk = shutil.disk_usage(probe)
    except OSError:
        disk = shutil.disk_usage(Path.cwd())
    return {
        "platform": platform.platform(),
        "kernel": platform.release(),
        "machine": platform.machine(),
        "cpu_model": read_cpu_model(),
        "cpu_count": os.cpu_count(),
        "ram_total_kb": ram_kb,
        "disk_free_bytes": disk.free,
        "disk_total_bytes": disk.total,
        "python": sys.version.split()[0],
    }


def resource_preflight(files: int, out_dir: Path, allow_1m: bool) -> dict[str, Any]:
    env = environment(out_dir)
    # Conservative planning estimates, explicitly labelled as estimates, not
    # measured 1M results.  Based on 10k/100k observation order of magnitude.
    disk_required = max(1_000_000_000, files * 8192 + 512 * 1024 * 1024)
    ram_required_kb = max(512 * 1024, files * 12 + 512 * 1024)
    disk_free = env.get("disk_free_bytes")
    ram_total = env.get("ram_total_kb")
    disk_ok = isinstance(disk_free, int) and disk_free >= disk_required
    ram_ok = isinstance(ram_total, int) and ram_total >= ram_required_kb
    blockers: list[str] = []
    if not disk_ok:
        blockers.append("estimated disk requirement exceeds available disk space")
    if not ram_ok:
        blockers.append("estimated RAM requirement exceeds reported total RAM")
    blockers.append("preflight only: no 1M corpus/index/query execution performed")
    if not allow_1m:
        blockers.append("1M execution requires explicit --allow-1m opt-in")
    return {
        "schema_version": 1,
        "kind": "openxref-navigation-scale-preflight",
        "status": "preflight_only",
        "executed": False,
        "files_requested": files,
        "allow_1m": allow_1m,
        "resource_estimate_ok": bool(disk_ok and ram_ok),
        "checks": {
            "disk_sufficient_estimate": bool(disk_ok),
            "ram_sufficient_estimate": bool(ram_ok),
        },
        "estimate": {
            "label": "conservative planning estimate, not a 1M benchmark result",
            "basis": "8192 bytes/file + 512 MiB base disk; 12 KiB/file + 512 MiB RAM",
            "disk_required_bytes": disk_required,
            "ram_required_kb": ram_required_kb,
        },
        "environment": env,
        "blockers": blockers,
        "limitations": [
            "no 1M files were generated, indexed or measured by this preflight",
            "estimates are not extrapolated benchmark numbers",
        ],
    }


def tool_info(binary: str) -> dict[str, Any]:
    binary_path = Path(binary)
    result = subprocess.run(
        [binary, "build-info"],
        capture_output=True,
        text=True,
        check=False,
        timeout=30,
    )
    if result.returncode != 0:
        fail("build_info_failed", "xref build-info failed")
    info: dict[str, Any] = {}
    for line in result.stdout.splitlines():
        if ": " in line:
            key, value = line.split(": ", 1)
            info[key.strip()] = value.strip()
    for required in ("version", "commit", "dirty", "index_format"):
        if required not in info:
            fail("build_info_incomplete", f"build-info missing {required}")
    return {
        "repo_commit": info["commit"],
        "repo_dirty": info["dirty"],
        "tool_version": info["version"],
        "index_format": int(info["index_format"]),
        "binary_sha256": sha256_file(binary_path),
        "binary_bytes": binary_path.stat().st_size,
    }


def run_measured_process(
    cmd: list[str],
    *,
    env: dict[str, str],
    timeout: float,
    time_bin: str | None,
) -> dict[str, Any]:
    started = time.perf_counter()
    argv = [time_bin, "-v", *cmd] if time_bin else cmd
    proc = subprocess.run(
        argv,
        capture_output=True,
        text=True,
        env=env,
        check=False,
        timeout=timeout,
    )
    elapsed = time.perf_counter() - started
    peak_kb = None
    match = re.search(
        r"Maximum resident set size \(kbytes\):\s*(\d+)", proc.stderr
    )
    if match:
        peak_kb = int(match.group(1))
    return {
        "exit": proc.returncode,
        "wall_s": round(elapsed, 4),
        "peak_rss_kb": peak_kb,
        "stdout": proc.stdout,
        "stderr": proc.stderr,
    }


def parse_facts(stdout: str) -> dict[str, int] | None:
    for line in stdout.splitlines():
        if line.strip().startswith("facts:"):
            match = re.search(r"facts:\s+(\d+) hits, (\d+) misses", line)
            if match:
                return {
                    "hits": int(match.group(1)),
                    "misses": int(match.group(2)),
                }
    return None


# ---------------------------------------------------------------------------
# Git fixture helpers
# ---------------------------------------------------------------------------


def _git_env() -> dict[str, str]:
    env = dict(os.environ)
    env.update(
        {
            "GIT_AUTHOR_NAME": "OpenXref Navigation Bench",
            "GIT_AUTHOR_EMAIL": "bench@example.invalid",
            "GIT_COMMITTER_NAME": "OpenXref Navigation Bench",
            "GIT_COMMITTER_EMAIL": "bench@example.invalid",
            "GIT_AUTHOR_DATE": "2026-01-01T00:00:00 +0000",
            "GIT_COMMITTER_DATE": "2026-01-01T00:00:00 +0000",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_TERMINAL_PROMPT": "0",
        }
    )
    return env


def git_capture(
    cwd: Path, args: list[str], *, env: dict[str, str] | None = None
) -> bytes:
    proc = subprocess.run(
        ["git", *args],
        cwd=cwd,
        capture_output=True,
        env=env or _git_env(),
        check=False,
        timeout=120,
    )
    if proc.returncode != 0:
        fail(
            "git_failed",
            f"git {' '.join(args)} exited {proc.returncode}: "
            f"{proc.stderr.decode('utf-8', 'replace')[:300]}",
        )
    return proc.stdout


def create_git_fixture(
    repo_dir: Path,
    generations: list[dict[str, Any]],
) -> tuple[dict[str, str], dict[str, list[dict[str, Any]]]]:
    """Create a deterministic real Git repo with commits for each generation.

    `generations` entries: {"label": ..., "files": {path: text}, "date": ...,
    "message": ...}.  Returns commit map and raw git-tree-derived entry maps
    (path, blob bytes decoded as UTF-8, blob sha1); callers attach metadata.
    """
    repo_dir.mkdir(parents=True, exist_ok=True)
    git_capture(repo_dir, ["init", "-q"])
    git_capture(repo_dir, ["config", "user.name", "OpenXref Navigation Bench"])
    git_capture(repo_dir, ["config", "user.email", "bench@example.invalid"])
    git_capture(repo_dir, ["config", "core.autocrlf", "false"])
    git_capture(repo_dir, ["config", "core.safecrlf", "false"])
    try:
        git_capture(repo_dir, ["config", "core.precomposeunicode", "false"])
    except BenchError:
        pass
    commits: dict[str, str] = {}
    tree_blobs: dict[str, list[dict[str, Any]]] = {}
    current_paths: set[str] = set()
    for gen in generations:
        label = gen["label"]
        files: dict[str, str] = gen["files"]
        for old in sorted(current_paths - set(files)):
            target = repo_dir / old
            if target.exists():
                target.unlink()
        current_paths = set(files)
        for path, text in sorted(files.items()):
            target = repo_dir / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(text.encode("utf-8"))
        git_capture(repo_dir, ["add", "-A"])
        env = _git_env()
        env["GIT_AUTHOR_DATE"] = gen.get(
            "date", "2026-01-01T00:00:00 +0000"
        )
        env["GIT_COMMITTER_DATE"] = env["GIT_AUTHOR_DATE"]
        git_capture(
            repo_dir,
            ["commit", "-q", "--no-gpg-sign", "-m", gen["message"]],
            env=env,
        )
        commit = git_capture(repo_dir, ["rev-parse", "HEAD"]).decode().strip()
        commits[label] = commit
        tree = git_capture(
            repo_dir, ["ls-tree", "-r", "-z", commit]
        )
        records = []
        for raw_record in tree.split(b"\x00"):
            if not raw_record:
                continue
            meta, raw_path = raw_record.split(b"\t", 1)
            mode, kind, oid = meta.decode("ascii").split(" ")
            if kind != "blob":
                fail("git_tree_invalid", "fixture tree contains non-blob entry")
            path = raw_path.decode("utf-8")
            blob = git_capture(repo_dir, ["cat-file", "blob", oid])
            records.append(
                {
                    "path": path,
                    "oid": oid,
                    "mode": mode,
                    "bytes": blob,
                }
            )
        records.sort(key=lambda r: r["path"].encode("utf-8"))
        tree_blobs[label] = records
    return commits, tree_blobs


def materialize_git_tree(
    repo_dir: Path, commit: str, dest: Path, mtime_by_path: dict[str, int]
) -> None:
    dest.mkdir(parents=True, exist_ok=True)
    archive = git_capture(repo_dir, ["archive", "--format=tar", commit])
    with tarfile.open(fileobj=BytesIO(archive)) as tf:
        for member in tf.getmembers():
            if not member.isfile():
                continue
            rel = member.name
            if rel.startswith("/") or ".." in Path(rel).parts:
                fail("git_archive_unsafe", "unsafe path in git archive")
            target = dest / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            fh = tf.extractfile(member)
            if fh is None:
                continue
            target.write_bytes(fh.read())
    for path, mtime in mtime_by_path.items():
        target = dest / path
        os.utime(target, ns=(mtime * 1_000_000, mtime * 1_000_000))


# ---------------------------------------------------------------------------
# Index build / inspection
# ---------------------------------------------------------------------------


def dir_bytes(path: Path) -> int:
    total = 0
    for entry in path.rglob("*"):
        if entry.is_file():
            total += entry.stat().st_size
    return total


def build_and_inspect_index(
    binary: str,
    source_dir: Path,
    index_dir: Path,
    *,
    entries: list[dict[str, Any]],
    threads: int,
    timeout: float,
    time_bin: str | None,
) -> tuple[str, dict[str, Any], dict[str, Any], dict[str, Any]]:
    env = dict(os.environ, RAYON_NUM_THREADS=str(threads))
    result = run_measured_process(
        [binary, "index", str(source_dir), "-o", str(index_dir)],
        env=env,
        timeout=timeout,
        time_bin=time_bin,
    )
    if result["exit"] != 0:
        fail(
            "index_failed",
            f"xref index failed with exit {result['exit']}",
        )
    facts = parse_facts(result["stdout"])
    current = index_dir / "CURRENT"
    if not current.is_file():
        fail("index_missing_current", "index did not publish CURRENT")
    pin = current.read_text(encoding="utf-8").strip()
    if not pin:
        fail("index_invalid_pin", "empty CURRENT generation id")
    manifest_path = index_dir / "generations" / pin / "manifest.json"
    if not manifest_path.is_file():
        fail("index_missing_manifest", "index generation manifest missing")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if not isinstance(manifest, dict):
        fail("index_invalid_manifest", "index manifest is not an object")
    # Independent raw SQLite metadata check against raw generated/Git entries.
    sqlite_path = index_dir / "generations" / pin / "index.sqlite"
    expected_rows = sorted(
        [
            (e["path"], e["lang"], e["size"], e["mtime"])
            for e in entries
        ],
        key=lambda r: r[0].encode("utf-8"),
    )
    conn = sqlite3.connect(f"file:{sqlite_path}?mode=ro", uri=True)
    try:
        actual_rows = [
            (row[0], row[1], row[2], row[3])
            for row in conn.execute(
                "SELECT path, lang, size, mtime FROM files ORDER BY path"
            )
        ]
    finally:
        conn.close()
    if actual_rows != expected_rows:
        fail(
            "index_metadata_mismatch",
            "raw SQLite files rows differ from raw generated/Git oracle metadata",
        )
    generation_dir = index_dir / "generations" / pin
    generation_files = []
    for p in sorted(
        [x for x in generation_dir.rglob("*") if x.is_file()],
        key=lambda x: str(x.relative_to(generation_dir)),
    ):
        rel = str(p.relative_to(generation_dir)).replace("\\", "/")
        if rel.endswith("-shm"):
            continue
        generation_files.append(
            {
                "name": rel,
                "bytes": p.stat().st_size,
                "sha256": sha256_file(p),
            }
        )
    generation_bytes = sum(g["bytes"] for g in generation_files)
    facts_dir = index_dir / "facts"
    facts_files = 0
    facts_bytes = 0
    if facts_dir.is_dir():
        for p in facts_dir.rglob("*"):
            if p.is_file():
                facts_files += 1
                facts_bytes += p.stat().st_size
    total_bytes = dir_bytes(index_dir)
    other_bytes = total_bytes - generation_bytes - facts_bytes
    if other_bytes < 0:
        other_bytes = 0
    index_public = {
        "generation": "",
        "pin": pin,
        "format": int(manifest.get("format", -1)),
        "extractor_version": int(manifest.get("extractor_version", -1)),
        "files": int(manifest.get("files", -1)),
        "symbols": int(manifest.get("symbols", -1)),
        "refs": int(manifest.get("refs", -1)),
        "index_dir_bytes": total_bytes,
        "generation_dir_bytes": generation_bytes,
        "facts_bytes": facts_bytes,
        "facts_files": facts_files,
        "other_bytes": other_bytes,
        "generation_files": generation_files,
        "manifest_files": int(manifest.get("files", -1)),
        "manifest_symbols": int(manifest.get("symbols", -1)),
        "manifest_refs": int(manifest.get("refs", -1)),
        "raw_rows_match_oracle": True,
    }
    if index_public["files"] != len(entries):
        fail(
            "index_files_mismatch",
            f"index manifest files={index_public['files']} expected {len(entries)}",
        )
    build_public = {
        "generation": "",
        "wall_s": result["wall_s"],
        "peak_rss_kb": result["peak_rss_kb"],
        "exit": result["exit"],
        "facts": facts,
        "measurement_tool": "usr_bin_time_v" if time_bin else "wall_only",
        "rayon_threads": threads,
    }
    return pin, index_public, build_public, {"manifest": manifest}


# ---------------------------------------------------------------------------
# Report allowlist / redaction / assembly
# ---------------------------------------------------------------------------


PUBLIC_KEYS = {
    "schema_version", "kind", "status", "identity", "environment", "measurement",
    "corpus", "query_manifest", "indexes", "builds", "servers", "queries",
    "controls", "limitations", "redaction",
    # identity
    "repo_commit", "repo_dirty", "tool_version", "index_format", "binary_sha256",
    "binary_bytes", "harness_sha256", "build_fingerprint_sha256",
    # environment
    "platform", "kernel", "machine", "cpu_model", "cpu_count", "ram_total_kb",
    "disk_free_bytes", "disk_total_bytes", "python",
    # measurement
    "warmup_requests", "measured_warm_requests", "cold_requests", "http_timeout_s",
    "latency_unit", "percentile_method", "warm_cold_separated",
    # corpus
    "fixture_id", "primary_generation", "files", "paths_sha256",
    "metadata_sha256", "features", "generator", "upstream", "generations",
    "directories", "max_depth", "unicode_files", "fanout_files",
    "shared_basename_files", "deep_files", "literal_special_files",
    "name", "version", "seed", "files_requested",
    "repository", "tag", "commit", "source_template", "file_count",
    "total_bytes", "label", "pin", "entries", "path", "lang", "size", "mtime",
    "sha256", "text", "git_blob_sha1", "bytes",
    # query manifest
    "queries", "bindings", "digest_sha256", "query_id", "route", "variant",
    "category", "tags", "generation", "params",
    # indexes / builds
    "format", "extractor_version", "symbols", "refs", "index_dir_bytes",
    "generation_dir_bytes", "facts_bytes", "facts_files", "other_bytes",
    "generation_files", "manifest_files", "manifest_symbols", "manifest_refs",
    "raw_rows_match_oracle", "tree_descendants_enabled",
    "corpus_files", "corpus_paths_sha256", "corpus_metadata_sha256", "rss",
    "dir", "primary_generation", "queries_checked",
    "wall_s", "peak_rss_kb", "exit", "facts", "measurement_tool",
    "rayon_threads", "hits", "misses",
    # servers
    "start_wall_s", "warm_rss", "cold_reopen", "reopened", "sampled",
    "sample_count", "rss_samples_kb", "rss_start_kb", "rss_peak_kb",
    "rss_end_kb", "sampling_note",
    # query results
    "oracle", "capture", "requests", "summary", "pagination",
    "pagination_continuation_of", "expected_status", "expected_code",
    "expected_payload_sha256", "expected_result_count", "expected_partial",
    "expected_empty", "expected_truncated", "expected_complete",
    "expected_next_cursor_present", "candidate_count", "work_availability",
    "available", "reason", "source", "oracle_candidate_count", "payload",
    "request_id", "phase", "seq", "outcome", "latency_ms", "body_bytes",
    "response_sha256", "result_count", "partial", "empty", "truncated",
    "complete", "next_cursor_present", "work", "warmup", "warm", "cold",
    "n", "errors", "p50_ms", "p95_ms", "max_ms", "next_query_id",
    "next_cursor", "pages", "page",
    # controls / redaction / payload keys
    "control_id", "expected_code", "observed", "code", "status",
    "allowlist_version", "allowlist_ok", "forbidden_hits", "absolute_path_scan_ok",
    "self_check", "snapshot_id", "entries", "files", "lines", "encoding",
    "start_line", "end_line", "total_lines", "prefix", "basename", "limit",
    "directory", "next_offset", "error", "retryable", "algorithm",
    "binary_search_probes", "sequential_paths_checked", "paths_accessed",
    "entries_returned", "metadata_rows_read",
    # query parameters
    "depth", "cursor", "offset", "start_line", "end_line",
}

FORBIDDEN_PATH_PATTERNS = [
    ("posix_home_or_root_path", re.compile(r"(^|[^A-Za-z0-9])/(?:home|Users|root|mnt/c|tmp)/")),
    ("windows_drive_path", re.compile(r"(?<![A-Za-z0-9])[A-Za-z]:\\")),
    ("windows_forward_drive_path", re.compile(r"(?<![A-Za-z0-9])[A-Za-z]:/(?:Users|home)")),
    ("private_cloud_address", re.compile(r"\b10\.227\.\d+\.\d+\b")),
]


def walk_keys_and_strings(value: Any, keys: set[str], strings: list[str]) -> None:
    if isinstance(value, dict):
        for k, v in value.items():
            if not isinstance(k, str):
                fail("report_invalid", "non-string object key")
            keys.add(k)
            walk_keys_and_strings(v, keys, strings)
    elif isinstance(value, list):
        for item in value:
            walk_keys_and_strings(item, keys, strings)
    elif isinstance(value, str):
        strings.append(value)


def check_public_allowlist_and_redaction(
    report: dict[str, Any], forbidden_markers: list[str] | tuple[str, ...] = ()
) -> None:
    keys: set[str] = set()
    strings: list[str] = []
    walk_keys_and_strings(report, keys, strings)
    unknown = sorted(k for k in keys if k not in PUBLIC_KEYS)
    if unknown:
        fail(
            "unknown_public_field",
            f"report contains non-allowlisted field(s): {', '.join(unknown[:10])}",
        )
    text = json.dumps(report, ensure_ascii=False, sort_keys=True)
    hits: list[str] = []
    for name, pattern in FORBIDDEN_PATH_PATTERNS:
        if pattern.search(text):
            hits.append(name)
    for marker in forbidden_markers:
        if marker and marker in text:
            hits.append("custom_forbidden_marker")
    if hits:
        fail(
            "private_marker_leak",
            f"report failed redaction scan: {', '.join(sorted(set(hits)))}",
        )


def redaction_section(
    report: dict[str, Any], forbidden_markers: list[str]
) -> dict[str, Any]:
    check_public_allowlist_and_redaction(report, forbidden_markers)
    return {
        "allowlist_version": ALLOWLIST_VERSION,
        "allowlist_ok": True,
        "forbidden_hits": [],
        "absolute_path_scan_ok": True,
        "self_check": "passed",
    }


# ---------------------------------------------------------------------------
# Verifier (offline independent recomputation)
# ---------------------------------------------------------------------------


def _require(cond: bool, code: str, message: str) -> None:
    if not cond:
        raise VerificationError(code, message)


def _exact_keys(obj: Any, keys: set[str], code: str, context: str) -> None:
    _require(isinstance(obj, dict), code, f"{context} must be object")
    actual = set(obj.keys())
    _require(
        actual == keys,
        code,
        f"{context} keys mismatch: missing={sorted(keys - actual)} extra={sorted(actual - keys)}",
    )


def _reconstruct_generation_entries(
    corpus: dict[str, Any], gen: dict[str, Any], fixture_kind: str
) -> list[dict[str, Any]]:
    label = gen["label"]
    if fixture_kind == KIND_SYNTHETIC:
        entries = synthetic_entries(corpus["files"], corpus["generator"]["seed"])
        return entries
    raw_entries = gen.get("entries")
    _require(
        isinstance(raw_entries, list) and raw_entries,
        "corpus_invalid",
        f"generation {label} entries missing",
    )
    entries: list[dict[str, Any]] = []
    seen: set[str] = set()
    for e in raw_entries:
        _require(isinstance(e, dict), "corpus_invalid", "entry not object")
        _require(
            {"path", "lang", "size", "mtime", "sha256"}.issubset(e.keys()),
            "corpus_invalid",
            "entry fields missing",
        )
        path = e["path"]
        _require(
            isinstance(path, str) and path and not path.startswith("/")
            and "\\" not in path and ".." not in path.split("/")
            and "\x00" not in path,
            "corpus_invalid",
            "entry path invalid",
        )
        _require(path not in seen, "corpus_invalid", "duplicate corpus path")
        seen.add(path)
        _require(isinstance(e["lang"], str), "corpus_invalid", "lang invalid")
        _require(
            isinstance(e["size"], int) and e["size"] >= 0,
            "corpus_invalid",
            "size invalid",
        )
        _require(
            isinstance(e["mtime"], int),
            "corpus_invalid",
            "mtime invalid",
        )
        _require(
            isinstance(e["sha256"], str)
            and re.fullmatch(r"[0-9a-f]{64}", e["sha256"]) is not None,
            "corpus_invalid",
            "entry sha256 invalid",
        )
        text = e.get("text")
        if text is not None:
            _require(isinstance(text, str), "corpus_invalid", "text invalid")
            _require(
                sha256_text(text) == e["sha256"],
                "corpus_invalid",
                f"entry text sha mismatch for {path}",
            )
            _require(
                len(text.encode("utf-8")) == e["size"],
                "corpus_invalid",
                f"entry text size mismatch for {path}",
            )
        entries.append(
            {
                "path": path,
                "lang": e["lang"],
                "size": e["size"],
                "mtime": e["mtime"],
                "sha256": e["sha256"],
                "text": text if text is not None else "",
            }
        )
    if fixture_kind == KIND_LINUX:
        _require(
            len(entries) == len(LINUX_SLICE_FILES),
            "corpus_invalid",
            "linux slice entry count mismatch",
        )
        for e in entries:
            expected = LINUX_ENTRY_BY_PATH.get(e["path"])
            _require(
                expected is not None,
                "corpus_invalid",
                f"linux slice unexpected path {e['path']}",
            )
            _require(
                e["sha256"] == expected["sha256"]
                and e["size"] == expected["bytes"]
                and e["lang"] == expected["lang"],
                "corpus_invalid",
                f"linux slice entry metadata mismatch for {e['path']}",
            )
    return entries


def _verify_rss(rss: Any, context: str) -> None:
    _require(isinstance(rss, dict), "server_resource_invalid", f"{context} missing")
    _exact_keys(
        rss,
        {
            "sampled",
            "sample_count",
            "rss_samples_kb",
            "rss_start_kb",
            "rss_peak_kb",
            "rss_end_kb",
            "sampling_note",
        },
        "server_resource_invalid",
        context,
    )
    _require(isinstance(rss["sampled"], bool), "server_resource_invalid", f"{context} sampled bool")
    _require(
        isinstance(rss["sampling_note"], str) and rss["sampling_note"],
        "server_resource_invalid",
        f"{context} sampling_note",
    )
    samples = rss["rss_samples_kb"]
    _require(isinstance(samples, list), "server_resource_invalid", f"{context} samples list")
    _require(
        isinstance(rss["sample_count"], int) and rss["sample_count"] >= 0,
        "server_resource_invalid",
        f"{context} sample_count",
    )
    _require(
        rss["sample_count"] == len(samples),
        "server_resource_invalid",
        f"{context} sample_count mismatch",
    )
    if rss["sampled"]:
        _require(
            len(samples) > 0
            and all(isinstance(x, int) and x > 0 for x in samples),
            "server_resource_invalid",
            f"{context} sampled RSS must be positive ints",
        )
        _require(
            rss["rss_start_kb"] == samples[0]
            and rss["rss_end_kb"] == samples[-1]
            and rss["rss_peak_kb"] == max(samples),
            "server_resource_invalid",
            f"{context} RSS summary does not match raw samples",
        )
    else:
        _require(
            len(samples) == 0
            and rss["rss_start_kb"] is None
            and rss["rss_peak_kb"] is None
            and rss["rss_end_kb"] is None,
            "server_resource_invalid",
            f"{context} unsampled RSS must be null/empty",
        )


def _verify_summary_phase(
    events: list[dict[str, Any]], phase: str, stored: Any, context: str
) -> None:
    _exact_keys(
        stored,
        {"n", "errors", "partial", "empty", "p50_ms", "p95_ms", "max_ms"},
        "summary_mismatch",
        context,
    )
    lat = [e["latency_ms"] for e in events]
    expected = {
        "n": len(events),
        "errors": sum(1 for e in events if e["outcome"] == "error"),
        "partial": sum(1 for e in events if e["partial"]),
        "empty": sum(1 for e in events if e["empty"]),
        **percentile_summary(lat),
    }
    _require(
        stored == expected,
        "summary_mismatch",
        f"{context} summary mismatch: stored={stored} recomputed={expected}",
    )
    _require(
        len(lat) == 0 or stored["n"] > 0,
        "summary_mismatch",
        f"{context} invalid n",
    )


def _frozen_manifest_expectations(
    fixture_kind: str,
    generations: list[dict[str, Any]],
    entries_by_label: dict[str, list[dict[str, Any]]],
    gen_by_label: dict[str, dict[str, Any]],
) -> tuple[list[dict[str, Any]], list[dict[str, Any]], dict[str, dict[str, Any]]]:
    expected_labels = ["A", "B"] if fixture_kind == KIND_SMOKE else ["serving"]
    actual_labels = [g.get("label") if isinstance(g, dict) else None for g in generations]
    _require(
        actual_labels == expected_labels,
        "corpus_invalid",
        f"generation labels {actual_labels!r} differ from frozen fixture order {expected_labels!r}",
    )
    manifest_queries: list[dict[str, Any]] = []
    results: list[dict[str, Any]] = []
    expected_by_id: dict[str, dict[str, Any]] = {}
    try:
        for label in expected_labels:
            pin = gen_by_label[label]["pin"]
            mq, qr, expected = expand_manifest_and_oracles(
                entries_by_label[label],
                fixture_specs(fixture_kind, label),
                pin,
                label,
            )
            manifest_queries.extend(mq)
            results.extend(qr)
            expected_by_id.update(expected)
    except BenchError as exc:
        raise VerificationError(
            "manifest_mismatch",
            f"frozen fixture query matrix could not be regenerated: {exc.message}",
        ) from exc
    return manifest_queries, results, expected_by_id


def _first_query_params_for_route(
    manifest_queries: list[dict[str, Any]],
    route: str,
    generation: str,
) -> dict[str, Any]:
    for mq in manifest_queries:
        if (
            mq["route"] == route
            and mq["generation"] == generation
            and "cursor" not in mq["params"]
        ):
            return copy.deepcopy(mq["params"])
    raise VerificationError(
        "control_mismatch",
        f"frozen manifest has no base query for route {route} generation {generation}",
    )


def _find_expected_chain(
    manifest_queries: list[dict[str, Any]],
    expected_results: list[dict[str, Any]],
    route: str,
    generation: str,
    kind: str,
) -> tuple[dict[str, Any], dict[str, Any]]:
    results_by_id = {r["query_id"]: r for r in expected_results}
    for mq in manifest_queries:
        if mq["route"] != route or mq["generation"] != generation:
            continue
        res = results_by_id.get(mq["query_id"])
        if res is not None and res.get("pagination", {}).get("kind") == kind:
            return mq, res
    raise VerificationError(
        "control_mismatch",
        f"frozen manifest has no {kind} chain for {route} generation {generation}",
    )


def _expected_control_specs(
    fixture_kind: str,
    manifest_queries: list[dict[str, Any]],
    expected_results: list[dict[str, Any]],
    gen_by_label: dict[str, dict[str, Any]],
    primary_label: str,
) -> dict[str, dict[str, Any]]:
    expected: dict[str, dict[str, Any]] = {}
    wrong_pin_routes = {
        "wrong_pin_tree": ROUTE_TREE,
        "wrong_pin_tree_descendants": ROUTE_TREE_DESC,
        "wrong_pin_file": ROUTE_FILE,
        "wrong_pin_files_basename": ROUTE_BASENAME,
        "wrong_pin_files_basename_prefix": ROUTE_BASENAME_PREFIX,
        "wrong_pin_files_prefix": ROUTE_FILES_PREFIX,
        "wrong_pin_files_legacy": ROUTE_FILES_LEGACY,
    }
    for cid, route in wrong_pin_routes.items():
        params = _first_query_params_for_route(
            manifest_queries, route, primary_label
        )
        params["snapshot_id"] = WRONG_PIN
        expected[cid] = {
            "generation": primary_label,
            "route": route,
            "params": params,
            "expected_status": 409,
            "expected_code": "snapshot_mismatch",
        }
    disabled_params = _first_query_params_for_route(
        manifest_queries, ROUTE_TREE_DESC, primary_label
    )
    expected["tree_descendants_disabled"] = {
        "generation": primary_label,
        "route": ROUTE_TREE_DESC,
        "params": disabled_params,
        "expected_status": 409,
        "expected_code": "tree_descendant_unavailable",
    }
    files_mq, files_res = _find_expected_chain(
        manifest_queries,
        expected_results,
        ROUTE_FILES_PREFIX,
        primary_label,
        "files_prefix_cursor",
    )
    files_cursor = files_res["pagination"]["next_cursor"]
    decoded_files = decode_file_prefix_cursor(files_cursor)
    wrong_snapshot_params = copy.deepcopy(files_mq["params"])
    wrong_snapshot_params["cursor"] = encode_file_prefix_cursor(
        {
            "v": 1,
            "snapshot_id": WRONG_CURSOR_PIN,
            "prefix": decoded_files["prefix"],
            "last_path": decoded_files["last_path"],
        }
    )
    expected["files_prefix_cursor_wrong_snapshot"] = {
        "generation": primary_label,
        "route": ROUTE_FILES_PREFIX,
        "params": wrong_snapshot_params,
        "expected_status": 409,
        "expected_code": "snapshot_mismatch",
    }
    cont_id = files_res["pagination"]["next_query_id"]
    cont_mq = next(
        (mq for mq in manifest_queries if mq["query_id"] == cont_id),
        None,
    )
    _require(
        cont_mq is not None,
        "control_mismatch",
        "frozen files/prefix continuation manifest query missing",
    )
    prefix_mismatch_params = copy.deepcopy(cont_mq["params"])
    prefix_mismatch_params["prefix"] = (
        files_mq["params"].get("prefix", "") + "zzz-mismatch/"
    )
    expected["files_prefix_cursor_prefix_mismatch"] = {
        "generation": primary_label,
        "route": ROUTE_FILES_PREFIX,
        "params": prefix_mismatch_params,
        "expected_status": 409,
        "expected_code": "cursor_prefix_mismatch",
    }
    tree_mq, tree_res = _find_expected_chain(
        manifest_queries,
        expected_results,
        ROUTE_TREE,
        primary_label,
        "tree_cursor",
    )
    decoded_tree = decode_tree_cursor(tree_res["pagination"]["next_cursor"])
    tampered_tree = dict(decoded_tree)
    tampered_tree["snapshot_id"] = WRONG_CURSOR_PIN
    tree_wrong_params = copy.deepcopy(tree_mq["params"])
    tree_wrong_params["cursor"] = encode_tree_cursor(tampered_tree)
    expected["tree_cursor_wrong_snapshot"] = {
        "generation": primary_label,
        "route": ROUTE_TREE,
        "params": tree_wrong_params,
        "expected_status": 409,
        "expected_code": "snapshot_mismatch",
    }
    if fixture_kind == KIND_SMOKE:
        pin_a = gen_by_label["A"]["pin"]
        pin_b = gen_by_label["B"]["pin"]
        cross_pin_params = copy.deepcopy(files_mq["params"])
        cross_pin_params["snapshot_id"] = pin_a
        expected["cross_generation_pin"] = {
            "generation": "B",
            "route": ROUTE_FILES_PREFIX,
            "params": cross_pin_params,
            "expected_status": 409,
            "expected_code": "snapshot_mismatch",
        }
        cross_cursor_params = copy.deepcopy(files_mq["params"])
        cross_cursor_params["snapshot_id"] = pin_b
        cross_cursor_params["cursor"] = files_cursor
        expected["cross_generation_cursor"] = {
            "generation": "B",
            "route": ROUTE_FILES_PREFIX,
            "params": cross_cursor_params,
            "expected_status": 409,
            "expected_code": "snapshot_mismatch",
        }
    return expected


def verify_report(
    report: Any,
    *,
    expect_binary_sha256: str | None = None,
    expect_commit: str | None = None,
    forbidden_markers: list[str] | tuple[str, ...] = (),
    script_path: Path | None = None,
) -> dict[str, Any]:
    _require(isinstance(report, dict), "schema_error", "report must be JSON object")
    # Structural allowlist/redaction runs first; field-level errors are
    # checked explicitly below so single-field tamper tests get precise codes.
    try:
        check_public_allowlist_and_redaction(report, forbidden_markers)
    except BenchError as exc:
        raise VerificationError(exc.code, exc.message) from exc
    _exact_keys(
        report,
        {
            "schema_version", "kind", "status", "identity", "environment",
            "measurement", "corpus", "query_manifest", "indexes", "builds",
            "servers", "queries", "controls", "limitations", "redaction",
        },
        "schema_error",
        "top-level report",
    )
    _require(report["schema_version"] == SCHEMA_VERSION, "schema_error", "schema_version unsupported")
    _require(report["kind"] == KIND, "schema_error", "kind mismatch")
    _require(report["status"] == "success", "status_not_success", "report status is not success")

    identity = report["identity"]
    _exact_keys(
        identity,
        {
            "repo_commit", "repo_dirty", "tool_version", "index_format",
            "binary_sha256", "binary_bytes", "harness_sha256",
            "build_fingerprint_sha256",
        },
        "identity_mismatch",
        "identity",
    )
    _require(
        isinstance(identity["repo_commit"], str)
        and re.fullmatch(r"[0-9a-f]{40}", identity["repo_commit"]) is not None,
        "identity_mismatch",
        "repo_commit must be 40 lowercase hex",
    )
    _require(identity["repo_dirty"] == "false", "identity_mismatch", "benchmark binary must be clean")
    _require(
        isinstance(identity["binary_sha256"], str)
        and re.fullmatch(r"[0-9a-f]{64}", identity["binary_sha256"]) is not None,
        "identity_mismatch",
        "binary_sha256 invalid",
    )
    _require(
        isinstance(identity["harness_sha256"], str)
        and re.fullmatch(r"[0-9a-f]{64}", identity["harness_sha256"]) is not None,
        "identity_mismatch",
        "harness_sha256 invalid",
    )
    actual_script = script_path or Path(__file__).resolve()
    _require(
        identity["harness_sha256"] == sha256_file(actual_script),
        "harness_hash_mismatch",
        "harness_sha256 does not match verifier script",
    )
    _require(
        isinstance(identity["binary_bytes"], int) and identity["binary_bytes"] > 0,
        "identity_mismatch",
        "binary_bytes invalid",
    )
    _require(
        isinstance(identity["index_format"], int) and identity["index_format"] > 0,
        "identity_mismatch",
        "index_format invalid",
    )
    identity_body = {k: v for k, v in identity.items() if k != "build_fingerprint_sha256"}
    _require(
        identity["build_fingerprint_sha256"] == canonical_digest(identity_body),
        "identity_mismatch",
        "build_fingerprint_sha256 mismatch",
    )
    if expect_binary_sha256 is not None:
        _require(
            identity["binary_sha256"] == expect_binary_sha256,
            "binary_mismatch",
            "binary sha256 differs from expected pin",
        )
    if expect_commit is not None:
        _require(
            identity["repo_commit"] == expect_commit,
            "commit_mismatch",
            "repo commit differs from expected pin",
        )

    env = report["environment"]
    _require(isinstance(env, dict), "schema_error", "environment invalid")
    _require(
        isinstance(env.get("platform"), str) and env.get("platform"),
        "schema_error",
        "environment platform invalid",
    )
    _require(
        isinstance(env.get("python"), str) and env.get("python"),
        "schema_error",
        "environment python invalid",
    )

    measurement = report["measurement"]
    _exact_keys(
        measurement,
        {
            "warmup_requests", "measured_warm_requests", "cold_requests",
            "http_timeout_s", "latency_unit", "percentile_method",
            "warm_cold_separated",
        },
        "measurement_invalid",
        "measurement",
    )
    _require(
        isinstance(measurement["warmup_requests"], int)
        and measurement["warmup_requests"] >= 1,
        "measurement_invalid",
        "warmup_requests must be >=1",
    )
    _require(
        isinstance(measurement["measured_warm_requests"], int)
        and measurement["measured_warm_requests"] >= MIN_WARM_SAMPLES,
        "measurement_invalid",
        "measured warm samples must be >=20",
    )
    _require(
        isinstance(measurement["cold_requests"], int)
        and measurement["cold_requests"] >= 1,
        "measurement_invalid",
        "cold_requests must be >=1",
    )
    _require(
        isinstance(measurement["http_timeout_s"], (int, float))
        and not isinstance(measurement["http_timeout_s"], bool)
        and math.isfinite(float(measurement["http_timeout_s"]))
        and measurement["http_timeout_s"] > 0,
        "measurement_invalid",
        "http_timeout_s invalid",
    )
    timeout_ms = float(measurement["http_timeout_s"]) * 1000.0
    _require(measurement["latency_unit"] == "ms", "measurement_invalid", "latency_unit")
    _require(
        measurement["percentile_method"] == "nearest_rank",
        "measurement_invalid",
        "percentile_method",
    )
    _require(
        measurement["warm_cold_separated"] is True,
        "measurement_invalid",
        "warm/cold must stay separated",
    )

    corpus = report["corpus"]
    _require(isinstance(corpus, dict), "corpus_invalid", "corpus invalid")
    fixture_kind = corpus.get("kind")
    _require(
        fixture_kind in (KIND_SYNTHETIC, KIND_LINUX, KIND_SMOKE),
        "corpus_invalid",
        "corpus kind unsupported",
    )
    _require(isinstance(corpus.get("fixture_id"), str) and corpus["fixture_id"], "corpus_invalid", "fixture_id")
    generations = corpus.get("generations")
    _require(isinstance(generations, list) and generations, "corpus_invalid", "generations missing")
    synthetic_generator: dict[str, Any] | None = None
    if fixture_kind == KIND_SYNTHETIC:
        gen_desc = corpus.get("generator")
        _exact_keys(
            gen_desc,
            {"name", "version", "seed", "files_requested"},
            "corpus_invalid",
            "generator",
        )
        _require(gen_desc["name"] == HARNESS_NAME, "corpus_invalid", "generator name")
        _require(
            gen_desc["version"] == SYNTHETIC_GENERATOR_VERSION,
            "corpus_invalid",
            "generator version",
        )
        _require(
            isinstance(gen_desc["seed"], int) and gen_desc["seed"] >= 0,
            "corpus_invalid",
            "generator seed",
        )
        _require(
            isinstance(gen_desc["files_requested"], int)
            and gen_desc["files_requested"] > 0,
            "corpus_invalid",
            "generator files_requested",
        )
        synthetic_generator = gen_desc
    gen_by_label: dict[str, dict[str, Any]] = {}
    entries_by_label: dict[str, list[dict[str, Any]]] = {}
    for gen in generations:
        _require(isinstance(gen, dict), "corpus_invalid", "generation not object")
        _require(
            {"label", "files", "paths_sha256", "metadata_sha256", "pin"}.issubset(gen.keys()),
            "corpus_invalid",
            "generation fields missing",
        )
        label = gen["label"]
        _require(isinstance(label, str) and label and label not in gen_by_label, "corpus_invalid", "generation label invalid")
        _require(
            isinstance(gen["files"], int) and gen["files"] > 0,
            "scale_mismatch",
            f"generation {label} files invalid",
        )
        if synthetic_generator is not None:
            _require(
                gen["files"] == corpus.get("files")
                == synthetic_generator["files_requested"],
                "scale_mismatch",
                "synthetic files scale mismatch before oracle regeneration",
            )
        gen_by_label[label] = gen
        entries = _reconstruct_generation_entries(corpus, gen, fixture_kind)
        entries_by_label[label] = entries
        _require(
            gen["files"] == len(entries) and isinstance(gen["files"], int) and gen["files"] > 0,
            "scale_mismatch",
            f"generation {label} files count mismatch",
        )
        _require(
            gen["paths_sha256"] == paths_digest([e["path"] for e in entries]),
            "corpus_digest_mismatch",
            f"generation {label} paths_sha256 mismatch",
        )
        _require(
            gen["metadata_sha256"] == metadata_digest(entries),
            "corpus_digest_mismatch",
            f"generation {label} metadata_sha256 mismatch",
        )
        _require(
            isinstance(gen["pin"], str) and gen["pin"] and gen["pin"] != "",
            "corpus_invalid",
            f"generation {label} pin invalid",
        )
        if fixture_kind in (KIND_LINUX, KIND_SMOKE):
            _require(
                isinstance(gen.get("entries"), list),
                "corpus_invalid",
                f"generation {label} public entries missing",
            )
    primary_label = corpus.get("primary_generation")
    _require(primary_label in gen_by_label, "corpus_invalid", "primary_generation missing")
    primary_entries = entries_by_label[primary_label]
    _require(
        corpus.get("files") == len(primary_entries),
        "scale_mismatch",
        "corpus.files mismatch",
    )
    _require(
        corpus.get("paths_sha256") == paths_digest([e["path"] for e in primary_entries]),
        "corpus_digest_mismatch",
        "corpus.paths_sha256 mismatch",
    )
    _require(
        corpus.get("metadata_sha256") == metadata_digest(primary_entries),
        "corpus_digest_mismatch",
        "corpus.metadata_sha256 mismatch",
    )
    expected_features = compute_features([e["path"] for e in primary_entries])
    _require(
        corpus.get("features") == expected_features,
        "corpus_digest_mismatch",
        "corpus.features mismatch",
    )
    if fixture_kind == KIND_SYNTHETIC:
        _require(len(generations) == 1, "corpus_invalid", "synthetic must have one generation")
    elif fixture_kind == KIND_LINUX:
        _require(len(generations) == 1, "corpus_invalid", "linux must have one generation")
        upstream = corpus.get("upstream")
        _require(isinstance(upstream, dict), "corpus_invalid", "upstream missing")
        _require(
            upstream.get("repository") == LINUX_SLICE_REPOSITORY
            and upstream.get("tag") == LINUX_SLICE_TAG
            and upstream.get("commit") == LINUX_SLICE_COMMIT
            and upstream.get("file_count") == len(LINUX_SLICE_FILES)
            and upstream.get("total_bytes") == LINUX_SLICE_TOTAL_BYTES,
            "corpus_invalid",
            "linux upstream provenance mismatch",
        )
        up_files = upstream.get("files")
        _require(
            isinstance(up_files, list) and len(up_files) == len(LINUX_SLICE_FILES),
            "corpus_invalid",
            "linux upstream files mismatch",
        )
        for got, want in zip(up_files, LINUX_SLICE_FILES):
            _require(
                got.get("path") == want["path"]
                and got.get("bytes") == want["bytes"]
                and got.get("sha256") == want["sha256"]
                and got.get("git_blob_sha1") == want["git_blob_sha1"],
                "corpus_invalid",
                "linux upstream file record mismatch",
            )
        _require(
            gen_by_label[primary_label].get("commit")
            and re.fullmatch(
                r"[0-9a-f]{40}", str(gen_by_label[primary_label].get("commit"))
            )
            is not None,
            "corpus_invalid",
            "linux fixture commit invalid",
        )
    else:
        _require(
            set(gen_by_label.keys()) == {"A", "B"},
            "corpus_invalid",
            "smoke fixture must have A/B generations",
        )
        a_paths = {e["path"]: e for e in entries_by_label["A"]}
        b_paths = {e["path"]: e for e in entries_by_label["B"]}
        _require(
            "rename/old_name.c" in a_paths
            and "rename/old_name.c" not in b_paths
            and "rename/new_name.c" in b_paths
            and "rename/new_name.c" not in a_paths,
            "corpus_invalid",
            "smoke rename A/B relation missing",
        )
        _require(
            "same_path.c" in a_paths
            and "same_path.c" in b_paths
            and a_paths["same_path.c"]["sha256"]
            != b_paths["same_path.c"]["sha256"],
            "corpus_invalid",
            "smoke same-path changed content missing",
        )
        _require(
            gen_by_label["A"].get("commit") != gen_by_label["B"].get("commit"),
            "corpus_invalid",
            "smoke A/B commits must differ",
        )
        _require(
            gen_by_label["A"].get("pin") != gen_by_label["B"].get("pin"),
            "corpus_invalid",
            "smoke A/B pins must differ",
        )

    # Indexes / builds / servers.
    indexes = report["indexes"]
    builds = report["builds"]
    servers = report["servers"]
    _require(isinstance(indexes, list), "index_invalid", "indexes list")
    _require(isinstance(builds, list), "build_invalid", "builds list")
    _require(isinstance(servers, list), "server_resource_invalid", "servers list")
    _require(
        len(indexes) == len(generations)
        and len(builds) == len(generations)
        and len(servers) == len(generations),
        "scale_mismatch",
        "indexes/builds/servers must cover each generation",
    )
    index_by_label: dict[str, dict[str, Any]] = {}
    for idx in indexes:
        _require(isinstance(idx, dict), "index_invalid", "index item")
        label = idx.get("generation")
        _require(label in gen_by_label and label not in index_by_label, "index_invalid", "index generation invalid")
        index_by_label[label] = idx
        entries = entries_by_label[label]
        _require(
            idx.get("pin") == gen_by_label[label]["pin"],
            "identity_mismatch",
            "index pin mismatch",
        )
        _require(
            idx.get("format") == identity["index_format"],
            "index_invalid",
            "index format mismatch",
        )
        _require(
            isinstance(idx.get("extractor_version"), int)
            and idx["extractor_version"] > 0,
            "index_invalid",
            "extractor_version invalid",
        )
        for key in ("files", "manifest_files"):
            _require(
                idx.get(key) == len(entries),
                "scale_mismatch",
                f"index {key} mismatch",
            )
        for key in ("symbols", "refs", "manifest_symbols", "manifest_refs"):
            _require(
                isinstance(idx.get(key), int) and idx[key] >= 0,
                "index_invalid",
                f"index {key} invalid",
            )
        _require(
            idx.get("raw_rows_match_oracle") is True,
            "index_invalid",
            "index raw row oracle flag missing",
        )
        gen_files = idx.get("generation_files")
        _require(
            isinstance(gen_files, list) and len(gen_files) > 0,
            "index_size_mismatch",
            "generation_files missing",
        )
        for item in gen_files:
            _require(
                isinstance(item, dict)
                and set(item.keys()) == {"name", "bytes", "sha256"}
                and isinstance(item["bytes"], int)
                and item["bytes"] >= 0
                and re.fullmatch(r"[0-9a-f]{64}", str(item["sha256"]))
                is not None,
                "index_size_mismatch",
                "generation_files item invalid",
            )
        gen_sum = sum(item["bytes"] for item in gen_files)
        _require(
            idx.get("generation_dir_bytes") == gen_sum,
            "index_size_mismatch",
            "generation_dir_bytes mismatch",
        )
        for key in ("facts_bytes", "other_bytes", "index_dir_bytes"):
            _require(
                isinstance(idx.get(key), int) and idx[key] >= 0,
                "index_size_mismatch",
                f"index {key} invalid",
            )
        _require(
            isinstance(idx.get("facts_files"), int) and idx["facts_files"] >= 0,
            "index_size_mismatch",
            "facts_files invalid",
        )
        _require(
            idx["index_dir_bytes"]
            == idx["generation_dir_bytes"] + idx["facts_bytes"] + idx["other_bytes"],
            "index_size_mismatch",
            "index_dir_bytes is not sum of published categories",
        )
        _require(
            idx["index_dir_bytes"] > 0 and idx["facts_files"] > 0,
            "index_size_mismatch",
            "index size/files must be positive",
        )
    build_by_label: dict[str, dict[str, Any]] = {}
    for b in builds:
        _require(isinstance(b, dict), "build_invalid", "build item")
        label = b.get("generation")
        _require(label in gen_by_label and label not in build_by_label, "build_invalid", "build generation invalid")
        build_by_label[label] = b
        _exact_keys(
            b,
            {
                "generation", "wall_s", "peak_rss_kb", "exit", "facts",
                "measurement_tool", "rayon_threads",
            },
            "build_invalid",
            "build item",
        )
        _require(
            isinstance(b["wall_s"], (int, float)) and b["wall_s"] > 0,
            "build_invalid",
            "build wall_s must be positive",
        )
        _require(b["exit"] == 0, "build_invalid", "build exit must be 0")
        _require(
            b["measurement_tool"] in ("usr_bin_time_v", "wall_only"),
            "build_invalid",
            "build measurement_tool invalid",
        )
        if b["measurement_tool"] == "usr_bin_time_v":
            _require(
                isinstance(b["peak_rss_kb"], int) and b["peak_rss_kb"] >= 1024,
                "build_invalid",
                "build peak_rss_kb invalid for time -v",
            )
        else:
            _require(
                b["peak_rss_kb"] is None
                or (isinstance(b["peak_rss_kb"], int) and b["peak_rss_kb"] >= 0),
                "build_invalid",
                "build peak_rss_kb invalid",
            )
        _require(
            isinstance(b["rayon_threads"], int) and b["rayon_threads"] >= 1,
            "build_invalid",
            "build rayon_threads invalid",
        )
        facts = b["facts"]
        _require(isinstance(facts, dict), "build_invalid", "build facts missing")
        _require(
            set(facts.keys()) == {"hits", "misses"}
            and facts["hits"] == 0
            and isinstance(facts["misses"], int)
            and facts["misses"] == len(entries_by_label[label]),
            "build_invalid",
            "build facts must be fresh 0 hits / files misses",
        )
    server_by_label: dict[str, dict[str, Any]] = {}
    for srv in servers:
        _require(isinstance(srv, dict), "server_resource_invalid", "server item")
        label = srv.get("generation")
        _require(label in gen_by_label and label not in server_by_label, "server_resource_invalid", "server generation invalid")
        server_by_label[label] = srv
        _require(
            srv.get("pin") == gen_by_label[label]["pin"],
            "identity_mismatch",
            "server pin mismatch",
        )
        _require(
            srv.get("tree_descendants_enabled") is True,
            "server_resource_invalid",
            "benchmark server must enable --tree-descendants",
        )
        _require(
            isinstance(srv.get("start_wall_s"), (int, float))
            and srv["start_wall_s"] > 0,
            "server_resource_invalid",
            "server start_wall_s invalid",
        )
        _verify_rss(srv.get("warm_rss"), f"server[{label}].warm_rss")
        cold = srv.get("cold_reopen")
        _require(isinstance(cold, dict), "server_resource_invalid", "cold_reopen missing")
        _exact_keys(
            cold,
            {"reopened", "start_wall_s", "rss"},
            "server_resource_invalid",
            f"server[{label}].cold_reopen",
        )
        _require(cold["reopened"] is True, "server_resource_invalid", "cold reopen not marked")
        _require(
            isinstance(cold["start_wall_s"], (int, float))
            and cold["start_wall_s"] > 0,
            "server_resource_invalid",
            "cold reopen start_wall_s invalid",
        )
        _verify_rss(cold.get("rss"), f"server[{label}].cold_reopen.rss")

    # Query manifest.
    qm = report["query_manifest"]
    _exact_keys(
        qm,
        {"schema_version", "queries", "bindings", "digest_sha256"},
        "manifest_mismatch",
        "query_manifest",
    )
    _require(qm["schema_version"] == SCHEMA_VERSION, "manifest_mismatch", "manifest schema_version")
    manifest_queries = qm["queries"]
    _require(
        isinstance(manifest_queries, list) and manifest_queries,
        "manifest_mismatch",
        "manifest queries missing",
    )
    bindings = qm["bindings"]
    _exact_keys(
        bindings,
        {
            "binary_sha256", "repo_commit", "index_format", "harness_sha256",
            "primary_generation", "corpus_files", "corpus_paths_sha256",
            "corpus_metadata_sha256", "generations", "warmup_requests",
            "measured_warm_requests", "cold_requests",
        },
        "manifest_mismatch",
        "query_manifest.bindings",
    )
    bound_harness = bindings["harness_sha256"]
    _require(
        isinstance(bound_harness, str)
        and re.fullmatch(r"[0-9a-f]{64}", bound_harness) is not None,
        "manifest_mismatch",
        "query manifest bound harness_sha256 invalid",
    )
    _require(
        bound_harness == identity["harness_sha256"],
        "scale_mismatch",
        "query manifest harness binding does not match current harness identity",
    )
    expected_gen_bindings = [
        {
            "label": g["label"],
            "files": g["files"],
            "pin": g["pin"],
            "paths_sha256": g["paths_sha256"],
            "metadata_sha256": g["metadata_sha256"],
        }
        for g in generations
    ]
    expected_bindings = {
        "binary_sha256": identity["binary_sha256"],
        "repo_commit": identity["repo_commit"],
        "index_format": identity["index_format"],
        "harness_sha256": bound_harness,
        "primary_generation": primary_label,
        "corpus_files": corpus["files"],
        "corpus_paths_sha256": corpus["paths_sha256"],
        "corpus_metadata_sha256": corpus["metadata_sha256"],
        "generations": expected_gen_bindings,
        "warmup_requests": measurement["warmup_requests"],
        "measured_warm_requests": measurement["measured_warm_requests"],
        "cold_requests": measurement["cold_requests"],
    }
    _require(
        bindings == expected_bindings,
        "scale_mismatch",
        "query manifest bindings differ from identity/corpus/measurement",
    )
    manifest_digest_body = {
        "schema_version": qm["schema_version"],
        "queries": manifest_queries,
        "bindings": bindings,
    }
    _require(
        qm["digest_sha256"] == canonical_digest(manifest_digest_body),
        "manifest_digest_mismatch",
        "query manifest digest mismatch",
    )
    manifest_by_id: dict[str, dict[str, Any]] = {}
    routes_covered: set[str] = set()
    for mq in manifest_queries:
        _require(isinstance(mq, dict), "manifest_mismatch", "manifest query not object")
        _exact_keys(
            mq,
            {"query_id", "route", "variant", "category", "tags", "generation", "params"},
            "manifest_mismatch",
            "manifest query",
        )
        qid = mq["query_id"]
        _require(
            isinstance(qid, str) and qid and qid not in manifest_by_id,
            "query_duplicate",
            f"duplicate/invalid manifest query_id {qid!r}",
        )
        manifest_by_id[qid] = mq
        _require(
            mq["route"] in REQUIRED_ROUTES,
            "manifest_mismatch",
            f"unknown route {mq['route']}",
        )
        routes_covered.add(mq["route"])
        _require(
            isinstance(mq["variant"], str) and mq["variant"]
            and isinstance(mq["category"], str) and mq["category"]
            and isinstance(mq["tags"], list)
            and mq["tags"]
            and all(isinstance(t, str) and t for t in mq["tags"]),
            "manifest_mismatch",
            "manifest query metadata invalid",
        )
        gen_label = mq["generation"]
        _require(gen_label in gen_by_label, "manifest_mismatch", "manifest query generation unknown")
        params = mq["params"]
        _require(isinstance(params, dict), "manifest_mismatch", "manifest params not object")
        _require(
            set(params.keys()).issubset(ALLOWED_PARAM_KEYS),
            "manifest_mismatch",
            "manifest query contains unknown parameter",
        )
        _require(
            params.get("snapshot_id") == gen_by_label[gen_label]["pin"],
            "identity_mismatch",
            f"query {qid} snapshot_id does not match fixed pin",
        )
    _require(
        routes_covered == set(REQUIRED_ROUTES),
        "coverage_mismatch",
        f"manifest must cover all required routes; missing={sorted(set(REQUIRED_ROUTES) - routes_covered)}",
    )
    # Freeze the complete query matrix from reconstructed corpus + fixed
    # fixture_specs + per-generation pins.  This catches coordinated deletion or
    # substitution of whole queries even when the manifest digest is recomputed.
    frozen_manifest_queries, frozen_results, expected_oracles_by_id = (
        _frozen_manifest_expectations(
            fixture_kind, generations, entries_by_label, gen_by_label
        )
    )
    _require(
        manifest_queries == frozen_manifest_queries,
        "manifest_mismatch",
        "report query manifest differs from frozen fixture_specs query matrix",
    )

    results = report["queries"]
    _require(isinstance(results, list), "schema_error", "queries results list")
    results_by_id: dict[str, dict[str, Any]] = {}
    for res in results:
        _require(isinstance(res, dict), "schema_error", "query result not object")
        allowed_res_keys = {
            "query_id", "oracle", "capture", "requests", "summary",
        }
        if "pagination" in res:
            allowed_res_keys.add("pagination")
        if "pagination_continuation_of" in res:
            allowed_res_keys.add("pagination_continuation_of")
        _exact_keys(
            res,
            allowed_res_keys,
            "schema_error",
            "query result",
        )
        qid = res["query_id"]
        _require(
            isinstance(qid, str) and qid and qid not in results_by_id,
            "query_duplicate",
            f"duplicate/invalid result query_id {qid!r}",
        )
        results_by_id[qid] = res
    _require(
        set(results_by_id.keys()) == set(manifest_by_id.keys()),
        "query_missing",
        "query results do not match manifest query ids",
    )
    _require(
        [r["query_id"] for r in results]
        == [q["query_id"] for q in frozen_manifest_queries],
        "manifest_mismatch",
        "result query order/ids differ from frozen manifest",
    )
    frozen_results_by_id = {r["query_id"]: r for r in frozen_results}
    for frozen_res in frozen_results:
        res = results_by_id[frozen_res["query_id"]]
        expected_pagination = {
            key: frozen_res[key]
            for key in ("pagination", "pagination_continuation_of")
            if key in frozen_res
        }
        actual_pagination = {
            key: res[key]
            for key in ("pagination", "pagination_continuation_of")
            if key in res
        }
        _require(
            actual_pagination == expected_pagination,
            "pagination_mismatch",
            f"result pagination metadata differs from frozen chain for {frozen_res['query_id']}",
        )

    global_request_ids: set[str] = set()
    total_requests = 0
    pagination_owner: dict[str, str] = {}
    continuation_refs: dict[str, int] = {}
    continuation_children: dict[str, list[str]] = {}

    for mq in manifest_queries:
        qid = mq["query_id"]
        res = results_by_id[qid]
        route = mq["route"]
        params = mq["params"]
        gen_label = mq["generation"]
        gen = gen_by_label[gen_label]
        pin = gen["pin"]
        # Independent oracle frozen from raw corpus + fixed fixture specs.
        expected = expected_oracles_by_id[qid]
        expected_public = oracle_public_fields(expected, route)
        stored_oracle = res["oracle"]
        _exact_keys(
            stored_oracle,
            {
                "expected_status", "expected_code", "expected_payload_sha256",
                "expected_result_count", "expected_partial", "expected_empty",
                "expected_truncated", "expected_complete",
                "expected_next_cursor_present", "candidate_count",
                "work_availability",
            },
            "oracle_mismatch",
            f"oracle[{qid}]",
        )
        _require(
            stored_oracle == expected_public,
            "oracle_mismatch",
            f"stored oracle differs from independent recomputation for {qid}",
        )
        capture = res["capture"]
        _exact_keys(
            capture,
            {"request_id", "status", "payload"},
            "schema_error",
            f"capture[{qid}]",
        )
        expected_status = expected["status"]
        _require(
            capture["status"] == expected_status,
            "status_mismatch",
            f"capture status mismatch for {qid}",
        )
        if expected_status == 200:
            _require(
                capture["payload"] == expected["payload"],
                "payload_mismatch",
                f"captured payload differs from independent oracle for {qid}",
            )
            capture_digest = canonical_digest(capture["payload"])
            _require(
                capture_digest == expected_public["expected_payload_sha256"],
                "payload_mismatch",
                f"capture digest mismatch for {qid}",
            )
        else:
            payload = capture["payload"]
            _exact_keys(
                payload,
                {"error", "code", "retryable"},
                "payload_mismatch",
                f"error payload[{qid}]",
            )
            _require(
                payload["code"] == expected.get("error_code")
                and payload["retryable"] is False
                and isinstance(payload["error"], str)
                and payload["error"],
                "payload_mismatch",
                f"error payload mismatch for {qid}",
            )
            capture_digest = canonical_digest(payload)
        expected_metrics = response_metrics(
            route, expected_status, expected.get("payload")
        )
        expected_work = expected_metrics["work"]

        requests = res["requests"]
        _require(isinstance(requests, list), "schema_error", f"requests[{qid}]")
        phases: dict[str, list[dict[str, Any]]] = {
            "warmup": [],
            "warm": [],
            "cold": [],
        }
        request_by_id: dict[str, dict[str, Any]] = {}
        query_seen_seq: set[tuple[str, int]] = set()
        for req in requests:
            _require(isinstance(req, dict), "schema_error", "request not object")
            _exact_keys(
                req,
                {
                    "request_id", "phase", "seq", "status", "outcome",
                    "latency_ms", "body_bytes", "response_sha256",
                    "result_count", "partial", "empty", "truncated",
                    "complete", "next_cursor_present", "work",
                },
                "schema_error",
                f"request[{qid}]",
            )
            rid = req["request_id"]
            _require(
                isinstance(rid, str) and rid and rid not in request_by_id,
                "request_duplicate",
                f"missing/duplicate request id {rid!r} in {qid}",
            )
            _require(
                rid not in global_request_ids,
                "request_duplicate",
                f"duplicate global request id {rid!r}",
            )
            global_request_ids.add(rid)
            request_by_id[rid] = req
            phase = req["phase"]
            _require(phase in phases, "outcome_mismatch", f"invalid phase {phase!r}")
            seq = req["seq"]
            _require(
                isinstance(seq, int)
                and seq >= 0
                and (phase, seq) not in query_seen_seq,
                "request_duplicate",
                f"missing/duplicate seq {seq!r} in {qid}/{phase}",
            )
            query_seen_seq.add((phase, seq))
            phases[phase].append(req)
            _require(
                isinstance(req["status"], int)
                and req["status"] == expected_status,
                "status_mismatch",
                f"request status mismatch {qid}/{rid}",
            )
            _require(
                req["response_sha256"] == capture_digest,
                "payload_mismatch",
                f"request response digest differs from capture {qid}/{rid}",
            )
            _require(
                isinstance(req["latency_ms"], (int, float))
                and not isinstance(req["latency_ms"], bool)
                and math.isfinite(req["latency_ms"])
                and req["latency_ms"] >= 0,
                "event_invalid",
                f"latency must be finite and >=0 {qid}/{rid}",
            )
            _require(
                isinstance(req["body_bytes"], int)
                and not isinstance(req["body_bytes"], bool)
                and req["body_bytes"] >= 0,
                "event_invalid",
                f"body_bytes invalid {qid}/{rid}",
            )
            # Every accepted benchmark request is a typed HTTP JSON response
            # (including expected 404/409/error statuses); it must have a real
            # non-empty body and complete within the real HTTP deadline.
            # Transport timeout/error requests are failure evidence and never
            # valid success-report events.
            _require(
                req["body_bytes"] > 0,
                "event_invalid",
                f"accepted HTTP JSON response must have body_bytes > 0 {qid}/{rid}",
            )
            _require(
                req["latency_ms"] <= timeout_ms,
                "event_invalid",
                f"accepted HTTP JSON latency {req['latency_ms']} ms exceeds real http_timeout_s deadline {timeout_ms} ms {qid}/{rid}",
            )
            for field in (
                "outcome", "result_count", "partial", "empty", "truncated",
                "complete", "next_cursor_present", "work",
            ):
                _require(
                    req[field] == expected_metrics[field],
                    "outcome_mismatch"
                    if field in ("outcome", "partial", "empty")
                    else "work_mismatch" if field == "work" else "payload_mismatch",
                    f"request {field} mismatch {qid}/{rid}: {req[field]!r} != {expected_metrics[field]!r}",
                )
            if expected_public["work_availability"]["available"]:
                _require(
                    req["work"] == expected_work,
                    "work_mismatch",
                    f"work counters mismatch {qid}/{rid}",
                )
            else:
                _require(
                    req["work"] is None,
                    "work_mismatch",
                    f"unavailable route must not fabricate work counters {qid}",
                )
        expected_counts = {
            "warmup": measurement["warmup_requests"],
            "warm": measurement["measured_warm_requests"],
            "cold": measurement["cold_requests"],
        }
        for phase, want_n in expected_counts.items():
            got = phases[phase]
            _require(
                len(got) == want_n,
                "request_count_mismatch",
                f"{qid}/{phase} request count {len(got)} != {want_n}",
            )
            seqs = sorted(r["seq"] for r in got)
            _require(
                seqs == list(range(want_n)),
                "request_missing",
                f"{qid}/{phase} request sequence has missing/duplicate entries",
            )
        _require(
            len(phases["warm"]) >= MIN_WARM_SAMPLES,
            "measurement_invalid",
            f"{qid} has fewer than 20 measured warm samples",
        )
        _require(
            capture["request_id"] in request_by_id,
            "request_missing",
            f"capture request id missing for {qid}",
        )
        _require(
            request_by_id[capture["request_id"]]["phase"] == "warm",
            "measurement_invalid",
            f"capture request must be from warm phase for {qid}",
        )
        summary = res["summary"]
        _exact_keys(
            summary,
            {"warmup", "warm", "cold"},
            "summary_mismatch",
            f"summary[{qid}]",
        )
        for phase in ("warmup", "warm", "cold"):
            _verify_summary_phase(
                phases[phase], phase, summary[phase], f"summary[{qid}].{phase}"
            )

        # Pagination links.
        if "pagination_continuation_of" in res:
            first_id = res["pagination_continuation_of"]
            _require(
                isinstance(first_id, str) and first_id in results_by_id and first_id != qid,
                "pagination_mismatch",
                f"continuation {qid} references missing first query",
            )
            _require(
                "cursor" in params and isinstance(params["cursor"], str),
                "cursor_mismatch",
                f"continuation {qid} has no cursor parameter",
            )
            continuation_refs[first_id] = continuation_refs.get(first_id, 0) + 1
            continuation_children.setdefault(first_id, []).append(qid)
            first_mq = manifest_by_id[first_id]
            _require(
                first_mq["route"] == route
                and first_mq["generation"] == gen_label,
                "cursor_cross_generation",
                f"continuation {qid} route/generation differs from first query",
            )
            first_capture = results_by_id[first_id]["capture"]
            first_payload = first_capture["payload"]
            _require(
                isinstance(first_payload, dict),
                "pagination_mismatch",
                f"first page capture missing for {first_id}",
            )
            expected_first = expected_oracles_by_id[first_id]
            expected_cursor = expected_first["payload"].get("next_cursor")
            _require(
                expected_cursor is not None,
                "pagination_mismatch",
                f"first query {first_id} unexpectedly has no cursor",
            )
            _require(
                params["cursor"] == expected_cursor,
                "cursor_mismatch",
                f"continuation {qid} cursor differs from independently computed first cursor",
            )
            if first_mq["route"] == ROUTE_FILES_PREFIX:
                decoded = decode_file_prefix_cursor(params["cursor"])
                _require(
                    decoded["snapshot_id"] == pin
                    and decoded["prefix"] == first_mq["params"]["prefix"],
                    "cursor_cross_generation",
                    f"files prefix cursor binding invalid for {qid}",
                )
                first_files = first_payload["files"]
                _require(
                    decoded["last_path"] == first_files[-1]["path"],
                    "cursor_mismatch",
                    f"files prefix cursor anchor mismatch for {qid}",
                )
            elif first_mq["route"] == ROUTE_TREE:
                decoded = decode_tree_cursor(params["cursor"])
                _require(
                    decoded["snapshot_id"] == pin
                    and decoded["dir"] == first_mq["params"].get("path", "").strip("/"),
                    "cursor_cross_generation",
                    f"tree cursor binding invalid for {qid}",
                )
                first_entries = first_payload["entries"]
                last = first_entries[-1]
                _require(
                    decoded["after_kind"] == ("dir" if last["dir"] else "file")
                    and decoded["after_path"] == last["path"],
                    "cursor_mismatch",
                    f"tree cursor anchor mismatch for {qid}",
                )
            # First and continuation pages must not repeat/omit rows.
            if route == ROUTE_FILES_PREFIX:
                first_paths = [r["path"] for r in first_payload["files"]]
                cont_paths = [
                    r["path"] for r in capture["payload"]["files"]
                ]
                _require(
                    not (set(first_paths) & set(cont_paths))
                    and first_paths == sorted(first_paths, key=lambda p: p.encode("utf-8"))
                    and cont_paths == sorted(cont_paths, key=lambda p: p.encode("utf-8"))
                    and (not cont_paths or cont_paths[0] > first_paths[-1]),
                    "pagination_mismatch",
                    f"files prefix continuation repeats or reorders rows for {qid}",
                )
                _require(
                    capture["payload"]["complete"] is True,
                    "pagination_mismatch",
                    f"continuation page {qid} should be the complete final page",
                )
        if "pagination" in res:
            pag = res["pagination"]
            _exact_keys(
                pag,
                {"kind", "next_query_id", "next_cursor", "pages"},
                "pagination_mismatch",
                f"pagination[{qid}]",
            )
            next_id = pag["next_query_id"]
            _require(
                isinstance(next_id, str)
                and next_id in results_by_id
                and next_id != qid
                and pag["kind"] in ("tree_cursor", "files_prefix_cursor"),
                "pagination_mismatch",
                f"pagination next query missing/invalid for {qid}",
            )
            _require(
                results_by_id[next_id].get("pagination_continuation_of") == qid,
                "pagination_mismatch",
                f"continuation {next_id} is not linked back to {qid}",
            )
            expected_cursor = expected["payload"].get("next_cursor")
            _require(
                expected_cursor is not None
                and pag["next_cursor"] == expected_cursor
                and capture["payload"].get("next_cursor") == expected_cursor,
                "cursor_mismatch",
                f"stored/captured next cursor mismatch for {qid}",
            )
            pages = pag["pages"]
            _require(
                isinstance(pages, list)
                and pages
                == [
                    {"page": 1, "query_id": qid},
                    {"page": 2, "query_id": next_id},
                ],
                "pagination_mismatch",
                f"pagination pages missing/duplicated for {qid}",
            )
            _require(
                manifest_by_id[next_id]["params"].get("cursor") == expected_cursor,
                "pagination_mismatch",
                f"continuation manifest cursor missing/wrong for {qid}",
            )
            _require(
                manifest_by_id[next_id]["generation"] == gen_label,
                "cursor_cross_generation",
                f"continuation generation differs for {qid}",
            )
            if pag["kind"] == "files_prefix_cursor":
                decoded = decode_file_prefix_cursor(expected_cursor)
                _require(
                    decoded["snapshot_id"] == pin,
                    "cursor_cross_generation",
                    f"files prefix next cursor snapshot mismatch for {qid}",
                )
            else:
                decoded = decode_tree_cursor(expected_cursor)
                _require(
                    decoded["snapshot_id"] == pin,
                    "cursor_cross_generation",
                    f"tree next cursor snapshot mismatch for {qid}",
                )
        total_requests += len(requests)
    _require(
        all(count == 1 for count in continuation_refs.values()),
        "pagination_mismatch",
        "a pagination chain has duplicated continuation queries",
    )
    for first_id, children in continuation_children.items():
        _require(
            len(children) == 1,
            "pagination_mismatch",
            f"pagination chain has duplicated continuations for {first_id}",
        )
        first_res = results_by_id[first_id]
        _require(
            "pagination" in first_res
            and first_res["pagination"].get("next_query_id") == children[0],
            "pagination_mismatch",
            f"pagination chain missing first-page metadata for {first_id}",
        )
    for res in results:
        if "pagination" in res:
            _require(
                continuation_refs.get(res["query_id"], 0) == 1,
                "pagination_mismatch",
                f"pagination chain missing continuation for {res['query_id']}",
            )
    # Require real first+continuation chains for both cursor routes.
    files_prefix_cont = [
        qid for qid, mq in manifest_by_id.items()
        if mq["route"] == ROUTE_FILES_PREFIX and "cursor" in mq["params"]
    ]
    tree_cont = [
        qid for qid, mq in manifest_by_id.items()
        if mq["route"] == ROUTE_TREE and "cursor" in mq["params"]
    ]
    _require(
        len(files_prefix_cont) >= 1 and len(tree_cont) >= 1,
        "coverage_mismatch",
        "manifest must include actual tree and files/prefix continuation pages",
    )
    tree_variants = {
        mq["variant"] for mq in manifest_queries if mq["route"] == ROUTE_TREE
    }
    _require(
        any("legacy" in v for v in tree_variants)
        and any("paginated" in v or "page" in v for v in tree_variants),
        "coverage_mismatch",
        "tree route must cover legacy direct children and pagination",
    )

    # Controls: every control_id is bound one-to-one to the canonical request
    # derived from the frozen manifest/results anchors, not merely an error code.
    controls = report["controls"]
    _require(isinstance(controls, list) and controls, "control_mismatch", "controls missing")
    control_by_id: dict[str, dict[str, Any]] = {}
    for ctrl in controls:
        _require(isinstance(ctrl, dict), "control_mismatch", "control not object")
        _exact_keys(
            ctrl,
            {
                "control_id", "generation", "route", "params",
                "expected_status", "expected_code", "observed",
            },
            "control_mismatch",
            "control",
        )
        cid = ctrl["control_id"]
        _require(
            isinstance(cid, str) and cid and cid not in control_by_id,
            "control_mismatch",
            f"duplicate/invalid control_id {cid!r}",
        )
        control_by_id[cid] = ctrl
        _require(
            ctrl["generation"] in gen_by_label,
            "control_mismatch",
            f"control {cid} generation invalid",
        )
        _require(
            ctrl["route"] in REQUIRED_ROUTES,
            "control_mismatch",
            f"control {cid} route invalid",
        )
        _require(
            isinstance(ctrl["params"], dict)
            and set(ctrl["params"].keys()).issubset(ALLOWED_PARAM_KEYS),
            "control_mismatch",
            f"control {cid} params invalid",
        )
        _exact_keys(
            ctrl["observed"],
            {"status", "code", "response_sha256", "body_bytes"},
            "control_mismatch",
            f"control[{cid}].observed",
        )
        obs = ctrl["observed"]
        _require(
            obs["status"] == ctrl["expected_status"]
            and obs["code"] == ctrl["expected_code"],
            "control_mismatch",
            f"control {cid} observed status/code mismatch",
        )
        _require(
            isinstance(obs["response_sha256"], str)
            and re.fullmatch(r"[0-9a-f]{64}", obs["response_sha256"]) is not None
            and isinstance(obs["body_bytes"], int)
            and not isinstance(obs["body_bytes"], bool)
            and obs["body_bytes"] > 0,
            "control_mismatch",
            f"control {cid} observed digest/body invalid",
        )
    expected_controls = _expected_control_specs(
        fixture_kind,
        frozen_manifest_queries,
        frozen_results,
        gen_by_label,
        primary_label,
    )
    _require(
        set(control_by_id.keys()) == set(expected_controls.keys()),
        "control_mismatch",
        f"control_id set differs from canonical required controls: "
        f"missing={sorted(set(expected_controls) - set(control_by_id))} "
        f"extra={sorted(set(control_by_id) - set(expected_controls))}",
    )
    for cid, expected_ctrl in expected_controls.items():
        ctrl = control_by_id[cid]
        _require(
            ctrl["generation"] == expected_ctrl["generation"]
            and ctrl["route"] == expected_ctrl["route"]
            and ctrl["params"] == expected_ctrl["params"]
            and ctrl["expected_status"] == expected_ctrl["expected_status"]
            and ctrl["expected_code"] == expected_ctrl["expected_code"],
            "control_mismatch",
            f"control {cid} request/generation/route/params does not match canonical anchor",
        )

    limitations = report["limitations"]
    _require(
        isinstance(limitations, list)
        and limitations
        and all(isinstance(x, str) and x for x in limitations),
        "limitations_invalid",
        "limitations must be nonempty strings",
    )
    redaction = report["redaction"]
    _exact_keys(
        redaction,
        {
            "allowlist_version", "allowlist_ok", "forbidden_hits",
            "absolute_path_scan_ok", "self_check",
        },
        "allowlist_violation",
        "redaction",
    )
    _require(
        redaction == {
            "allowlist_version": ALLOWLIST_VERSION,
            "allowlist_ok": True,
            "forbidden_hits": [],
            "absolute_path_scan_ok": True,
            "self_check": "passed",
        },
        "allowlist_violation",
        "redaction self-check fields mismatch",
    )
    return {
        "ok": True,
        "schema_version": SCHEMA_VERSION,
        "fixture": KIND_NAMES[fixture_kind],
        "generations": len(generations),
        "queries_checked": len(manifest_queries),
        "requests_checked": total_requests,
        "controls_checked": len(controls),
    }


# ---------------------------------------------------------------------------
# Run command
# ---------------------------------------------------------------------------


def _is_relative_to(child: Path, parent: Path) -> bool:
    try:
        child.relative_to(parent)
        return True
    except ValueError:
        return False


def _abs_without_resolving(path: Path) -> Path:
    return Path(os.path.abspath(os.fspath(path)))


def _check_output_path_components(abs_path: Path) -> None:
    if ".." in Path(os.fspath(abs_path)).parts:
        fail(
            "output_invalid_path",
            "benchmark output path must not contain '..' components",
        )
    parts = abs_path.parts
    if abs_path.anchor:
        current = Path(abs_path.anchor)
        rest = parts[1:]
    else:
        current = Path()
        rest = parts
    for part in rest:
        current = current / part
        if os.path.lexists(current):
            if current.is_symlink():
                fail(
                    "output_symlink",
                    "benchmark output path must not use symlink components",
                )
            if current != abs_path and not current.is_dir():
                fail(
                    "output_ancestor_not_directory",
                    "benchmark output path component is not a directory",
                )


def ensure_outside_repo(path: Path, repo_root: Path) -> Path:
    abs_path = _abs_without_resolving(Path(path))
    _check_output_path_components(abs_path)
    if os.path.lexists(abs_path) and not abs_path.is_dir():
        fail(
            "output_not_directory",
            "benchmark output path must be a directory, not a file",
        )
    resolved = abs_path.resolve()
    repo_resolved = Path(repo_root).resolve()
    if resolved == Path(resolved.anchor):
        fail(
            "output_filesystem_root",
            "benchmark output must not be a filesystem root",
        )
    home = Path.home().resolve()
    if resolved == home:
        fail(
            "output_home_directory",
            "benchmark output must not target the home directory itself",
        )
    if _is_relative_to(home, resolved):
        fail(
            "output_home_ancestor",
            "benchmark output must not be an ancestor of the home directory",
        )
    if resolved == repo_resolved or _is_relative_to(resolved, repo_resolved):
        fail(
            "output_inside_repository",
            "benchmark output/scratch must be outside the repository tree",
        )
    if _is_relative_to(repo_resolved, resolved):
        fail(
            "output_repo_ancestor",
            "benchmark output must not be the repository or one of its ancestors",
        )
    return resolved


def _validate_output_marker(directory: Path, harness_sha256: str) -> dict[str, Any]:
    marker_path = directory / OUTPUT_MARKER_NAME
    if not os.path.lexists(marker_path):
        fail(
            "output_marker_missing",
            "existing output directory has no dedicated benchmark marker; refusing to reuse or delete",
        )
    try:
        marker_stat = os.lstat(str(marker_path))
    except OSError:
        fail("output_marker_invalid", "benchmark output marker unreadable")
    if (
        stat.S_ISLNK(marker_stat.st_mode)
        or not stat.S_ISREG(marker_stat.st_mode)
    ):
        fail(
            "output_marker_invalid",
            "benchmark output marker must be a regular file",
        )
    if int(marker_stat.st_nlink) != 1:
        fail(
            "output_marker_invalid",
            "benchmark output marker must not be a hardlink",
        )
    try:
        marker = json.loads(marker_path.read_text(encoding="utf-8"))
    except Exception as exc:
        fail("output_marker_invalid", f"benchmark output marker is not valid JSON: {exc}")
    if not isinstance(marker, dict) or set(marker.keys()) != {
        "kind",
        "schema_version",
        "harness_sha256",
    }:
        fail(
            "output_marker_mismatch",
            "benchmark output marker fields are not recognized",
        )
    if (
        marker.get("kind") != OUTPUT_MARKER_KIND
        or marker.get("schema_version") != OUTPUT_MARKER_SCHEMA_VERSION
    ):
        fail(
            "output_marker_mismatch",
            "benchmark output marker kind/schema does not match this tool",
        )
    if marker.get("harness_sha256") != harness_sha256:
        fail(
            "output_marker_mismatch",
            "benchmark output marker harness identity does not match this tool",
        )
    return marker


def _output_marker_bytes(harness_sha256: str) -> bytes:
    return (
        json.dumps(
            {
                "kind": OUTPUT_MARKER_KIND,
                "schema_version": OUTPUT_MARKER_SCHEMA_VERSION,
                "harness_sha256": harness_sha256,
            },
            ensure_ascii=False,
            indent=2,
            sort_keys=True,
        )
        + "\n"
    ).encode("utf-8")


def prepare_output_directory(
    path: Path,
    repo_root: Path,
    harness_sha256: str,
    *,
    force: bool = False,
    allow_existing_marked: bool = False,
) -> Path:
    resolved = ensure_outside_repo(Path(path), repo_root)
    if os.path.lexists(resolved):
        if not resolved.is_dir():
            fail(
                "output_not_directory",
                "benchmark output path must be a directory, not a file",
            )
        _validate_output_marker(resolved, harness_sha256)
        if force:
            # Only a directory carrying this exact tool's dedicated marker is
            # authorized for recursive cleanup. Re-validate immediately before
            # removing anything so wrong/partial markers never delete data.
            _validate_output_marker(resolved, harness_sha256)
            shutil.rmtree(resolved)
        elif allow_existing_marked:
            return resolved
        else:
            fail("output_exists", f"output exists (use --force): {path}")
    if not os.path.lexists(resolved):
        resolved.mkdir(parents=True, exist_ok=True)
    _safe_write_bytes(resolved / OUTPUT_MARKER_NAME, _output_marker_bytes(harness_sha256))
    return resolved


def _safe_write_bytes(path: Path, data: bytes) -> None:
    """Atomically write a regular, non-linked target without following links.

    The temporary file is created exclusively in the same directory and
    os.replace swaps the directory entry, so an existing symlink/hardlink target
    is rejected (never followed) and external sentinel files are never touched.
    """
    parent = path.parent
    if not os.path.isdir(str(parent)) or os.path.islink(str(parent)):
        fail("output_target_invalid", "write target parent must be a real directory")
    if os.path.lexists(str(path)):
        try:
            target_stat = os.lstat(str(path))
        except OSError:
            fail("output_target_invalid", "existing write target is unreadable")
        if stat.S_ISLNK(target_stat.st_mode):
            fail("output_target_symlink", "refusing to overwrite symlink target")
        if not stat.S_ISREG(target_stat.st_mode):
            fail("output_target_not_regular", "refusing to overwrite non-regular target")
        if int(target_stat.st_nlink) != 1:
            fail("output_target_hardlink", "refusing to overwrite hardlinked target")
    fd, tmp_name = tempfile.mkstemp(
        prefix=".openxref-nav-tmp-", dir=str(parent)
    )
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp_name, path)
    except BaseException:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def write_json(path: Path, obj: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    data = (
        json.dumps(obj, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    ).encode("utf-8")
    _safe_write_bytes(path, data)


def run_command(args: argparse.Namespace) -> int:
    repo_root = Path(__file__).resolve().parent.parent
    out_input = Path(args.out)
    out = ensure_outside_repo(out_input, repo_root)
    harness_sha256 = sha256_file(Path(__file__).resolve())
    out_prepared = False
    files = args.files
    if files is None:
        files = argparse_default_files(args.fixture)
    if files < 1:
        fail("invalid_files", "--files must be positive")
    if args.fixture == "synthetic" and files >= 1_000_000:
        preflight = resource_preflight(files, out, bool(args.allow_1m))
        if not args.allow_1m or not preflight["resource_estimate_ok"]:
            out = prepare_output_directory(
                out_input,
                repo_root,
                harness_sha256,
                force=bool(args.force),
            )
            out_prepared = True
            write_json(out / "preflight.json", preflight)
            if not args.allow_1m:
                print(json.dumps(preflight, ensure_ascii=False, indent=2))
                print(
                    "1M run requires --allow-1m (opt-in) after resource preflight; "
                    "no 1M measurements were produced",
                    file=sys.stderr,
                )
                return 2
            print(json.dumps(preflight, ensure_ascii=False, indent=2))
            print("resource preflight blocked 1M run", file=sys.stderr)
            return 1
    if args.fixture == "synthetic" and files < 64:
        fail("invalid_files", "synthetic fixture requires --files >= 64")
    binary = str(Path(args.binary).resolve())
    if not Path(binary).is_file():
        fail("binary_missing", f"binary not found: {args.binary}")
    if args.samples < MIN_WARM_SAMPLES:
        fail("invalid_samples", f"--samples must be >= {MIN_WARM_SAMPLES}")
    if args.warmup < 1:
        fail("invalid_warmup", "--warmup must be >= 1")
    if args.cold < 1:
        fail("invalid_cold", "--cold must be >= 1")
    if not out_prepared:
        out = prepare_output_directory(
            out_input,
            repo_root,
            harness_sha256,
            force=bool(args.force),
        )
    if args.fixture == "synthetic" and files >= 1_000_000:
        # allow-1m + sufficient resource preflight: record preflight evidence
        # in the dedicated output before the opt-in 1M run proceeds.
        write_json(out / "preflight.json", resource_preflight(files, out, True))
    scratch = out / "scratch"
    scratch.mkdir()
    corpus_dir = scratch / "corpus"
    time_bin = (
        "/usr/bin/time"
        if os.name != "nt" and Path("/usr/bin/time").exists()
        else None
    )
    info = tool_info(binary)
    identity = {
        **info,
        "harness_sha256": harness_sha256,
        "build_fingerprint_sha256": "",
    }
    identity_body = {k: v for k, v in identity.items() if k != "build_fingerprint_sha256"}
    identity["build_fingerprint_sha256"] = canonical_digest(identity_body)
    env_public = environment(out)
    measurement_public = {
        "warmup_requests": args.warmup,
        "measured_warm_requests": args.samples,
        "cold_requests": args.cold,
        "http_timeout_s": args.http_timeout,
        "latency_unit": "ms",
        "percentile_method": "nearest_rank",
        "warm_cold_separated": True,
    }

    # ------------------------------------------------------------------
    # Corpus preparation
    # ------------------------------------------------------------------
    entries_by_label: dict[str, list[dict[str, Any]]] = {}
    source_dirs: dict[str, Path] = {}
    corpus_public: dict[str, Any] = {
        "fixture_id": args.fixture,
        "kind": "",
        "primary_generation": "serving",
        "generations": [],
    }
    embedded_text_labels: set[str] = set()
    if args.fixture == "synthetic":
        corpus_public["kind"] = KIND_SYNTHETIC
        entries = synthetic_entries(files, args.seed)
        entries_by_label["serving"] = entries
        corpus_public["generator"] = {
            "name": HARNESS_NAME,
            "version": SYNTHETIC_GENERATOR_VERSION,
            "seed": args.seed,
            "files_requested": files,
        }
        corpus_public["upstream"] = None
        corpus_public["generations"] = [
            {
                "label": "serving",
                "files": len(entries),
                "paths_sha256": paths_digest([e["path"] for e in entries]),
                "metadata_sha256": metadata_digest(entries),
                "pin": "",
            }
        ]
        for e in entries:
            p = corpus_dir / e["path"]
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(e["text"].encode("utf-8"))
            os.utime(p, ns=(e["mtime"] * 1_000_000, e["mtime"] * 1_000_000))
        source_dirs["serving"] = corpus_dir
    elif args.fixture == "linux":
        corpus_public["kind"] = KIND_LINUX
        if not args.linux_slice_dir:
            fail(
                "linux_slice_missing",
                "--fixture linux requires --linux-slice-dir with the public "
                "Linux v6.12 7-file sched slice",
            )
        slice_dir = Path(args.linux_slice_dir).resolve()
        if not slice_dir.is_dir():
            fail("linux_slice_missing", "linux slice directory not found")
        file_texts: dict[str, str] = {}
        for want in LINUX_SLICE_FILES:
            p = slice_dir / want["path"]
            if not p.is_file():
                fail("linux_slice_invalid", f"missing slice file {want['path']}")
            data = p.read_bytes()
            if len(data) != want["bytes"] or sha256_bytes(data) != want["sha256"]:
                fail("linux_slice_invalid", f"slice file hash/size mismatch: {want['path']}")
            try:
                text = data.decode("utf-8")
            except UnicodeDecodeError:
                fail("linux_slice_invalid", f"slice file is not UTF-8: {want['path']}")
            file_texts[want["path"]] = text
        repo_dir = scratch / "git-repo"
        gen_files = {path: text for path, text in file_texts.items()}
        base_mtime = 1_700_003_000_000
        mtime_by_path = {
            p: base_mtime + i * 1000
            for i, p in enumerate(
                sorted(gen_files.keys(), key=lambda x: x.encode("utf-8"))
            )
        }
        commits, tree_blobs = create_git_fixture(
            repo_dir,
            [
                {
                    "label": "serving",
                    "files": gen_files,
                    "date": "2026-01-03T00:00:00 +0000",
                    "message": "public linux v6.12 sched 7-file slice",
                }
            ],
        )
        records = tree_blobs["serving"]
        if sorted(r["path"] for r in records) != sorted(LINUX_ENTRY_BY_PATH.keys()):
            fail("git_tree_mismatch", "raw git ls-tree paths differ from public manifest")
        entries = []
        for rec in records:
            path = rec["path"]
            want = LINUX_ENTRY_BY_PATH[path]
            blob_sha = hashlib.sha1(
                f"blob {len(rec['bytes'])}\x00".encode("ascii") + rec["bytes"]
            ).hexdigest()
            if blob_sha != want["git_blob_sha1"]:
                fail("git_blob_mismatch", f"git blob sha1 mismatch for {path}")
            text = rec["bytes"].decode("utf-8")
            entries.append(
                {
                    "path": path,
                    "lang": want["lang"],
                    "size": len(rec["bytes"]),
                    "mtime": mtime_by_path[path],
                    "sha256": sha256_bytes(rec["bytes"]),
                    "text": text,
                }
            )
        entries.sort(key=lambda e: e["path"].encode("utf-8"))
        entries_by_label["serving"] = entries
        src = scratch / "src-serving"
        materialize_git_tree(repo_dir, commits["serving"], src, mtime_by_path)
        source_dirs["serving"] = src
        corpus_public["upstream"] = {
            "repository": LINUX_SLICE_REPOSITORY,
            "tag": LINUX_SLICE_TAG,
            "commit": LINUX_SLICE_COMMIT,
            "source_template": LINUX_SLICE_SOURCE_TEMPLATE,
            "file_count": len(LINUX_SLICE_FILES),
            "total_bytes": LINUX_SLICE_TOTAL_BYTES,
            "files": [
                {
                    "path": f["path"],
                    "bytes": f["bytes"],
                    "sha256": f["sha256"],
                    "git_blob_sha1": f["git_blob_sha1"],
                }
                for f in LINUX_SLICE_FILES
            ],
        }
        corpus_public["generations"] = [
            {
                "label": "serving",
                "files": len(entries),
                "paths_sha256": paths_digest([e["path"] for e in entries]),
                "metadata_sha256": metadata_digest(entries),
                "pin": "",
                "commit": commits["serving"],
                "entries": public_entries(entries, LINUX_EMBED_TEXT_PATHS),
            }
        ]
        embedded_text_labels.add("serving")
    elif args.fixture == "smoke":
        corpus_public["kind"] = KIND_SMOKE
        corpus_public["primary_generation"] = "A"
        corpus_public["generator"] = {
            "name": HARNESS_NAME,
            "version": SYNTHETIC_GENERATOR_VERSION,
            "seed": args.seed,
            "files_requested": len(SMOKE_A_PATHS),
        }
        corpus_public["upstream"] = None
        files_by_label = {
            "A": {p: smoke_content_for("A", p) for p in SMOKE_A_PATHS},
            "B": {p: smoke_content_for("B", p) for p in SMOKE_B_PATHS},
        }
        repo_dir = scratch / "git-repo"
        commits, tree_blobs = create_git_fixture(
            repo_dir,
            [
                {
                    "label": "A",
                    "files": files_by_label["A"],
                    "date": "2026-01-01T00:00:00 +0000",
                    "message": "smoke fixture A",
                },
                {
                    "label": "B",
                    "files": files_by_label["B"],
                    "date": "2026-01-02T00:00:00 +0000",
                    "message": "smoke fixture B rename/same-path",
                },
            ],
        )
        for label in ("A", "B"):
            raw_entries = smoke_entries(label, sorted(files_by_label[label].keys()))
            by_path = {e["path"]: e for e in raw_entries}
            records = tree_blobs[label]
            if sorted(r["path"] for r in records) != sorted(by_path.keys()):
                fail("git_tree_mismatch", f"raw git ls-tree paths differ for smoke {label}")
            entries = []
            for rec in records:
                path = rec["path"]
                base = by_path[path]
                if rec["bytes"] != base["text"].encode("utf-8"):
                    fail("git_blob_mismatch", f"git blob differs for {label}:{path}")
                entries.append(base)
            entries_by_label[label] = entries
            src = scratch / f"src-{label.lower()}"
            materialize_git_tree(
                repo_dir,
                commits[label],
                src,
                {e["path"]: e["mtime"] for e in entries},
            )
            source_dirs[label] = src
            corpus_public["generations"].append(
                {
                    "label": label,
                    "files": len(entries),
                    "paths_sha256": paths_digest([e["path"] for e in entries]),
                    "metadata_sha256": metadata_digest(entries),
                    "pin": "",
                    "commit": commits[label],
                    "entries": public_entries(entries),
                }
            )
            embedded_text_labels.add(label)
    else:
        fail("fixture_invalid", f"unknown fixture {args.fixture}")

    primary_label = corpus_public["primary_generation"]
    primary_entries = entries_by_label[primary_label]
    corpus_public["files"] = len(primary_entries)
    corpus_public["paths_sha256"] = paths_digest([e["path"] for e in primary_entries])
    corpus_public["metadata_sha256"] = metadata_digest(primary_entries)
    corpus_public["features"] = compute_features([e["path"] for e in primary_entries])

    # ------------------------------------------------------------------
    # Index each generation
    # ------------------------------------------------------------------
    indexes_public: list[dict[str, Any]] = []
    builds_public: list[dict[str, Any]] = []
    pins: dict[str, str] = {}
    for label, entries in entries_by_label.items():
        index_dir = scratch / f"index-{label.lower()}"
        pin, idx_pub, build_pub, _ = build_and_inspect_index(
            binary,
            source_dirs[label],
            index_dir,
            entries=entries,
            threads=args.threads,
            timeout=args.command_timeout,
            time_bin=time_bin,
        )
        pins[label] = pin
        idx_pub["generation"] = label
        build_pub["generation"] = label
        indexes_public.append(idx_pub)
        builds_public.append(build_pub)
        for gen in corpus_public["generations"]:
            if gen["label"] == label:
                gen["pin"] = pin
    # Ensure generator.files_requested is only in synthetic generator section;
    # for linux/smoke remove the synthetic generator placeholder if present.
    if args.fixture == "linux":
        corpus_public.pop("generator", None)
    if args.fixture == "smoke":
        # Smoke generator is provenance of deterministic fixture; keep it only
        # if verifier accepts it (it only inspects generator for synthetic).
        corpus_public.pop("generator", None)

    # ------------------------------------------------------------------
    # Build query manifest/oracles (raw corpus, never HTTP)
    # ------------------------------------------------------------------
    manifest_queries: list[dict[str, Any]] = []
    query_results: list[dict[str, Any]] = []
    expected_by_qid: dict[str, dict[str, Any]] = {}
    result_by_qid: dict[str, dict[str, Any]] = {}
    manifest_by_qid: dict[str, dict[str, Any]] = {}
    for gen in corpus_public["generations"]:
        label = gen["label"]
        entries = entries_by_label[label]
        mq, qr, expected = expand_manifest_and_oracles(
            entries,
            fixture_specs(corpus_public["kind"], label),
            gen["pin"],
            label,
        )
        manifest_queries.extend(mq)
        query_results.extend(qr)
        expected_by_qid.update(expected)
        for item in qr:
            result_by_qid[item["query_id"]] = item
        for item in mq:
            manifest_by_qid[item["query_id"]] = item

    # ------------------------------------------------------------------
    # Start servers and run warm samples
    # ------------------------------------------------------------------
    servers_state: dict[str, dict[str, Any]] = {}
    request_counter = 0

    def next_request_id() -> str:
        nonlocal request_counter
        request_counter += 1
        return f"req-{request_counter:06d}"

    def execute_request(
        port: int, route: str, params: dict[str, Any]
    ) -> dict[str, Any]:
        return http_json_request(
            port, route, params, timeout=args.http_timeout
        )

    def verify_actual(
        query_id: str, actual: dict[str, Any]
    ) -> tuple[bool, str | None]:
        expected = expected_by_qid[query_id]
        if actual["error_class"] != "none":
            return False, f"transport error {actual['error_class']} for {query_id}"
        if actual["status"] != expected["status"]:
            return (
                False,
                f"status mismatch for {query_id}: got {actual['status']} "
                f"expected {expected['status']}",
            )
        if expected["status"] == 200:
            if actual["payload"] != expected["payload"]:
                return False, f"payload mismatch for {query_id}"
        else:
            payload = actual["payload"]
            if (
                not isinstance(payload, dict)
                or payload.get("code") != expected.get("error_code")
            ):
                return False, f"error payload mismatch for {query_id}"
        return True, None

    def make_event(
        query_id: str,
        phase: str,
        seq: int,
        actual: dict[str, Any],
    ) -> dict[str, Any]:
        route = manifest_by_qid[query_id]["route"]
        payload = actual["payload"] if actual["error_class"] == "none" else None
        metrics = response_metrics(route, actual["status"], payload)
        digest = canonical_digest(payload) if payload is not None else canonical_digest(
            {"transport_error": actual["error_class"], "status": actual["status"]}
        )
        return {
            "request_id": next_request_id(),
            "phase": phase,
            "seq": seq,
            "status": actual["status"],
            "outcome": metrics["outcome"],
            "latency_ms": actual["latency_ms"],
            "body_bytes": actual["body_bytes"],
            "response_sha256": digest,
            "result_count": metrics["result_count"],
            "partial": metrics["partial"],
            "empty": metrics["empty"],
            "truncated": metrics["truncated"],
            "complete": metrics["complete"],
            "next_cursor_present": metrics["next_cursor_present"],
            "work": metrics["work"],
        }

    errors: list[str] = []
    for gen in corpus_public["generations"]:
        label = gen["label"]
        pin = gen["pin"]
        index_dir = scratch / f"index-{label.lower()}"
        proc, port, health, start_wall = start_server(
            binary,
            index_dir,
            source_dirs[label],
            pin,
            tree_descendants=True,
            timeout=args.server_timeout,
            log_path=scratch / f"serve-{label.lower()}-warm.log",
        )
        sampler = ResourceSampler(proc.pid)
        sampler.start()
        servers_state[label] = {
            "proc": proc,
            "port": port,
            "sampler": sampler,
            "start_wall_s": round(start_wall, 4),
        }

    # Warmup + measured warm samples.
    for mq in manifest_queries:
        qid = mq["query_id"]
        label = mq["generation"]
        port = servers_state[label]["port"]
        res = result_by_qid[qid]
        reqs = res["requests"]
        capture = None
        for phase, count in (
            ("warmup", args.warmup),
            ("warm", args.samples),
        ):
            for seq in range(count):
                actual = execute_request(port, mq["route"], mq["params"])
                ok, msg = verify_actual(qid, actual)
                if not ok:
                    errors.append(msg or f"verification failed for {qid}")
                event = make_event(qid, phase, seq, actual)
                reqs.append(event)
                if phase == "warm" and capture is None:
                    capture = {
                        "request_id": event["request_id"],
                        "status": actual["status"],
                        "payload": actual["payload"],
                    }
        res["capture"] = capture
        res["summary"] = {
            "warmup": {},
            "warm": {},
            "cold": {},
        }

    # ------------------------------------------------------------------
    # Controls (all warm servers are still alive for cross-gen checks)
    # ------------------------------------------------------------------
    controls: list[dict[str, Any]] = []

    def record_control(
        control_id: str,
        generation: str,
        route: str,
        params: dict[str, Any],
        expected_status: int,
        expected_code: str,
        *,
        server_generation: str | None = None,
    ) -> None:
        srv_label = server_generation or generation
        port = servers_state[srv_label]["port"]
        actual = execute_request(port, route, params)
        payload = actual["payload"] if isinstance(actual["payload"], dict) else {}
        code = payload.get("code") if isinstance(payload, dict) else None
        observed = {
            "status": actual["status"],
            "code": code,
            "response_sha256": canonical_digest(actual["payload"])
            if actual["payload"] is not None
            else canonical_digest({"status": actual["status"]}),
            "body_bytes": actual["body_bytes"],
        }
        if actual["status"] != expected_status or code != expected_code:
            errors.append(
                f"control {control_id} mismatch: status={actual['status']} "
                f"code={code!r} expected {expected_status}/{expected_code}"
            )
        controls.append(
            {
                "control_id": control_id,
                "generation": generation,
                "route": route,
                "params": params,
                "expected_status": expected_status,
                "expected_code": expected_code,
                "observed": observed,
            }
        )

    # Choose representative valid params per route from the primary server.
    primary = primary_label
    primary_pin = pins[primary]

    def first_query_params(route: str, label: str = primary) -> dict[str, Any]:
        for mq in manifest_queries:
            if mq["route"] == route and mq["generation"] == label and "cursor" not in mq["params"]:
                return dict(mq["params"])
        fail("control_setup", f"no query for route {route}")

    wrong_pin = WRONG_PIN
    for route, control_id in (
        (ROUTE_TREE, "wrong_pin_tree"),
        (ROUTE_TREE_DESC, "wrong_pin_tree_descendants"),
        (ROUTE_FILE, "wrong_pin_file"),
        (ROUTE_BASENAME, "wrong_pin_files_basename"),
        (ROUTE_BASENAME_PREFIX, "wrong_pin_files_basename_prefix"),
        (ROUTE_FILES_PREFIX, "wrong_pin_files_prefix"),
        (ROUTE_FILES_LEGACY, "wrong_pin_files_legacy"),
    ):
        params = first_query_params(route)
        params["snapshot_id"] = wrong_pin
        record_control(
            control_id, primary, route, params, 409, "snapshot_mismatch"
        )

    # Disabled descendants route on a short-lived default server.
    primary_index = scratch / f"index-{primary.lower()}"
    disabled_proc, disabled_port, _health, _start = start_server(
        binary,
        primary_index,
        source_dirs[primary],
        primary_pin,
        tree_descendants=False,
        timeout=args.server_timeout,
        log_path=scratch / "serve-disabled.log",
    )
    try:
        disabled_params = first_query_params(ROUTE_TREE_DESC)
        actual = execute_request(
            disabled_port, ROUTE_TREE_DESC, disabled_params
        )
        disabled_payload = actual["payload"] if isinstance(actual["payload"], dict) else {}
        disabled_code = disabled_payload.get("code")
        if actual["status"] != 409 or disabled_code != "tree_descendant_unavailable":
            errors.append(
                f"control tree_descendants_disabled mismatch: "
                f"{actual['status']}/{disabled_code!r}"
            )
        controls.append(
            {
                "control_id": "tree_descendants_disabled",
                "generation": primary,
                "route": ROUTE_TREE_DESC,
                "params": disabled_params,
                "expected_status": 409,
                "expected_code": "tree_descendant_unavailable",
                "observed": {
                    "status": actual["status"],
                    "code": disabled_code,
                    "response_sha256": canonical_digest(actual["payload"])
                    if actual["payload"] is not None
                    else canonical_digest({"status": actual["status"]}),
                    "body_bytes": actual["body_bytes"],
                },
            }
        )
    finally:
        stop_server(disabled_proc)

    # Cursor controls: use the first real files/prefix chain on primary.
    files_chain = next(
        (
            res for res in query_results
            if res.get("pagination", {}).get("kind") == "files_prefix_cursor"
            and manifest_by_qid[res["query_id"]]["generation"] == primary
        ),
        None,
    )
    tree_chain = next(
        (
            res for res in query_results
            if res.get("pagination", {}).get("kind") == "tree_cursor"
            and manifest_by_qid[res["query_id"]]["generation"] == primary
        ),
        None,
    )
    if files_chain is not None:
        first_mq = manifest_by_qid[files_chain["query_id"]]
        cursor_raw = files_chain["pagination"]["next_cursor"]
        decoded = decode_file_prefix_cursor(cursor_raw)
        tampered = {
            "v": 1,
            "snapshot_id": WRONG_CURSOR_PIN,
            "prefix": decoded["prefix"],
            "last_path": decoded["last_path"],
        }
        params_wrong = dict(first_mq["params"])
        params_wrong.pop("cursor", None)
        params_wrong["cursor"] = encode_file_prefix_cursor(tampered)
        record_control(
            "files_prefix_cursor_wrong_snapshot",
            primary,
            ROUTE_FILES_PREFIX,
            params_wrong,
            409,
            "snapshot_mismatch",
        )
        cont_id = files_chain["pagination"]["next_query_id"]
        params_prefix = dict(manifest_by_qid[cont_id]["params"])
        params_prefix["prefix"] = first_mq["params"].get("prefix", "") + "zzz-mismatch/"
        record_control(
            "files_prefix_cursor_prefix_mismatch",
            primary,
            ROUTE_FILES_PREFIX,
            params_prefix,
            409,
            "cursor_prefix_mismatch",
        )
    if tree_chain is not None:
        first_mq = manifest_by_qid[tree_chain["query_id"]]
        cursor_raw = tree_chain["pagination"]["next_cursor"]
        decoded = decode_tree_cursor(cursor_raw)
        tampered_tree = dict(decoded)
        tampered_tree["snapshot_id"] = WRONG_CURSOR_PIN
        params_tree = dict(first_mq["params"])
        params_tree.pop("cursor", None)
        params_tree["cursor"] = encode_tree_cursor(tampered_tree)
        record_control(
            "tree_cursor_wrong_snapshot",
            primary,
            ROUTE_TREE,
            params_tree,
            409,
            "snapshot_mismatch",
        )

    if args.fixture == "smoke":
        if files_chain is None:
            fail("control_setup", "smoke fixture missing files/prefix chain")
        a_pin = pins["A"]
        b_pin = pins["B"]
        first_mq = manifest_by_qid[files_chain["query_id"]]
        params_cross_pin = dict(first_mq["params"])
        params_cross_pin.pop("cursor", None)
        params_cross_pin["snapshot_id"] = a_pin
        record_control(
            "cross_generation_pin",
            "B",
            ROUTE_FILES_PREFIX,
            params_cross_pin,
            409,
            "snapshot_mismatch",
            server_generation="B",
        )
        params_cross_cursor = dict(first_mq["params"])
        params_cross_cursor["snapshot_id"] = b_pin
        params_cross_cursor["cursor"] = files_chain["pagination"]["next_cursor"]
        record_control(
            "cross_generation_cursor",
            "B",
            ROUTE_FILES_PREFIX,
            params_cross_cursor,
            409,
            "snapshot_mismatch",
            server_generation="B",
        )

    # Finish warm servers/samplers.
    servers_public: list[dict[str, Any]] = []
    for gen in corpus_public["generations"]:
        label = gen["label"]
        state = servers_state[label]
        stop_server(state["proc"])
        rss = state["sampler"].finish()
        state["warm_rss"] = rss

    # ------------------------------------------------------------------
    # Cold/reopen phase (separate process, separate sampler)
    # ------------------------------------------------------------------
    for gen in corpus_public["generations"]:
        label = gen["label"]
        pin = gen["pin"]
        index_dir = scratch / f"index-{label.lower()}"
        proc, port, _health, start_wall = start_server(
            binary,
            index_dir,
            source_dirs[label],
            pin,
            tree_descendants=True,
            timeout=args.server_timeout,
            log_path=scratch / f"serve-{label.lower()}-cold.log",
        )
        sampler = ResourceSampler(proc.pid)
        sampler.start()
        try:
            for mq in manifest_queries:
                if mq["generation"] != label:
                    continue
                qid = mq["query_id"]
                res = result_by_qid[qid]
                for seq in range(args.cold):
                    actual = execute_request(port, mq["route"], mq["params"])
                    ok, msg = verify_actual(qid, actual)
                    if not ok:
                        errors.append(msg or f"cold verification failed for {qid}")
                    event = make_event(qid, "cold", seq, actual)
                    res["requests"].append(event)
        finally:
            stop_server(proc)
            cold_rss = sampler.finish()
        servers_public.append(
            {
                "generation": label,
                "pin": pin,
                "tree_descendants_enabled": True,
                "start_wall_s": round(servers_state[label]["start_wall_s"], 4),
                "warm_rss": servers_state[label]["warm_rss"],
                "cold_reopen": {
                    "reopened": True,
                    "start_wall_s": round(start_wall, 4),
                    "rss": cold_rss,
                },
            }
        )

    # Summaries.
    for res in query_results:
        summary = {}
        for phase in ("warmup", "warm", "cold"):
            events = [e for e in res["requests"] if e["phase"] == phase]
            summary[phase] = {
                "n": len(events),
                "errors": sum(1 for e in events if e["outcome"] == "error"),
                "partial": sum(1 for e in events if e["partial"]),
                "empty": sum(1 for e in events if e["empty"]),
                **percentile_summary([e["latency_ms"] for e in events]),
            }
        res["summary"] = summary

    # ------------------------------------------------------------------
    # Assemble public report
    # ------------------------------------------------------------------
    gen_bindings = [
        {
            "label": gen["label"],
            "files": gen["files"],
            "pin": gen["pin"],
            "paths_sha256": gen["paths_sha256"],
            "metadata_sha256": gen["metadata_sha256"],
        }
        for gen in corpus_public["generations"]
    ]
    bindings = {
        "binary_sha256": identity["binary_sha256"],
        "repo_commit": identity["repo_commit"],
        "index_format": identity["index_format"],
        "harness_sha256": identity["harness_sha256"],
        "primary_generation": primary_label,
        "corpus_files": corpus_public["files"],
        "corpus_paths_sha256": corpus_public["paths_sha256"],
        "corpus_metadata_sha256": corpus_public["metadata_sha256"],
        "generations": gen_bindings,
        "warmup_requests": args.warmup,
        "measured_warm_requests": args.samples,
        "cold_requests": args.cold,
    }
    manifest_body = {
        "schema_version": SCHEMA_VERSION,
        "queries": manifest_queries,
        "bindings": bindings,
    }
    query_manifest = {
        "schema_version": SCHEMA_VERSION,
        "queries": manifest_queries,
        "bindings": bindings,
        "digest_sha256": canonical_digest(manifest_body),
    }
    limitations = [
        "synthetic path corpus is not AOSP, a full tree, or an OpenGrok equivalence claim",
        "measurements are end-to-end loopback HTTP on one host/snapshot; not a production SLO",
        "warm and cold/reopen samples are reported separately and never mixed",
        "1M is gated behind resource preflight and --allow-1m; no 1M measurements are claimed unless explicitly run",
        "#235 extreme long cursor (>32KiB output / non-replayable) is recorded as a known production limit and not changed here",
        "route work counters are reported only where the HTTP response exposes them; other routes report explicit unavailable plus raw-corpus oracle candidate_count",
    ]
    if args.fixture == "linux":
        limitations.append(
            "Linux v6.12 slice contains only seven kernel/sched files at public commit adc218676eef25575469234709c2d87185ca223a; it is not a buildable or full tree"
        )
    if args.fixture == "smoke":
        limitations.append(
            "smoke fixture is a small deterministic real Git A/B fixture for rename and same-path checks, not a scale corpus"
        )
    status = "success" if not errors else "failed"
    report: dict[str, Any] = {
        "schema_version": SCHEMA_VERSION,
        "kind": KIND,
        "status": status,
        "identity": identity,
        "environment": env_public,
        "measurement": measurement_public,
        "corpus": corpus_public,
        "query_manifest": query_manifest,
        "indexes": indexes_public,
        "builds": builds_public,
        "servers": servers_public,
        "queries": query_results,
        "controls": controls,
        "limitations": limitations,
        "redaction": {
            "allowlist_version": ALLOWLIST_VERSION,
            "allowlist_ok": True,
            "forbidden_hits": [],
            "absolute_path_scan_ok": True,
            "self_check": "passed",
        },
    }
    forbidden_markers = [
        str(repo_root),
        str(out),
        str(scratch),
        str(corpus_dir),
        str(Path.home()),
    ]
    try:
        report["redaction"] = redaction_section(report, forbidden_markers)
    except BenchError as exc:
        report["status"] = "failed"
        report["redaction"] = {
            "allowlist_version": ALLOWLIST_VERSION,
            "allowlist_ok": False,
            "forbidden_hits": [exc.code],
            "absolute_path_scan_ok": False,
            "self_check": "failed",
        }
        write_json(out / "report.json", report)
        fail(exc.code, exc.message)
    write_json(out / "report.json", report)
    if errors:
        for err in errors[:20]:
            print(f"benchmark error: {err}", file=sys.stderr)
        print(f"report written with status=failed: {out / 'report.json'}", file=sys.stderr)
        return 1
    if not args.keep:
        shutil.rmtree(scratch, ignore_errors=True)
    print(out / "report.json")
    return 0


def argparse_default_files(fixture: str) -> int:
    if fixture == "synthetic":
        return 10_000
    if fixture == "linux":
        return len(LINUX_SLICE_FILES)
    if fixture == "smoke":
        return len(SMOKE_A_PATHS)
    return 0


def verify_command(args: argparse.Namespace) -> int:
    report_path = Path(args.report)
    try:
        report = json.loads(report_path.read_text(encoding="utf-8"))
    except Exception as exc:
        print(f"verification failed: schema_error: cannot read report JSON: {exc}", file=sys.stderr)
        return 1
    try:
        summary = verify_report(
            report,
            expect_binary_sha256=args.expect_binary_sha256,
            expect_commit=args.expect_commit,
            forbidden_markers=args.forbidden_marker or [],
        )
    except VerificationError as exc:
        print(f"verification failed: {exc.code}: {exc.message}", file=sys.stderr)
        return 1
    print(json.dumps(summary, ensure_ascii=False, sort_keys=True))
    return 0


def preflight_command(args: argparse.Namespace) -> int:
    repo_root = Path(__file__).resolve().parent.parent
    harness_sha256 = sha256_file(Path(__file__).resolve())
    if args.out:
        out = prepare_output_directory(
            Path(args.out),
            repo_root,
            harness_sha256,
            allow_existing_marked=True,
        )
        preflight = resource_preflight(args.files, out, bool(args.allow_1m))
        write_json(out / "preflight.json", preflight)
    else:
        probe = Path(tempfile.gettempdir())
        preflight = resource_preflight(args.files, probe, bool(args.allow_1m))
    print(json.dumps(preflight, ensure_ascii=False, indent=2, sort_keys=True))
    return 0 if preflight["resource_estimate_ok"] else 1


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Fixed-snapshot navigation scale benchmark harness + verifier (#256)"
    )
    sub = parser.add_subparsers(dest="command", required=True)

    run_p = sub.add_parser("run", help="run the benchmark harness")
    run_p.add_argument(
        "--fixture",
        choices=["synthetic", "linux", "smoke"],
        default="synthetic",
    )
    run_p.add_argument("--out", required=True)
    run_p.add_argument("--binary", default="target/release/xref")
    run_p.add_argument("--files", type=int, default=None)
    run_p.add_argument("--seed", type=int, default=DEFAULT_SEED)
    run_p.add_argument("--samples", type=int, default=DEFAULT_WARM)
    run_p.add_argument("--warmup", type=int, default=DEFAULT_WARMUP)
    run_p.add_argument("--cold", type=int, default=DEFAULT_COLD)
    run_p.add_argument("--threads", type=int, default=8)
    run_p.add_argument("--http-timeout", type=float, default=DEFAULT_HTTP_TIMEOUT_S)
    run_p.add_argument("--server-timeout", type=float, default=60.0)
    run_p.add_argument("--command-timeout", type=float, default=1800.0)
    run_p.add_argument("--linux-slice-dir", default=None)
    run_p.add_argument("--allow-1m", action="store_true")
    run_p.add_argument("--force", action="store_true")
    run_p.add_argument("--keep", action="store_true")

    verify_p = sub.add_parser("verify", help="offline independent report verifier")
    verify_p.add_argument("--report", required=True)
    verify_p.add_argument("--expect-binary-sha256", default=None)
    verify_p.add_argument("--expect-commit", default=None)
    verify_p.add_argument("--forbidden-marker", action="append", default=[])

    preflight_p = sub.add_parser("preflight", help="1M resource preflight only (never executes 1M)")
    preflight_p.add_argument("--files", type=int, default=1_000_000)
    preflight_p.add_argument("--out", default=None)
    preflight_p.add_argument("--allow-1m", action="store_true")
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        if args.command == "run":
            return run_command(args)
        if args.command == "verify":
            return verify_command(args)
        if args.command == "preflight":
            return preflight_command(args)
        parser.error("unknown command")
    except BenchError as exc:
        print(f"benchmark failed: {exc.code}: {exc.message}", file=sys.stderr)
        return 1
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
