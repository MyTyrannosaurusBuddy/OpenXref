#!/usr/bin/env python3
"""Fixed XNU reading baseline for OpenXref (#32).

Builds a fresh index over a clean, commit-pinned apple-oss-distributions/xnu
checkout, starts one local `xref serve` process, and exercises a few
human-chosen search -> file -> point/refs browsing workflows. Every workflow
checks exact paths and half-open source points against the pinned files, records
cold-first-pass and warm repeated latencies, and writes compact manifest.json
and results.json files. This is a single-client, L1 reading baseline: it is not
an AOSP/OpenGrok comparison, a concurrency/SLO measurement, or a semantic
accuracy score.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import platform
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter
from pathlib import Path

TOOL = "tools/bench-xnu-baseline.py"
XNU_REPOSITORY = "apple-oss-distributions/xnu"
XNU_CLONE_URL = "https://github.com/apple-oss-distributions/xnu.git"
XNU_COMMIT = "f6217f891ac0bb64f3d375211650a4c1ff8ca1ea"
XNU_REVISION_SUBJECT = "xnu-12377.1.9"
DEFAULT_REPEATS = 20
DEFAULT_WARMUP_PASSES = 2
DEFAULT_THREADS = 4
FILE_WINDOW_BEFORE = 20
FILE_WINDOW_AFTER = 20
BOUNDARY = (
    "Full clean checkout of the public XNU repository at the pinned commit. "
    "This is an L1 (tree-sitter heuristic) index with no SCIP/semantic origin. "
    "Results are a single-client local reading baseline over four manually "
    "verified workflows, not an accuracy rate, not an AOSP/OpenGrok comparison, "
    "not a concurrent mixed-workload measurement, and not a production SLO."
)
DIGEST_ALGORITHM = (
    "sha256 over sorted git-ls-files paths: path_utf8 + NUL + "
    "sha256(file_bytes)_hex + LF"
)

POINT_FIELDS = (
    "path",
    "start_line",
    "end_line",
    "start_character",
    "end_character",
    "start_byte",
    "end_byte",
)

# Human-chosen real browsing tasks. Lines are 1-based source lines; the tool
# computes exact byte and UTF-16 offsets from the pinned checkout and verifies
# the symbol occurs exactly once on that line.
TASK_SPECS = [
    {
        "id": "throttle_lowpri_io_call_to_definition",
        "description": (
            "Find throttle_lowpri_io in the arm syscall path, open "
            "arm/systemcalls.c, point-xref the call to its spec_vnops.c "
            "definition, and list references."
        ),
        "search": {
            "query": "throttle_lowpri_io",
            "limit": 100,
            "hit": {
                "path": "bsd/dev/arm/systemcalls.c",
                "line": 220,
                "symbol": "throttle_lowpri_io",
            },
        },
        "file": {
            "path": "bsd/dev/arm/systemcalls.c",
            "line": 220,
            "symbol": "throttle_lowpri_io",
        },
        "point": {
            "path": "bsd/dev/arm/systemcalls.c",
            "line": 220,
            "symbol": "throttle_lowpri_io",
        },
        "xref": {
            "expected_status": "resolved",
            "expected_via_reference": True,
            "target": {
                "name": "throttle_lowpri_io",
                "kind": "function",
                "role": "definition",
                "definition": {
                    "path": "bsd/miscfs/specfs/spec_vnops.c",
                    "line": 1963,
                    "symbol": "throttle_lowpri_io",
                },
            },
        },
        "refs": {
            "limit": 100,
            "expected": [
                {
                    "path": "bsd/dev/arm/systemcalls.c",
                    "line": 220,
                    "symbol": "throttle_lowpri_io",
                    "kind": "call",
                    "status": "resolved",
                }
            ],
        },
    },
    {
        "id": "und_reply_struct_definition",
        "description": (
            "Find UNDReply, open KUNCUserNotifications.c at its struct "
            "definition, point-xref the definition, and list references."
        ),
        "search": {
            "query": "UNDReply",
            "limit": 100,
            "hit": {
                "path": "osfmk/UserNotification/KUNCUserNotifications.c",
                "line": 57,
                "symbol": "UNDReply",
            },
        },
        "file": {
            "path": "osfmk/UserNotification/KUNCUserNotifications.c",
            "line": 57,
            "symbol": "UNDReply",
        },
        "point": {
            "path": "osfmk/UserNotification/KUNCUserNotifications.c",
            "line": 57,
            "symbol": "UNDReply",
        },
        "xref": {
            "expected_status": "resolved",
            "expected_via_reference": False,
            "target": {
                "name": "UNDReply",
                "kind": "struct",
                "role": "definition",
                "definition": {
                    "path": "osfmk/UserNotification/KUNCUserNotifications.c",
                    "line": 57,
                    "symbol": "UNDReply",
                },
            },
        },
        "refs": {
            "limit": 100,
            "expected": [
                {
                    "path": "osfmk/UserNotification/KUNCUserNotifications.c",
                    "line": 206,
                    "symbol": "UNDReply",
                    "kind": "type",
                    "status": "resolved",
                }
            ],
        },
    },
    {
        "id": "kernel_thread_create_call_to_definition",
        "description": (
            "Find kernel_thread_create, open its mpsc_queue.c call, point-xref "
            "to the thread.c definition, and list references."
        ),
        "search": {
            "query": "kernel_thread_create",
            "limit": 100,
            "hit": {
                "path": "osfmk/kern/mpsc_queue.c",
                "line": 177,
                "symbol": "kernel_thread_create",
            },
        },
        "file": {
            "path": "osfmk/kern/mpsc_queue.c",
            "line": 177,
            "symbol": "kernel_thread_create",
        },
        "point": {
            "path": "osfmk/kern/mpsc_queue.c",
            "line": 177,
            "symbol": "kernel_thread_create",
        },
        "xref": {
            "expected_status": "resolved",
            "expected_via_reference": True,
            "target": {
                "name": "kernel_thread_create",
                "kind": "function",
                "role": "definition",
                "definition": {
                    "path": "osfmk/kern/thread.c",
                    "line": 1924,
                    "symbol": "kernel_thread_create",
                },
            },
        },
        "refs": {
            "limit": 100,
            "expected": [
                {
                    "path": "osfmk/kern/mpsc_queue.c",
                    "line": 177,
                    "symbol": "kernel_thread_create",
                    "kind": "call",
                    "status": "resolved",
                }
            ],
        },
    },
    {
        "id": "vn_open_definition_and_refs",
        "description": (
            "Find vn_open, open vfs_vnops.c at its definition, point-xref the "
            "definition, and list references including kern_acct.c."
        ),
        "search": {
            "query": "vn_open",
            "limit": 100,
            "hit": {
                "path": "bsd/vfs/vfs_vnops.c",
                "line": 161,
                "symbol": "vn_open",
            },
        },
        "file": {
            "path": "bsd/vfs/vfs_vnops.c",
            "line": 161,
            "symbol": "vn_open",
        },
        "point": {
            "path": "bsd/vfs/vfs_vnops.c",
            "line": 161,
            "symbol": "vn_open",
        },
        "xref": {
            "expected_status": "resolved",
            "expected_via_reference": False,
            "target": {
                "name": "vn_open",
                "kind": "function",
                "role": "definition",
                "definition": {
                    "path": "bsd/vfs/vfs_vnops.c",
                    "line": 161,
                    "symbol": "vn_open",
                },
            },
        },
        "refs": {
            "limit": 100,
            "expected": [
                {
                    "path": "bsd/kern/kern_acct.c",
                    "line": 172,
                    "symbol": "vn_open",
                    "kind": "call",
                    "status": "resolved",
                }
            ],
        },
    },
]


class BaselineMismatch(RuntimeError):
    """The server response did not match a pinned golden path/point."""


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def nearest_rank_percentile(values: list[float], p: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    rank = max(0, min(len(ordered) - 1, int(math.ceil(p * len(ordered))) - 1))
    return ordered[rank]


def latency_summary(values: list[float]) -> dict:
    if not values:
        return {
            "count": 0,
            "min_ms": None,
            "p50_ms": None,
            "p95_ms": None,
            "p99_ms": None,
            "max_ms": None,
        }
    return {
        "count": len(values),
        "min_ms": round(min(values), 3),
        "p50_ms": round(nearest_rank_percentile(values, 0.50), 3),
        "p95_ms": round(nearest_rank_percentile(values, 0.95), 3),
        "p99_ms": round(nearest_rank_percentile(values, 0.99), 3),
        "max_ms": round(max(values), 3),
    }


def point_from_line(corpus: Path, loc: dict) -> dict:
    """Locate symbol on a 1-based source line and compute exact point fields."""
    path = loc["path"]
    line = loc["line"]
    symbol = loc["symbol"]
    file_path = corpus / path
    if not file_path.is_file():
        raise BaselineMismatch(f"missing pinned file {path}")
    data = file_path.read_bytes()
    lines = data.split(b"\n")
    line0 = line - 1
    if line0 < 0 or line0 >= len(lines):
        raise BaselineMismatch(f"{path}:{line} is outside the pinned file")
    raw_line = lines[line0]
    pattern = (
        rb"(?<![A-Za-z0-9_])"
        + re.escape(symbol.encode("utf-8"))
        + rb"(?![A-Za-z0-9_])"
    )
    matches = list(re.finditer(pattern, raw_line))
    if len(matches) != 1:
        raise BaselineMismatch(
            f"{path}:{line}: expected exactly one {symbol!r} occurrence, "
            f"found {len(matches)}"
        )
    match = matches[0]
    line_start = sum(len(lines[i]) + 1 for i in range(line0))
    start_byte = line_start + match.start()
    end_byte = line_start + match.end()
    expected_bytes = symbol.encode("utf-8")
    if data[start_byte:end_byte] != expected_bytes:
        raise BaselineMismatch(f"{path}:{line}: byte range assertion failed")
    try:
        prefix = raw_line[: match.start()].decode("utf-8")
        token = raw_line[match.start() : match.end()].decode("utf-8")
        line_text = raw_line.decode("utf-8")
    except UnicodeDecodeError as error:
        raise BaselineMismatch(f"{path}:{line}: invalid UTF-8: {error}") from error
    start_character = len(prefix.encode("utf-16-le")) // 2
    end_character = start_character + len(token.encode("utf-16-le")) // 2
    return {
        "path": path,
        "line": line,
        "line0": line0,
        "end_line0": line0,
        "symbol": symbol,
        "start_line": line0,
        "end_line": line0,
        "start_character": start_character,
        "end_character": end_character,
        "start_byte": start_byte,
        "end_byte": end_byte,
        "line_text": line_text,
    }


def point_fields(point: dict) -> dict:
    return {field: point[field] for field in POINT_FIELDS}


def point_matches(actual: object, expected: dict) -> bool:
    """Compare a complete half-open source point, not just path/line."""
    if not isinstance(actual, dict):
        return False
    return all(field in actual and actual[field] == expected[field] for field in POINT_FIELDS)


def build_tasks(corpus: Path) -> list[dict]:
    tasks = []
    for spec in TASK_SPECS:
        hit = point_from_line(corpus, spec["search"]["hit"])
        file_point = point_from_line(corpus, spec["file"])
        point = point_from_line(corpus, spec["point"])
        target_spec = spec["xref"]["target"]
        definition = point_from_line(corpus, target_spec["definition"])
        expected_refs = []
        for ref in spec["refs"]["expected"]:
            ref_point = point_from_line(corpus, ref)
            expected_refs.append(
                {
                    **point_fields(ref_point),
                    "kind": ref["kind"],
                    "status": ref["status"],
                }
            )
        tasks.append(
            {
                "id": spec["id"],
                "description": spec["description"],
                "search": {
                    "query": spec["search"]["query"],
                    "limit": spec["search"]["limit"],
                    "hit": {**point_fields(hit), "symbol": hit["symbol"], "line": hit["line"], "line0": hit["line0"]},
                },
                "file": {
                    **point_fields(file_point),
                    "line": file_point["line"],
                    "line0": file_point["line0"],
                    "symbol": file_point["symbol"],
                    "line_text": file_point["line_text"],
                },
                "point": {
                    **point_fields(point),
                    "line": point["line"],
                    "line0": point["line0"],
                    "symbol": point["symbol"],
                },
                "xref": {
                    "expected_status": spec["xref"]["expected_status"],
                    "expected_via_reference": spec["xref"]["expected_via_reference"],
                    "target": {
                        "name": target_spec["name"],
                        "kind": target_spec["kind"],
                        "role": target_spec["role"],
                        "definition": point_fields(definition),
                    },
                },
                "refs": {
                    "limit": spec["refs"]["limit"],
                    "expected": expected_refs,
                },
            }
        )
    return tasks


def validate_search(task: dict, payload: object, snapshot_id: str) -> dict:
    if not isinstance(payload, dict):
        raise BaselineMismatch(f"{task['id']}: search response is not an object")
    if payload.get("snapshot_id") != snapshot_id:
        raise BaselineMismatch(
            f"{task['id']}: search snapshot_id {payload.get('snapshot_id')!r} != {snapshot_id!r}"
        )
    if (
        payload.get("complete") is not True
        or payload.get("truncated") is not False
        or payload.get("next_offset") is not None
    ):
        raise BaselineMismatch(
            f"{task['id']}: search is not complete/untruncated: "
            f"complete={payload.get('complete')} truncated={payload.get('truncated')} "
            f"next_offset={payload.get('next_offset')}"
        )
    hits = payload.get("hits")
    if not isinstance(hits, list):
        raise BaselineMismatch(f"{task['id']}: search hits is not a list")
    expected = task["search"]["hit"]
    matches = [hit for hit in hits if isinstance(hit, dict) and point_matches(hit, expected)]
    if len(matches) != 1:
        near = [
            {
                "path": hit.get("path"),
                "start_line": hit.get("start_line"),
                "start_character": hit.get("start_character"),
                "end_character": hit.get("end_character"),
            }
            for hit in hits[:5]
            if isinstance(hit, dict)
        ]
        raise BaselineMismatch(
            f"{task['id']}: expected search hit "
            f"{expected['path']}:{expected['start_line']}:{expected['start_character']} "
            f"not found exactly once (matches={len(matches)}); sample={near}"
        )
    return matches[0]


def validate_file(
    task: dict, payload: object, snapshot_id: str, start_line: int, end_line: int
) -> dict:
    if not isinstance(payload, dict):
        raise BaselineMismatch(f"{task['id']}: file response is not an object")
    if payload.get("snapshot_id") != snapshot_id:
        raise BaselineMismatch(
            f"{task['id']}: file snapshot_id {payload.get('snapshot_id')!r} != {snapshot_id!r}"
        )
    expected = task["file"]
    if payload.get("path") != expected["path"]:
        raise BaselineMismatch(
            f"{task['id']}: file path {payload.get('path')!r} != {expected['path']!r}"
        )
    if payload.get("start_line") != start_line or payload.get("end_line") != end_line:
        raise BaselineMismatch(
            f"{task['id']}: file window {payload.get('start_line')}..{payload.get('end_line')} "
            f"!= requested {start_line}..{end_line}"
        )
    lines = payload.get("lines")
    if not isinstance(lines, list) or len(lines) != end_line - start_line:
        raise BaselineMismatch(
            f"{task['id']}: file lines count {len(lines) if isinstance(lines, list) else None} "
            f"!= {end_line - start_line}"
        )
    index = expected["line0"] - start_line
    if index < 0 or index >= len(lines):
        raise BaselineMismatch(f"{task['id']}: expected file line is outside response window")
    line = lines[index]
    if not isinstance(line, str) or line != expected["line_text"]:
        raise BaselineMismatch(
            f"{task['id']}: file line text at {expected['path']}:{expected['line0']} "
            "does not match pinned source"
        )
    units = line.encode("utf-16-le")
    start = expected["start_character"] * 2
    end = expected["end_character"] * 2
    if end > len(units) or units[start:end].decode("utf-16-le") != expected["symbol"]:
        raise BaselineMismatch(
            f"{task['id']}: file line does not contain expected symbol at "
            f"UTF-16 columns {expected['start_character']}..{expected['end_character']}"
        )
    return {"line": line, "total_lines": payload.get("total_lines"), "lang": payload.get("lang")}


def observed_target(payload: dict) -> dict | None:
    targets = payload.get("targets")
    if not isinstance(targets, list):
        return None
    for target in targets:
        if not isinstance(target, dict) or target.get("rank") != 0:
            continue
        definition = target.get("definition")
        return {
            "symbol_id": target.get("symbol_id"),
            "name": target.get("name"),
            "kind": target.get("kind"),
            "role": target.get("role"),
            "definition": point_fields(definition) if isinstance(definition, dict) else None,
        }
    return None


def validate_xref(task: dict, payload: object, snapshot_id: str) -> tuple[int, dict]:
    if not isinstance(payload, dict):
        raise BaselineMismatch(f"{task['id']}: xref response is not an object")
    if payload.get("snapshot_id") != snapshot_id:
        raise BaselineMismatch(
            f"{task['id']}: xref snapshot_id {payload.get('snapshot_id')!r} != {snapshot_id!r}"
        )
    if payload.get("candidates_truncated") is not False:
        raise BaselineMismatch(f"{task['id']}: xref candidates were truncated")
    expected = task["xref"]
    if payload.get("status") != expected["expected_status"]:
        raise BaselineMismatch(
            f"{task['id']}: xref status {payload.get('status')!r} != "
            f"{expected['expected_status']!r}"
        )
    if payload.get("via_reference") != expected["expected_via_reference"]:
        raise BaselineMismatch(
            f"{task['id']}: xref via_reference {payload.get('via_reference')!r} != "
            f"{expected['expected_via_reference']!r}"
        )
    targets = payload.get("targets")
    if not isinstance(targets, list):
        raise BaselineMismatch(f"{task['id']}: xref targets is not a list")
    wanted = expected["target"]
    matches = []
    for target in targets:
        if not isinstance(target, dict):
            continue
        if (
            target.get("name") == wanted["name"]
            and target.get("kind") == wanted["kind"]
            and target.get("role") == wanted["role"]
            and point_matches(target.get("definition"), wanted["definition"])
            and target.get("rank") == 0
        ):
            matches.append(target)
    if len(matches) != 1:
        observed = observed_target(payload)
        raise BaselineMismatch(
            f"{task['id']}: expected xref target {wanted} with exact definition point "
            f"not found once (matches={len(matches)}); observed={observed}"
        )
    target = matches[0]
    primary = payload.get("primary_symbol_id")
    if not isinstance(primary, int) or target.get("symbol_id") != primary:
        raise BaselineMismatch(
            f"{task['id']}: primary_symbol_id {primary!r} does not match expected "
            f"target symbol_id {target.get('symbol_id')!r}"
        )
    return primary, {
        "symbol_id": target.get("symbol_id"),
        "name": target.get("name"),
        "kind": target.get("kind"),
        "role": target.get("role"),
        "definition": point_fields(target["definition"]),
    }


def ref_matches(actual: object, expected: dict) -> bool:
    if not isinstance(actual, dict):
        return False
    return (
        point_matches(actual, expected)
        and actual.get("kind") == expected["kind"]
        and actual.get("status") == expected["status"]
    )


def validate_refs(
    task: dict, payload: object, snapshot_id: str, symbol_id: int
) -> dict:
    if not isinstance(payload, dict):
        raise BaselineMismatch(f"{task['id']}: refs response is not an object")
    if payload.get("snapshot_id") != snapshot_id:
        raise BaselineMismatch(
            f"{task['id']}: refs snapshot_id {payload.get('snapshot_id')!r} != {snapshot_id!r}"
        )
    if payload.get("requested_symbol_id") != symbol_id:
        raise BaselineMismatch(
            f"{task['id']}: refs requested_symbol_id {payload.get('requested_symbol_id')!r} "
            f"!= {symbol_id!r}"
        )
    if (
        payload.get("complete") is not True
        or payload.get("evidence_complete") is not True
        or payload.get("partial_reason") is not None
    ):
        raise BaselineMismatch(
            f"{task['id']}: refs not complete/evidence-complete: "
            f"complete={payload.get('complete')} evidence_complete={payload.get('evidence_complete')} "
            f"partial_reason={payload.get('partial_reason')}"
        )
    references = payload.get("references")
    if not isinstance(references, list):
        raise BaselineMismatch(f"{task['id']}: refs references is not a list")
    for expected in task["refs"]["expected"]:
        if not any(ref_matches(reference, expected) for reference in references):
            near = [
                {
                    "path": ref.get("path"),
                    "start_line": ref.get("start_line"),
                    "start_character": ref.get("start_character"),
                    "kind": ref.get("kind"),
                    "status": ref.get("status"),
                }
                for ref in references[:5]
                if isinstance(ref, dict)
            ]
            raise BaselineMismatch(
                f"{task['id']}: expected reference at "
                f"{expected['path']}:{expected['start_line']}:{expected['start_character']} "
                f"({expected['kind']}/{expected['status']}) not found; sample={near}"
            )
    return {
        "reference_count": len(references),
        "kind_counts": dict(sorted(Counter(r.get("kind") for r in references).items())),
        "status_counts": dict(sorted(Counter(r.get("status") for r in references).items())),
        "complete": payload.get("complete"),
        "evidence_complete": payload.get("evidence_complete"),
        "partial_reason": payload.get("partial_reason"),
        "next_cursor_present": payload.get("next_cursor") is not None,
    }


def classify_response(endpoint: str, payload: object) -> str:
    if not isinstance(payload, dict):
        return "error"
    if endpoint == "search":
        if payload.get("complete") is False or payload.get("truncated") is True:
            return "partial"
    elif endpoint == "xref":
        if payload.get("candidates_truncated") is True:
            return "partial"
    elif endpoint == "refs":
        if (
            payload.get("complete") is False
            or payload.get("evidence_complete") is False
            or payload.get("partial_reason") is not None
        ):
            return "partial"
    return "success"


def parse_build_info(text: str) -> dict:
    parsed: dict[str, str] = {}
    for line in text.splitlines():
        if ":" in line:
            key, value = line.split(":", 1)
            parsed[key.strip()] = value.strip()
    return {
        "version": parsed.get("version"),
        "commit": parsed.get("commit"),
        "dirty": parsed.get("dirty"),
        "index_format": parsed.get("index_format"),
        "raw": text.strip(),
    }


def git_output(corpus: Path, *args: str) -> bytes:
    proc = subprocess.run(
        ["git", "-C", str(corpus), *args],
        capture_output=True,
        check=False,
        timeout=120,
    )
    if proc.returncode != 0:
        stderr = proc.stderr.decode("utf-8", "replace").strip()
        raise RuntimeError(f"git {' '.join(args)} failed: {stderr}")
    return proc.stdout


def verify_corpus(corpus: Path) -> dict:
    if not corpus.is_dir():
        raise RuntimeError(f"XNU corpus directory not found: {corpus}")
    head = git_output(corpus, "rev-parse", "HEAD").decode("utf-8", "replace").strip()
    if head != XNU_COMMIT:
        raise RuntimeError(
            f"XNU checkout HEAD {head} != pinned {XNU_COMMIT} "
            f"({XNU_REPOSITORY}); checkout the pinned public revision"
        )
    status = git_output(corpus, "status", "--porcelain", "--untracked-files=all").decode(
        "utf-8", "replace"
    )
    if status.strip():
        first = status.strip().splitlines()[:3]
        raise RuntimeError(
            "XNU checkout is not clean; baseline requires the pinned revision "
            f"without modifications/untracked files: {first}"
        )
    raw_paths = git_output(corpus, "ls-files", "-z")
    paths = sorted(path for path in raw_paths.split(b"\0") if path)
    if not paths:
        raise RuntimeError("git ls-files returned no files for the XNU checkout")
    digest = hashlib.sha256()
    total_bytes = 0
    for path_bytes in paths:
        path = os.fsdecode(path_bytes)
        data = (corpus / path).read_bytes()
        total_bytes += len(data)
        digest.update(path_bytes)
        digest.update(b"\0")
        digest.update(sha256_bytes(data).encode("ascii"))
        digest.update(b"\n")
    log = git_output(corpus, "log", "-1", "--format=%cI%x00%s").decode(
        "utf-8", "replace"
    ).strip()
    committed_at, _, subject = log.partition("\x00")
    try:
        remote = git_output(corpus, "remote", "get-url", "origin").decode(
            "utf-8", "replace"
        ).strip()
    except RuntimeError:
        remote = None
    return {
        "repository": XNU_REPOSITORY,
        "clone_url": XNU_CLONE_URL,
        "remote": remote,
        "commit": head,
        "revision_subject": subject or XNU_REVISION_SUBJECT,
        "committed_at": committed_at,
        "clean": True,
        "file_count": len(paths),
        "tracked_files": len(paths),
        "total_bytes": total_bytes,
        "digest_sha256": digest.hexdigest(),
        "digest_algorithm": DIGEST_ALGORITHM,
        "boundary": BOUNDARY,
    }


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class HttpServer:
    def __init__(
        self, binary: str, index: Path, corpus: Path, env: dict[str, str] | None = None
    ):
        self.binary = binary
        self.index = index
        self.corpus = corpus
        self.env = env
        self.port = free_port()
        self.proc: subprocess.Popen | None = None

    def __enter__(self) -> "HttpServer":
        self.proc = subprocess.Popen(
            [
                self.binary,
                "serve",
                "-i",
                str(self.index),
                "-r",
                str(self.corpus),
                "-p",
                str(self.port),
                "--bind",
                "127.0.0.1",
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env=self.env,
        )
        deadline = time.time() + 60
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError("xref serve exited before becoming healthy")
            try:
                status, _body_len, _payload = self.get("/api/v1/health")
                if status == 200:
                    return self
            except OSError:
                pass
            time.sleep(0.05)
        self.__exit__(None, None, None)
        raise RuntimeError("xref serve did not become healthy within 60s")

    def __exit__(self, exc_type, exc, tb) -> None:
        if self.proc is not None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
            self.proc = None

    def get(
        self, endpoint: str, params: dict | None = None
    ) -> tuple[int, int, object]:
        query = f"?{urllib.parse.urlencode(params)}" if params else ""
        url = f"http://127.0.0.1:{self.port}{endpoint}{query}"
        try:
            with urllib.request.urlopen(url, timeout=60) as response:
                body = response.read()
                status = response.status
        except urllib.error.HTTPError as error:
            body = error.read()
            status = error.code
        payload = json.loads(body)
        if status != 200:
            raise RuntimeError(f"{endpoint} returned HTTP {status}: {payload}")
        return status, len(body), payload

    def get_json(self, endpoint: str, params: dict | None = None) -> dict:
        _status, _body_len, payload = self.get(endpoint, params)
        if not isinstance(payload, dict):
            raise RuntimeError(f"{endpoint} returned a non-object JSON payload")
        return payload

    def timed_get(
        self, endpoint: str, params: dict | None = None
    ) -> tuple[float, int, object]:
        started = time.perf_counter()
        _status, body_len, payload = self.get(endpoint, params)
        elapsed_ms = (time.perf_counter() - started) * 1000.0
        return round(elapsed_ms, 3), body_len, payload


def workflow_once(server: HttpServer, snapshot_id: str, task: dict) -> dict:
    steps: dict[str, float] = {}
    classifications: dict[str, str] = {}
    meta: dict = {}

    # 1. full-text search
    search_params = {
        "q": task["search"]["query"],
        "limit": task["search"]["limit"],
        "snapshot_id": snapshot_id,
    }
    ms, body_len, payload = server.timed_get("/api/v1/search", search_params)
    steps["search_ms"] = ms
    classifications["search"] = classify_response("search", payload)
    hit = validate_search(task, payload, snapshot_id)
    meta["search"] = {
        "query": task["search"]["query"],
        "limit": task["search"]["limit"],
        "hit_count": len(payload.get("hits", [])),
        "complete": payload.get("complete"),
        "truncated": payload.get("truncated"),
        "next_offset": payload.get("next_offset"),
        "candidate_files": payload.get("candidate_files"),
        "scanned_files": payload.get("scanned_files"),
        "full_scan": payload.get("full_scan"),
        "response_bytes": body_len,
        "matched_hit": point_fields(hit),
    }

    # 2. open the expected file window
    file_expected = task["file"]
    start_line = max(0, file_expected["line0"] - FILE_WINDOW_BEFORE)
    end_line = file_expected["line0"] + FILE_WINDOW_AFTER + 1
    file_params = {
        "path": file_expected["path"],
        "start_line": start_line,
        "end_line": end_line,
        "snapshot_id": snapshot_id,
    }
    ms, body_len, payload = server.timed_get("/api/v1/file", file_params)
    steps["file_ms"] = ms
    classifications["file"] = classify_response("file", payload)
    file_info = validate_file(task, payload, snapshot_id, start_line, end_line)
    meta["file"] = {
        "path": file_expected["path"],
        "start_line": start_line,
        "end_line": end_line,
        "total_lines": file_info["total_lines"],
        "lang": file_info["lang"],
        "line_matches_pinned_source": True,
        "response_bytes": body_len,
    }

    # 3. point xref at the exact hit point
    point_expected = task["point"]
    point_params = {
        "path": point_expected["path"],
        "line": point_expected["line0"],
        "character": point_expected["start_character"],
        "snapshot_id": snapshot_id,
    }
    ms, body_len, payload = server.timed_get("/api/v1/xref", point_params)
    steps["point_ms"] = ms
    classifications["point"] = classify_response("xref", payload)
    primary_symbol_id, target = validate_xref(task, payload, snapshot_id)
    meta["point"] = {
        "status": payload.get("status"),
        "via_reference": payload.get("via_reference"),
        "primary_symbol_id": primary_symbol_id,
        "candidate_count": payload.get("candidate_count"),
        "candidates_truncated": payload.get("candidates_truncated"),
        "target": target,
        "response_bytes": body_len,
    }

    # 4. refs for the resolved primary symbol
    refs_params = {
        "symbol_id": primary_symbol_id,
        "limit": task["refs"]["limit"],
        "snapshot_id": snapshot_id,
    }
    ms, body_len, payload = server.timed_get("/api/v1/refs", refs_params)
    steps["refs_ms"] = ms
    classifications["refs"] = classify_response("refs", payload)
    refs_info = validate_refs(task, payload, snapshot_id, primary_symbol_id)
    meta["refs"] = {
        **refs_info,
        "requested_symbol_id": payload.get("requested_symbol_id"),
        "response_bytes": body_len,
    }

    workflow_ms = round(sum(steps.values()), 3)
    return {
        "steps_ms": steps,
        "workflow_ms": workflow_ms,
        "classifications": classifications,
        "meta": meta,
    }


def environment_snapshot(out_dir: Path, work_dir: Path | None, threads: int) -> dict:
    cpu_model = None
    try:
        for line in Path("/proc/cpuinfo").read_text(
            encoding="utf-8", errors="replace"
        ).splitlines():
            if line.lower().startswith("model name"):
                cpu_model = line.split(":", 1)[1].strip()
                break
    except OSError:
        pass
    ram_kb = None
    try:
        for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
            if line.startswith("MemTotal:"):
                ram_kb = int(line.split()[1])
                break
    except OSError:
        pass
    disk_usage_path = work_dir if work_dir is not None else out_dir
    if not disk_usage_path.exists():
        disk_usage_path = (
            disk_usage_path.parent if disk_usage_path.parent.exists() else Path.cwd()
        )
    try:
        disk = shutil.disk_usage(disk_usage_path)
        disk_total = disk.total
        disk_free = disk.free
    except OSError:
        disk_total = None
        disk_free = None
    try:
        load_average = list(os.getloadavg())
    except (AttributeError, OSError):
        load_average = None
    return {
        "platform": platform.platform(),
        "system": platform.system(),
        "kernel": platform.release(),
        "machine": platform.machine(),
        "cpu_model": cpu_model,
        "cpu_count": os.cpu_count(),
        "ram_total_kb": ram_kb,
        "load_average_start": load_average,
        "python": sys.version.split()[0],
        "disk_path": str(disk_usage_path),
        "disk_total_bytes": disk_total,
        "disk_free_bytes": disk_free,
        "threads_requested_rayon": threads,
    }


def select_manifest_fields(raw_manifest: dict, raw_bytes: bytes) -> dict:
    keep = (
        "format",
        "extractor_version",
        "facts_schema_version",
        "files",
        "symbols",
        "refs",
        "created_ms",
        "builder",
    )
    selected = {key: raw_manifest.get(key) for key in keep}
    selected["manifest_sha256"] = sha256_bytes(raw_bytes)
    return selected


def run(args: argparse.Namespace) -> tuple[dict, dict]:
    binary = os.path.abspath(os.path.expanduser(str(args.binary)))
    if not os.path.isfile(binary):
        raise RuntimeError(f"xref binary not found: {binary}")
    out_dir = args.out.resolve()
    work_dir = args.work_dir.resolve() if args.work_dir else None
    if work_dir is not None:
        work_dir.mkdir(parents=True, exist_ok=True)
    corpus = args.corpus.resolve()
    corpus_manifest = verify_corpus(corpus)
    tasks = build_tasks(corpus)

    binary_bytes = Path(binary).read_bytes()
    build_proc = subprocess.run(
        [binary, "build-info"], capture_output=True, text=True, timeout=30
    )
    if build_proc.returncode != 0:
        raise RuntimeError(f"build-info failed: {build_proc.stderr}")
    build_info = parse_build_info(build_proc.stdout)
    env = os.environ.copy()
    env["RAYON_NUM_THREADS"] = str(args.threads)

    with tempfile.TemporaryDirectory(
        prefix="openxref-xnu-", dir=str(work_dir) if work_dir is not None else None
    ) as tmp:
        index_dir = Path(tmp) / "index"
        index_started = time.perf_counter()
        index_proc = subprocess.run(
            [
                binary,
                "index",
                str(corpus),
                "-o",
                str(index_dir),
                "--json",
            ],
            capture_output=True,
            text=True,
            timeout=args.index_timeout,
            env=env,
        )
        index_wall_s = round(time.perf_counter() - index_started, 3)
        if index_proc.returncode != 0:
            raise RuntimeError(
                f"xref index failed with exit {index_proc.returncode}: "
                f"{index_proc.stderr or index_proc.stdout}"
            )
        try:
            index_summary = json.loads(index_proc.stdout)
        except json.JSONDecodeError as error:
            raise RuntimeError(
                f"xref index --json did not emit JSON: {index_proc.stdout[:300]!r}"
            ) from error
        if (
            not isinstance(index_summary, dict)
            or index_summary.get("kind") != "openxref-index-summary"
        ):
            raise RuntimeError("xref index --json returned an unexpected summary shape")
        if index_summary.get("noop") is not False:
            raise RuntimeError("fresh XNU index build unexpectedly reported a no-op")
        diagnostics = index_summary.get("diagnostics")
        if (
            not isinstance(diagnostics, dict)
            or diagnostics.get("counts_consistent") is not True
        ):
            raise RuntimeError("xref index --json diagnostics are not counts-consistent")
        generation = index_summary.get("generation")
        if not isinstance(generation, str) or not generation:
            raise RuntimeError("xref index --json has no generation")
        current = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
        if current != generation:
            raise RuntimeError(f"CURRENT {current!r} != summary generation {generation!r}")
        manifest_path = index_dir / "generations" / generation / "manifest.json"
        raw_manifest_bytes = manifest_path.read_bytes()
        raw_manifest = json.loads(raw_manifest_bytes)
        if raw_manifest.get("generation") != generation:
            raise RuntimeError("index manifest generation does not match CURRENT")
        index_manifest = select_manifest_fields(raw_manifest, raw_manifest_bytes)

        endpoints_used = [
            "/api/v1/health",
            "/api/v1/stats",
            "/api/v1/capabilities",
            "/api/v1/search",
            "/api/v1/file",
            "/api/v1/xref",
            "/api/v1/refs",
        ]
        with HttpServer(binary, index_dir, corpus, env=env) as server:
            health = server.get_json("/api/v1/health")
            stats = server.get_json("/api/v1/stats")
            capabilities = server.get_json("/api/v1/capabilities")
            snapshot_id = stats.get("snapshot_id")
            if not isinstance(snapshot_id, str) or snapshot_id != generation:
                raise RuntimeError(
                    f"loaded snapshot {snapshot_id!r} != built generation {generation!r}"
                )
            if stats.get("files") != index_summary.get("files"):
                raise RuntimeError(
                    f"stats files {stats.get('files')!r} != index files "
                    f"{index_summary.get('files')!r}"
                )

            # Cold first pass: fresh process, first sequential workflow per task.
            cold_first_pass: dict[str, dict] = {}
            for task in tasks:
                outcome = workflow_once(server, snapshot_id, task)
                cold_first_pass[task["id"]] = {
                    "steps_ms": outcome["steps_ms"],
                    "workflow_ms": outcome["workflow_ms"],
                }

            # Warmup passes are validated but not included in measured latency.
            for _ in range(args.warmup):
                for task in tasks:
                    workflow_once(server, snapshot_id, task)

            samples: dict[str, dict] = {
                task["id"]: {
                    "steps_ms": {
                        "search_ms": [],
                        "file_ms": [],
                        "point_ms": [],
                        "refs_ms": [],
                    },
                    "workflow_ms": [],
                    "classifications": {
                        "search": Counter(),
                        "file": Counter(),
                        "point": Counter(),
                        "refs": Counter(),
                    },
                    "workflow_classifications": [],
                    "observed": None,
                }
                for task in tasks
            }
            for _ in range(args.repeats):
                for task in tasks:
                    outcome = workflow_once(server, snapshot_id, task)
                    bucket = samples[task["id"]]
                    for key, value in outcome["steps_ms"].items():
                        bucket["steps_ms"][key].append(value)
                    bucket["workflow_ms"].append(outcome["workflow_ms"])
                    for key, value in outcome["classifications"].items():
                        bucket["classifications"][key][value] += 1
                    values = list(outcome["classifications"].values())
                    if "error" in values:
                        workflow_class = "error"
                    elif "partial" in values:
                        workflow_class = "partial"
                    else:
                        workflow_class = "success"
                    bucket["workflow_classifications"].append(workflow_class)
                    bucket["observed"] = outcome["meta"]

    task_results = []
    all_workflow_ms: list[float] = []
    all_steps: dict[str, list[float]] = {
        "search_ms": [],
        "file_ms": [],
        "point_ms": [],
        "refs_ms": [],
    }
    step_classification_counts: dict[str, Counter] = {
        "search": Counter(),
        "file": Counter(),
        "point": Counter(),
        "refs": Counter(),
    }
    workflow_classification_counts: Counter = Counter()
    for task in tasks:
        bucket = samples[task["id"]]
        observed = bucket["observed"]
        workflow_summary = latency_summary(bucket["workflow_ms"])
        step_summaries = {
            key: latency_summary(values)
            for key, values in bucket["steps_ms"].items()
        }
        for value in bucket["workflow_ms"]:
            all_workflow_ms.append(value)
        for key, values in bucket["steps_ms"].items():
            all_steps[key].extend(values)
        step_counts = {}
        for key, counts in bucket["classifications"].items():
            step_counts[key] = dict(sorted(counts.items()))
            step_classification_counts[key].update(counts)
        workflow_counts = Counter(bucket["workflow_classifications"])
        workflow_classification_counts.update(workflow_counts)
        task_results.append(
            {
                "id": task["id"],
                "description": task["description"],
                "observed": observed,
                "cold_first_pass": cold_first_pass[task["id"]],
                "samples": {
                    "count": len(bucket["workflow_ms"]),
                    "steps_ms": bucket["steps_ms"],
                    "workflow_ms": bucket["workflow_ms"],
                },
                "summary": {
                    "workflow_ms": workflow_summary,
                    "steps_ms": step_summaries,
                    "step_classification_counts": step_counts,
                    "workflow_classification_counts": dict(sorted(workflow_counts.items())),
                    "validation_failures": 0,
                },
            }
        )

    stats_summary = {
        key: stats.get(key)
        for key in (
            "snapshot_id",
            "generation",
            "files",
            "indexed_files",
            "symbols",
            "refs",
            "languages",
            "coverage",
        )
        if key in stats
    }
    manifest = {
        "schema_version": 1,
        "kind": "openxref-xnu-reading-baseline-manifest",
        "tool": TOOL,
        "corpus": corpus_manifest,
        "golden": tasks,
        "openxref": {
            "binary_sha256": sha256_bytes(binary_bytes),
            "build_info": build_info,
            "index_summary": index_summary,
            "index_manifest": index_manifest,
            "index_build_wall_s": index_wall_s,
            "snapshot_id": snapshot_id,
            "stats_summary": stats_summary,
            "health": health,
            "capabilities": {
                "api_version": capabilities.get("api_version"),
                "index_format": capabilities.get("index_format"),
                "endpoints": capabilities.get("endpoints"),
                "features": capabilities.get("features"),
            },
            "endpoints_used": endpoints_used,
        },
        "measurement": {
            "repeats_per_task": args.repeats,
            "warmup_passes": args.warmup,
            "threads_requested_rayon": args.threads,
            "client": "single Python thread, urllib request per HTTP call",
            "percentile_method": "nearest-rank (ceil(p*n)-1) over stored samples",
            "file_window_before_lines": FILE_WINDOW_BEFORE,
            "file_window_after_lines": FILE_WINDOW_AFTER,
            "cold_first_pass": (
                "first sequential search->file->point->refs pass per task after "
                "xref serve health, before warmup; OS page cache not dropped"
            ),
            "warm_samples": (
                "sequential repeats after the unmeasured warmup passes against the "
                "same running serve process; OS page cache not dropped"
            ),
            "os_page_cache_dropped": False,
            "server_restarted_between_samples": False,
            "concurrency": 1,
        },
        "environment": environment_snapshot(out_dir, work_dir, args.threads),
    }
    measured_workflows = len(tasks) * args.repeats
    results = {
        "schema_version": 1,
        "status": "success",
        "kind": "openxref-xnu-reading-baseline",
        "tool": TOOL,
        "corpus": {
            "repository": corpus_manifest["repository"],
            "commit": corpus_manifest["commit"],
            "revision_subject": corpus_manifest["revision_subject"],
            "file_count": corpus_manifest["file_count"],
            "tracked_files": corpus_manifest["tracked_files"],
            "total_bytes": corpus_manifest["total_bytes"],
            "digest_sha256": corpus_manifest["digest_sha256"],
            "boundary": corpus_manifest["boundary"],
        },
        "openxref": {
            "binary_sha256": manifest["openxref"]["binary_sha256"],
            "build_info": build_info,
            "snapshot_id": snapshot_id,
            "index_format": index_manifest.get("format"),
            "extractor_version": index_manifest.get("extractor_version"),
            "facts_schema_version": index_manifest.get("facts_schema_version"),
            "index_build_wall_s": index_wall_s,
            "index_summary": index_summary,
            "stats_summary": stats_summary,
            "endpoints_used": endpoints_used,
        },
        "measurement": manifest["measurement"],
        "tasks": task_results,
        "summary": {
            "task_count": len(tasks),
            "repeats_per_task": args.repeats,
            "workflow_samples": measured_workflows,
            "workflow_ms": latency_summary(all_workflow_ms),
            "steps_ms": {
                key: latency_summary(values) for key, values in all_steps.items()
            },
            "workflow_classification_counts": dict(
                sorted(workflow_classification_counts.items())
            ),
            "step_classification_counts": {
                key: dict(sorted(counts.items()))
                for key, counts in step_classification_counts.items()
            },
            "errors": workflow_classification_counts.get("error", 0),
            "partial": workflow_classification_counts.get("partial", 0),
            "validation_failures": 0,
            "search_complete_all": all(
                task["observed"]["search"]["complete"] is True
                and task["observed"]["search"]["truncated"] is False
                for task in task_results
            ),
            "refs_complete_all": all(
                task["observed"]["refs"]["complete"] is True
                and task["observed"]["refs"]["evidence_complete"] is True
                and task["observed"]["refs"]["partial_reason"] is None
                for task in task_results
            ),
            "note": (
                "Single-client local HTTP reading baseline over four pinned real "
                "XNU workflows; counts are not an accuracy rate or production SLO."
            ),
        },
        "limitations": [
            "L1 tree-sitter heuristic index only; no SCIP/semantic origin.",
            "Four manually verified workflows with one search query each; not a "
            "full benchmark suite.",
            "Sequential single client; no concurrent mixed workload or latency "
            "isolation test.",
            "OS page cache is not dropped; cold refers to a fresh serve process "
            "and first client pass, not a cold kernel cache.",
            "No AOSP, OpenGrok, or SLO comparison is claimed.",
            "XNU checkout is not built or compiled; this is source navigation only.",
        ],
    }
    return manifest, results


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--corpus",
        type=Path,
        required=True,
        help="Clean apple-oss-distributions/xnu checkout at the pinned commit",
    )
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument(
        "--binary",
        default=os.environ.get("XREF_BIN", "target/release/xref"),
    )
    parser.add_argument(
        "--threads",
        type=int,
        default=DEFAULT_THREADS,
        help="RAYON_NUM_THREADS for index build and serve",
    )
    parser.add_argument(
        "--repeats",
        type=int,
        default=DEFAULT_REPEATS,
        help="Measured sequential passes per workflow task",
    )
    parser.add_argument(
        "--warmup",
        type=int,
        default=DEFAULT_WARMUP_PASSES,
        help="Unmeasured validated warmup passes per task",
    )
    parser.add_argument(
        "--index-timeout",
        type=int,
        default=1800,
        help="Seconds allowed for the fresh XNU index build",
    )
    parser.add_argument(
        "--work-dir",
        type=Path,
        default=None,
        help="Optional parent directory for the temporary fresh index",
    )
    args = parser.parse_args()
    if args.repeats < 1:
        print("xnu baseline failed: --repeats must be >= 1", file=sys.stderr)
        return 1
    if args.warmup < 0:
        print("xnu baseline failed: --warmup must be >= 0", file=sys.stderr)
        return 1
    try:
        manifest, results = run(args)
    except Exception as error:  # noqa: BLE001 - readable CLI failure
        print(f"xnu baseline failed: {error}", file=sys.stderr)
        return 1
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "manifest.json").write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    (args.out / "results.json").write_text(
        json.dumps(results, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    summary = results["summary"]
    print(
        f"tasks={summary['task_count']} samples={summary['workflow_samples']} "
        f"workflow_p50_ms={summary['workflow_ms']['p50_ms']} "
        f"workflow_p95_ms={summary['workflow_ms']['p95_ms']} "
        f"errors={summary['errors']} partial={summary['partial']}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
