#!/usr/bin/env python3
"""Verify SHA256SUMS + RELEASE-INFO binary identity in an extracted release.

This script is safe to run standalone: it never follows symbolic links and
refuses any symlink inside the extracted tree, validates the closed
RELEASE-INFO.json schema and binds the packaged binary bytes to its declared
SHA-256.
"""

import hashlib
import json
import os
import re
import sys
from pathlib import Path

IDENTITY_NAME = "RELEASE-INFO.json"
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
IDENTITY_KIND = "openxref-release-identity"
VERSION_RE = re.compile(r"(?:v[0-9A-Za-z][0-9A-Za-z._-]{0,63}|ci-[0-9a-f]{7,40})")
BUILD_SHA_RE = re.compile(r"[0-9a-f]{40}")
SHA256_RE = re.compile(r"[0-9a-f]{64}")
PLATFORM_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")


def fail(message: str) -> None:
    raise SystemExit(message)


def validate_identity(root: Path) -> dict:
    path = root / IDENTITY_NAME
    if path.is_symlink():
        fail(f"{IDENTITY_NAME} must not be a symlink")
    if not path.is_file():
        fail(f"missing {IDENTITY_NAME}")
    if path.stat().st_size > 64 * 1024:
        fail(f"{IDENTITY_NAME} is too large")
    try:
        identity = json.loads(path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        fail(f"invalid {IDENTITY_NAME}: {exc}")
    if not isinstance(identity, dict):
        fail(f"{IDENTITY_NAME} must be a JSON object")
    if set(identity.keys()) != IDENTITY_KEYS:
        fail(f"{IDENTITY_NAME} keys must be {sorted(IDENTITY_KEYS)}")
    if identity.get("schema_version") != 1 or isinstance(
        identity.get("schema_version"), bool
    ):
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
    if (
        not isinstance(index_format, int)
        or isinstance(index_format, bool)
        or index_format < 1
    ):
        fail("invalid RELEASE-INFO index_format")
    binary = identity.get("binary")
    if binary not in ("xref", "xref.exe"):
        fail(f"invalid RELEASE-INFO binary: {binary!r}")
    binary_sha = identity.get("binary_sha256")
    if not isinstance(binary_sha, str) or not SHA256_RE.fullmatch(binary_sha):
        fail(f"invalid RELEASE-INFO binary_sha256: {binary_sha!r}")
    if identity.get("dirty") is not False:
        fail("RELEASE-INFO must record dirty=false")

    binary_path = root / binary
    if binary_path.is_symlink():
        fail(f"packaged binary must not be a symlink: {binary}")
    if not binary_path.is_file():
        fail(f"packaged binary is missing: {binary}")
    actual = hashlib.sha256(binary_path.read_bytes()).hexdigest()
    if actual != binary_sha:
        fail(
            f"packaged binary sha256 mismatch: actual {actual} != RELEASE-INFO {binary_sha}"
        )
    return identity


def main() -> int:
    if len(sys.argv) != 2:
        fail("usage: verify-manifest.py <extracted-root>")
    root_arg = Path(sys.argv[1])
    if root_arg.is_symlink():
        fail("extracted root must not be a symlink")
    if not root_arg.is_dir():
        fail(f"extracted root is missing: {root_arg}")
    root = root_arg.resolve()
    manifest = root / "SHA256SUMS"
    if manifest.is_symlink():
        fail("SHA256SUMS must not be a symlink")
    if not manifest.is_file():
        fail("missing SHA256SUMS")

    listed: list[str] = []
    seen: set[str] = set()
    for line in manifest.read_text(encoding="utf-8").splitlines():
        if not line:
            fail("blank line in SHA256SUMS")
        digest, sep, rel = line.partition("  ")
        if not sep:
            fail(f"malformed SHA256SUMS line: {line!r}")
        if not re.fullmatch(r"[0-9a-f]{64}", digest):
            fail(f"invalid sha256 digest: {digest!r}")
        if not rel or "\\" in rel:
            fail(f"invalid relative path: {rel!r}")
        pure = Path(rel)
        if pure.is_absolute() or ".." in pure.parts:
            fail(f"path escapes archive root: {rel!r}")
        if pure.as_posix() != rel:
            fail(f"non-canonical manifest path: {rel!r}")
        if rel in seen:
            fail(f"duplicate manifest path: {rel!r}")
        seen.add(rel)
        path = root / pure
        if path.is_symlink():
            fail(f"manifest path is a symlink: {rel!r}")
        if not path.is_file():
            fail(f"manifest path is missing: {rel!r}")
        actual = hashlib.sha256(path.read_bytes()).hexdigest()
        if actual != digest:
            fail(f"checksum mismatch for {rel!r}")
        listed.append(pure.as_posix())

    actual_files: set[str] = set()
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dir_ptr = Path(dirpath)
        for name in dirnames:
            candidate = dir_ptr / name
            if candidate.is_symlink():
                fail(f"symlink is not allowed in release tree: {candidate.relative_to(root)}")
        for name in filenames:
            candidate = dir_ptr / name
            if candidate.is_symlink():
                fail(f"symlink is not allowed in release tree: {candidate.relative_to(root)}")
            rel = candidate.relative_to(root).as_posix()
            if rel != "SHA256SUMS":
                actual_files.add(rel)

    if set(listed) != actual_files:
        missing = sorted(actual_files - set(listed))
        extra = sorted(set(listed) - actual_files)
        fail(
            "SHA256SUMS does not cover the archive exactly"
            + (f"; unlisted files: {missing}" if missing else "")
            + (f"; listed but absent: {extra}" if extra else "")
        )
    if IDENTITY_NAME not in seen:
        fail(f"SHA256SUMS must cover {IDENTITY_NAME}")
    validate_identity(root)
    print(f"verified {len(listed)} files", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
