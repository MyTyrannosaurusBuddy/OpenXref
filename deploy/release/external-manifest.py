#!/usr/bin/env python3
"""Create and verify the external SHA-256 manifest for release archives.

The manifest is an external companion to the archive's internal SHA256SUMS:
it binds each archive's exact filename, platform, version, build SHA and
SHA-256/byte size. Verification rejects missing files, duplicate platforms or
filenames, changed archive bytes and mismatched expected version/build SHA.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
import tarfile
from pathlib import Path

KIND = "openxref-external-sha256"
IDENTITY_KIND = "openxref-release-identity"
IDENTITY_NAME = "RELEASE-INFO.json"
VERSION_RE = re.compile(r"(?:v[0-9A-Za-z][0-9A-Za-z._-]{0,63}|ci-[0-9a-f]{7,40})")
BUILD_SHA_RE = re.compile(r"[0-9a-f]{40}")
PLATFORM_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")
SHA256_RE = re.compile(r"[0-9a-f]{64}")
TOP_KEYS = {"schema_version", "kind", "version", "build_sha", "artifacts"}
ENTRY_KEYS = {"filename", "platform", "sha256", "bytes"}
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


class ManifestError(Exception):
    pass


def expect_value(ok: bool, message: str) -> None:
    if not ok:
        raise ManifestError(message)


def validate_version(value: str) -> str:
    expect_value(
        isinstance(value, str) and bool(VERSION_RE.fullmatch(value)),
        f"invalid version label: {value!r}",
    )
    return value


def validate_build_sha(value: str) -> str:
    expect_value(
        isinstance(value, str) and bool(BUILD_SHA_RE.fullmatch(value)),
        f"invalid build SHA: expected 40 lowercase hex characters, got {value!r}",
    )
    return value


def validate_platform(value: str) -> str:
    expect_value(
        isinstance(value, str) and bool(PLATFORM_RE.fullmatch(value)),
        f"invalid platform label: {value!r}",
    )
    return value


def archive_name(version: str, platform: str) -> str:
    return f"openxref-{version}-{platform}.tar.gz"


def platform_from_archive(path: Path, version: str) -> str:
    prefix = f"openxref-{version}-"
    name = path.name
    expect_value(
        name.startswith(prefix) and name.endswith(".tar.gz"),
        f"archive filename {name!r} does not match openxref-{version}-<platform>.tar.gz",
    )
    platform = name[len(prefix) : -len(".tar.gz")]
    validate_platform(platform)
    expect_value(
        name == archive_name(version, platform),
        f"archive filename {name!r} is not canonical",
    )
    return platform


def file_digest(path: Path) -> tuple[int, str]:
    expect_value(path.is_file(), f"archive is missing or not a file: {path}")
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(1024 * 1024)
            if not chunk:
                break
            size += len(chunk)
            digest.update(chunk)
    expect_value(size > 0, f"archive is empty: {path}")
    return size, digest.hexdigest()


def validate_identity(identity: object) -> dict:
    expect_value(isinstance(identity, dict), "archive identity must be a JSON object")
    expect_value(
        set(identity.keys()) == IDENTITY_KEYS,
        f"archive identity keys must be {sorted(IDENTITY_KEYS)}",
    )
    expect_value(
        identity.get("schema_version") == 1
        and not isinstance(identity.get("schema_version"), bool),
        "unsupported archive identity schema_version",
    )
    expect_value(identity.get("kind") == IDENTITY_KIND, "unexpected archive identity kind")
    validate_version(identity.get("version"))
    validate_platform(identity.get("platform"))
    validate_build_sha(identity.get("build_sha"))
    expect_value(
        isinstance(identity.get("build_version"), str)
        and bool(identity["build_version"]),
        "archive identity has invalid build_version",
    )
    index_format = identity.get("index_format")
    expect_value(
        isinstance(index_format, int)
        and not isinstance(index_format, bool)
        and index_format >= 1,
        "archive identity has invalid index_format",
    )
    binary = identity.get("binary")
    expect_value(
        binary in ("xref", "xref.exe"),
        f"archive identity has invalid binary name: {binary!r}",
    )
    binary_sha = identity.get("binary_sha256")
    expect_value(
        isinstance(binary_sha, str) and bool(SHA256_RE.fullmatch(binary_sha)),
        "archive identity has invalid binary_sha256",
    )
    expect_value(identity.get("dirty") is False, "archive identity must record dirty=false")
    return identity


def read_archive_identity(archive: Path, expected: dict) -> dict:
    """Read and verify embedded RELEASE-INFO.json and binary hash from an
    archive without extracting or executing anything. `expected` carries
    version, platform, build_sha and filename/root to bind."""
    expect_value(archive.is_file(), f"archive is missing or not a file: {archive}")
    expected_root = archive.name[: -len(".tar.gz")]
    expected_member = f"{expected_root}/{IDENTITY_NAME}"
    try:
        with tarfile.open(archive, "r:gz") as tar:
            members = tar.getmembers()
            identity_members = [
                m
                for m in members
                if m.name.endswith(f"/{IDENTITY_NAME}")
                and len(Path(m.name).parts) == 2
                and m.isfile()
            ]
            if not identity_members:
                raise ManifestError(
                    f"archive identity missing: {expected_member} not found in {archive.name}"
                )
            expect_value(
                len(identity_members) == 1,
                f"duplicate archive identity member in {archive.name}",
            )
            identity_member = identity_members[0]
            expect_value(
                identity_member.size <= 64 * 1024,
                f"archive identity is too large in {archive.name}",
            )
            identity_bytes = tar.extractfile(identity_member).read()
            try:
                identity = json.loads(identity_bytes.decode("utf-8"))
            except Exception as exc:  # noqa: BLE001
                raise ManifestError(f"invalid archive identity JSON in {archive.name}: {exc}") from exc
            identity = validate_identity(identity)
            expect_value(
                identity["version"] == expected["version"],
                f"archive identity version {identity['version']!r} != declared {expected['version']!r} for {archive.name}",
            )
            expect_value(
                identity["platform"] == expected["platform"],
                f"archive identity platform {identity['platform']!r} != filename/manifest platform {expected['platform']!r} for {archive.name}",
            )
            expect_value(
                identity["build_sha"] == expected["build_sha"],
                f"archive identity build_sha {identity['build_sha']!r} != declared {expected['build_sha']!r} for {archive.name}",
            )
            expect_value(
                expected_member == identity_member.name,
                f"archive root mismatch in {archive.name}: identity member {identity_member.name!r} != {expected_member!r}",
            )
            binary_member_name = f"{expected_root}/{identity['binary']}"
            binary_members = [m for m in members if m.name == binary_member_name and m.isfile()]
            expect_value(
                len(binary_members) == 1,
                f"archive binary {binary_member_name} missing or duplicated in {archive.name}",
            )
            digest = hashlib.sha256()
            extracted = tar.extractfile(binary_members[0])
            expect_value(extracted is not None, f"cannot read binary from {archive.name}")
            while True:
                chunk = extracted.read(1024 * 1024)
                if not chunk:
                    break
                digest.update(chunk)
            expect_value(
                digest.hexdigest() == identity["binary_sha256"],
                f"archive binary sha256 mismatch for {archive.name}: actual {digest.hexdigest()} != identity {identity['binary_sha256']}",
            )
    except tarfile.TarError as exc:
        raise ManifestError(f"invalid archive {archive}: {exc}") from exc
    return identity


def create_manifest(
    version: str,
    build_sha: str,
    archives: list[Path],
    output: Path,
) -> dict:
    validate_version(version)
    validate_build_sha(build_sha)
    expect_value(len(archives) > 0, "at least one archive is required")
    seen_platforms: set[str] = set()
    seen_filenames: set[str] = set()
    entries = []
    for raw in archives:
        path = Path(raw)
        platform = platform_from_archive(path, version)
        filename = path.name
        expect_value(
            platform not in seen_platforms,
            f"duplicate platform {platform!r}",
        )
        expect_value(
            filename not in seen_filenames,
            f"duplicate archive filename {filename!r}",
        )
        size, digest = file_digest(path)
        read_archive_identity(
            path,
            {
                "version": version,
                "platform": platform,
                "build_sha": build_sha,
                "filename": filename,
            },
        )
        seen_platforms.add(platform)
        seen_filenames.add(filename)
        entries.append(
            {
                "filename": filename,
                "platform": platform,
                "sha256": digest,
                "bytes": size,
            }
        )
    entries.sort(key=lambda entry: (entry["platform"], entry["filename"]))
    manifest = {
        "schema_version": 1,
        "kind": KIND,
        "version": version,
        "build_sha": build_sha,
        "artifacts": entries,
    }
    output = Path(output)
    expect_value(output.parent.is_dir(), f"manifest output directory does not exist: {output.parent}")
    output.write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    return manifest


def load_manifest(path: Path) -> dict:
    path = Path(path)
    expect_value(path.is_file(), f"missing manifest: {path}")
    try:
        manifest = json.loads(path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        raise ManifestError(f"invalid manifest JSON: {exc}") from exc
    expect_value(isinstance(manifest, dict), "manifest must be a JSON object")
    expect_value(
        set(manifest.keys()) == TOP_KEYS,
        f"manifest keys must be {sorted(TOP_KEYS)}, got {sorted(manifest.keys())}",
    )
    expect_value(
        manifest.get("schema_version") == 1
        and not isinstance(manifest.get("schema_version"), bool),
        "unsupported schema_version",
    )
    expect_value(manifest.get("kind") == KIND, "unexpected manifest kind")
    validate_version(manifest.get("version"))
    validate_build_sha(manifest.get("build_sha"))
    artifacts = manifest.get("artifacts")
    expect_value(
        isinstance(artifacts, list) and len(artifacts) > 0,
        "manifest artifacts must be a non-empty array",
    )
    version = manifest["version"]
    seen_platforms: set[str] = set()
    seen_filenames: set[str] = set()
    validated_entries = []
    for index, entry in enumerate(artifacts):
        expect_value(isinstance(entry, dict), f"artifact[{index}] must be an object")
        expect_value(
            set(entry.keys()) == ENTRY_KEYS,
            f"artifact[{index}] keys must be {sorted(ENTRY_KEYS)}",
        )
        platform = validate_platform(entry.get("platform"))
        filename = entry.get("filename")
        expected_name = archive_name(version, platform)
        expect_value(
            isinstance(filename, str) and filename == expected_name,
            f"artifact[{index}] filename {filename!r} does not match expected {expected_name!r}",
        )
        sha256 = entry.get("sha256")
        expect_value(
            isinstance(sha256, str) and bool(SHA256_RE.fullmatch(sha256)),
            f"artifact[{index}] has invalid sha256",
        )
        size = entry.get("bytes")
        expect_value(
            isinstance(size, int) and not isinstance(size, bool) and size >= 0,
            f"artifact[{index}] has invalid bytes",
        )
        expect_value(
            platform not in seen_platforms,
            f"duplicate platform in manifest: {platform!r}",
        )
        expect_value(
            filename not in seen_filenames,
            f"duplicate filename in manifest: {filename!r}",
        )
        seen_platforms.add(platform)
        seen_filenames.add(filename)
        validated_entries.append(entry)
    return manifest


def verify_manifest(
    manifest_path: Path,
    artifacts_dir: Path,
    expected_version: str,
    expected_build_sha: str,
) -> list[dict]:
    validate_version(expected_version)
    validate_build_sha(expected_build_sha)
    manifest = load_manifest(manifest_path)
    expect_value(
        manifest["version"] == expected_version,
        f"manifest version {manifest['version']!r} != expected {expected_version!r}",
    )
    expect_value(
        manifest["build_sha"] == expected_build_sha,
        f"manifest build_sha {manifest['build_sha']!r} != expected {expected_build_sha!r}",
    )
    artifacts_dir = Path(artifacts_dir)
    expect_value(
        artifacts_dir.is_dir(),
        f"artifacts directory does not exist: {artifacts_dir}",
    )
    listed = set()
    for entry in manifest["artifacts"]:
        filename = entry["filename"]
        path = artifacts_dir / filename
        expect_value(
            path.is_file(),
            f"missing archive for platform {entry['platform']!r}: {filename}",
        )
        size, digest = file_digest(path)
        expect_value(
            digest == entry["sha256"],
            f"archive sha256 changed for {filename}: actual {digest} != manifest {entry['sha256']}",
        )
        expect_value(
            size == entry["bytes"],
            f"archive byte count changed for {filename}: actual {size} != manifest {entry['bytes']}",
        )
        read_archive_identity(
            path,
            {
                "version": manifest["version"],
                "platform": entry["platform"],
                "build_sha": manifest["build_sha"],
                "filename": filename,
            },
        )
        listed.add(filename)
    # Reject unlisted archives for the same version/platform namespace so a
    # manifest cannot silently omit a produced platform artifact.
    expected_prefix = f"openxref-{manifest['version']}-"
    for path in sorted(artifacts_dir.glob(f"{expected_prefix}*.tar.gz")):
        expect_value(
            path.name in listed,
            f"unlisted archive for version {manifest['version']}: {path.name}",
        )
    return manifest["artifacts"]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    create = sub.add_parser("create", help="Create an external SHA-256 manifest")
    create.add_argument("--version", required=True)
    create.add_argument("--build-sha", required=True)
    create.add_argument("--out", type=Path, required=True)
    create.add_argument("archives", nargs="+", type=Path)
    verify = sub.add_parser("verify", help="Verify archives against a manifest")
    verify.add_argument("--manifest", type=Path, required=True)
    verify.add_argument("--artifacts-dir", type=Path, required=True)
    verify.add_argument("--expect-version", required=True)
    verify.add_argument("--expect-build-sha", required=True)
    args = parser.parse_args()
    try:
        if args.command == "create":
            manifest = create_manifest(
                args.version, args.build_sha, args.archives, args.out
            )
            print(
                f"wrote external manifest: {args.out} ({len(manifest['artifacts'])} artifact(s))"
            )
        else:
            entries = verify_manifest(
                args.manifest,
                args.artifacts_dir,
                args.expect_version,
                args.expect_build_sha,
            )
            summary = ", ".join(
                f"{entry['platform']}={entry['sha256'][:12]}" for entry in entries
            )
            print(f"verified {len(entries)} external archive(s): {summary}")
    except ManifestError as error:
        print(f"external manifest error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
