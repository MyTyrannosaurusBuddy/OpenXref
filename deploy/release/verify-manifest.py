#!/usr/bin/env python3
"""Verify SHA256SUMS is complete, safe and matches the extracted tree."""

import hashlib
import re
import sys
from pathlib import Path

if len(sys.argv) != 2:
    raise SystemExit("usage: verify-manifest.py <extracted-root>")

root = Path(sys.argv[1]).resolve()
manifest = root / "SHA256SUMS"
if not manifest.is_file():
    raise SystemExit("missing SHA256SUMS")

listed: list[str] = []
seen: set[str] = set()
for line in manifest.read_text(encoding="utf-8").splitlines():
    if not line:
        raise SystemExit("blank line in SHA256SUMS")
    digest, sep, rel = line.partition("  ")
    if not sep:
        raise SystemExit(f"malformed SHA256SUMS line: {line!r}")
    if not re.fullmatch(r"[0-9a-f]{64}", digest):
        raise SystemExit(f"invalid sha256 digest: {digest!r}")
    if not rel or "\\" in rel:
        raise SystemExit(f"invalid relative path: {rel!r}")
    pure = Path(rel)
    if pure.is_absolute() or ".." in pure.parts:
        raise SystemExit(f"path escapes archive root: {rel!r}")
    if rel in seen:
        raise SystemExit(f"duplicate manifest path: {rel!r}")
    seen.add(rel)
    path = root / pure
    if not path.is_file():
        raise SystemExit(f"manifest path is missing: {rel!r}")
    actual = hashlib.sha256(path.read_bytes()).hexdigest()
    if actual != digest:
        raise SystemExit(f"checksum mismatch for {rel!r}")
    listed.append(pure.as_posix())

actual_files = sorted(
    path.relative_to(root).as_posix()
    for path in root.rglob("*")
    if path.is_file() and path.name != "SHA256SUMS"
)
if sorted(listed) != actual_files:
    missing = sorted(set(actual_files) - set(listed))
    extra = sorted(set(listed) - set(actual_files))
    raise SystemExit(
        "SHA256SUMS does not cover the archive exactly"
        + (f"; unlisted files: {missing}" if missing else "")
        + (f"; listed but absent: {extra}" if extra else "")
    )
print(f"verified {len(listed)} files", file=sys.stderr)
