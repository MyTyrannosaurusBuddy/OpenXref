#!/usr/bin/env python3
"""Reject unsafe/non-release archive members before extraction."""

import sys
import tarfile
from pathlib import PurePosixPath

if len(sys.argv) != 3:
    raise SystemExit("usage: verify-archive-members.py <tarball> <expected-root>")

tarball, expected_root = sys.argv[1], sys.argv[2]
if not expected_root or "/" in expected_root or "\\" in expected_root:
    raise SystemExit(f"invalid expected root: {expected_root!r}")

seen: set[str] = set()
root_seen = False
with tarfile.open(tarball, "r:gz") as tar:
    for member in tar.getmembers():
        name = member.name
        path = PurePosixPath(name)
        if not name or name.startswith("/") or "\\" in name or ".." in path.parts:
            raise SystemExit(f"unsafe archive path: {name!r}")
        if name in seen:
            raise SystemExit(f"duplicate archive path: {name!r}")
        seen.add(name)
        if path.parts and path.parts[0] != expected_root:
            raise SystemExit(f"archive member outside {expected_root!r}: {name!r}")
        if name == expected_root:
            if not member.isdir():
                raise SystemExit(f"archive root is not a directory: {name!r}")
            root_seen = True
            continue
        if not name.startswith(expected_root + "/"):
            raise SystemExit(f"archive member outside {expected_root!r}: {name!r}")
        if member.issym() or member.islnk():
            raise SystemExit(f"links are not allowed in release archives: {name!r}")
        if not member.isfile() and not member.isdir():
            raise SystemExit(f"special file is not allowed: {name!r}")

if not root_seen:
    raise SystemExit(f"archive has no root directory {expected_root!r}")
