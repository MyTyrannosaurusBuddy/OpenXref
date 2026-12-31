#!/usr/bin/env python3
"""Reject unsafe/non-canonical release archive members before extraction.

All checks are order-independent: members are first normalized into a complete
path -> type map, then parent/file relationships and case-fold collisions are
validated against that map. Implicit parent directories are recorded as
directories so a member can never be both a parent file and a child path.
"""

import sys
import tarfile
from pathlib import PurePosixPath

if len(sys.argv) != 3:
    raise SystemExit("usage: verify-archive-members.py <tarball> <expected-root>")

tarball, expected_root = sys.argv[1], sys.argv[2]
if (
    not expected_root
    or "/" in expected_root
    or "\\" in expected_root
    or expected_root in (".", "..")
):
    raise SystemExit(f"invalid expected root: {expected_root!r}")

members: dict[str, str] = {}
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
        if canonical in members:
            raise SystemExit(f"duplicate canonical archive path: {raw!r}")
        if path.parts[0] != expected_root:
            raise SystemExit(f"archive member outside {expected_root!r}: {raw!r}")
        if canonical == expected_root:
            if not member.isdir():
                raise SystemExit(f"archive root is not a directory: {raw!r}")
            root_seen = True
            members[canonical] = "dir"
            continue
        if member.issym() or member.islnk():
            raise SystemExit(f"links are not allowed in release archives: {raw!r}")
        if member.isfile():
            kind = "file"
        elif member.isdir():
            kind = "dir"
        else:
            raise SystemExit(f"special file is not allowed: {raw!r}")
        members[canonical] = kind

if not root_seen:
    raise SystemExit(f"archive has no root directory {expected_root!r}")

# Include implicit parent directories as directories. This makes the conflict
# check independent of member order and of whether tar emitted directory
# entries at all.
types = dict(members)
for canonical in members:
    if canonical == expected_root:
        continue
    for parent in PurePosixPath(canonical).parents:
        key = parent.as_posix()
        if key in ("", ".", expected_root):
            continue
        types.setdefault(key, "dir")

# A file may never be an ancestor of another member. Checking every member
# against the complete map catches both file parent -> child and child ->
# file parent regardless of which direction the archive lists them.
for canonical in members:
    if canonical == expected_root:
        continue
    for parent in PurePosixPath(canonical).parents:
        key = parent.as_posix()
        if key in ("", ".", expected_root):
            continue
        if types.get(key) == "file":
            raise SystemExit(f"file/directory path conflict at {key!r} for {canonical!r}")

# Cross-platform case-fold collisions include implicit parent directories, not
# just explicitly declared members: extracting A/x and a/y on a case-insensitive
# filesystem would merge unrelated directories.
folded: dict[str, str] = {}
for canonical in sorted(types):
    key = canonical.casefold()
    previous = folded.get(key)
    if previous is not None and previous != canonical:
        raise SystemExit(
            f"case-colliding archive paths: {previous!r} and {canonical!r}"
        )
    folded[key] = canonical
