#!/usr/bin/env python3
"""Reject unsafe/non-canonical release archive members before extraction."""

import sys
import tarfile
from pathlib import PurePosixPath

if len(sys.argv) != 3:
    raise SystemExit("usage: verify-archive-members.py <tarball> <expected-root>")

tarball, expected_root = sys.argv[1], sys.argv[2]
if not expected_root or "/" in expected_root or "\\" in expected_root:
    raise SystemExit(f"invalid expected root: {expected_root!r}")

seen: dict[str, str] = {}
casefold_seen: dict[str, str] = {}
types: dict[str, str] = {}
root_seen = False
with tarfile.open(tarball, "r:gz") as tar:
    for member in tar.getmembers():
        raw = member.name
        path = PurePosixPath(raw)
        canonical = path.as_posix()
        raw_path = raw.rstrip("/") if member.isdir() else raw
        if not raw or raw.startswith("/") or "\\" in raw or ".." in path.parts:
            raise SystemExit(f"unsafe archive path: {raw!r}")
        if canonical in ("", ".") or raw_path != canonical:
            raise SystemExit(f"non-canonical archive path: {raw!r}")
        if canonical in seen:
            raise SystemExit(f"duplicate canonical archive path: {raw!r}")
        folded = canonical.casefold()
        if folded in casefold_seen and casefold_seen[folded] != canonical:
            raise SystemExit(
                f"case-colliding archive paths: {casefold_seen[folded]!r} and {raw!r}"
            )
        seen[canonical] = raw
        casefold_seen[folded] = canonical

        if path.parts[0] != expected_root:
            raise SystemExit(f"archive member outside {expected_root!r}: {raw!r}")
        if canonical == expected_root:
            if not member.isdir():
                raise SystemExit(f"archive root is not a directory: {raw!r}")
            root_seen = True
            types[canonical] = "dir"
            continue
        if not canonical.startswith(expected_root + "/"):
            raise SystemExit(f"archive member outside {expected_root!r}: {raw!r}")
        if member.issym() or member.islnk():
            raise SystemExit(f"links are not allowed in release archives: {raw!r}")
        if member.isfile():
            kind = "file"
        elif member.isdir():
            kind = "dir"
        else:
            raise SystemExit(f"special file is not allowed: {raw!r}")

        if types.get(canonical, kind) != kind:
            raise SystemExit(f"file/directory path conflict at {canonical!r}")
        if kind == "file":
            for parent in path.parents:
                key = parent.as_posix()
                if key in ("", "."):
                    continue
                if types.get(key) == "file":
                    raise SystemExit(f"file/directory path conflict at {key!r}")
        types[canonical] = kind

if not root_seen:
    raise SystemExit(f"archive has no root directory {expected_root!r}")
