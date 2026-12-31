#!/usr/bin/env python3
"""Regression tests for deploy/release/external-manifest.py."""

from __future__ import annotations

import hashlib
import io
import json
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent
SCRIPT = ROOT / "external-manifest.py"
VERSION = "v0.1.0-test"
BUILD_SHA = "a" * 40


def make_archive(
    path: Path,
    content: str,
    *,
    version: str = VERSION,
    platform: str = "linux",
    build_sha: str = BUILD_SHA,
    dirty: bool = False,
    include_identity: bool = True,
) -> None:
    root = path.name[: -len(".tar.gz")]
    binary_name = "xref.exe" if "windows" in platform else "xref"
    binary_data = f"binary payload for {path.name}".encode("utf-8")
    members = {
        f"{root}/README.md": content.encode("utf-8"),
        f"{root}/{binary_name}": binary_data,
    }
    if include_identity:
        identity = {
            "schema_version": 1,
            "kind": "openxref-release-identity",
            "version": version,
            "platform": platform,
            "build_sha": build_sha,
            "build_version": "0.1.0",
            "index_format": 21,
            "binary": binary_name,
            "binary_sha256": hashlib.sha256(binary_data).hexdigest(),
            "dirty": dirty,
        }
        members[f"{root}/RELEASE-INFO.json"] = (
            json.dumps(identity, indent=2, sort_keys=True) + "\n"
        ).encode("utf-8")
    with tarfile.open(path, "w:gz") as tar:
        for name, data in sorted(members.items()):
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mode = 0o644
            tar.addfile(info, io.BytesIO(data))


def run_cli(*args: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args],
        capture_output=True,
        text=True,
        timeout=60,
    )


class ExternalManifestTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.dist = self.root / "dist"
        self.dist.mkdir()
        self.linux = self.dist / f"openxref-{VERSION}-linux.tar.gz"
        self.windows = self.dist / f"openxref-{VERSION}-windows.tar.gz"
        make_archive(self.linux, "linux payload", platform="linux")
        make_archive(self.windows, "windows payload", platform="windows")
        self.manifest = self.dist / f"openxref-{VERSION}-external-sha256.json"

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def create(self, *archives: Path) -> subprocess.CompletedProcess:
        return run_cli(
            "create",
            "--version",
            VERSION,
            "--build-sha",
            BUILD_SHA,
            "--out",
            str(self.manifest),
            *[str(path) for path in archives],
        )

    def verify(self, version: str = VERSION, build_sha: str = BUILD_SHA) -> subprocess.CompletedProcess:
        return run_cli(
            "verify",
            "--manifest",
            str(self.manifest),
            "--artifacts-dir",
            str(self.dist),
            "--expect-version",
            version,
            "--expect-build-sha",
            build_sha,
        )

    def test_create_verify_binds_filename_platform_version_build_sha(self) -> None:
        created = self.create(self.linux, self.windows)
        self.assertEqual(created.returncode, 0, created.stderr)
        manifest = json.loads(self.manifest.read_text(encoding="utf-8"))
        self.assertEqual(manifest["schema_version"], 1)
        self.assertEqual(manifest["kind"], "openxref-external-sha256")
        self.assertEqual(manifest["version"], VERSION)
        self.assertEqual(manifest["build_sha"], BUILD_SHA)
        entries = manifest["artifacts"]
        self.assertEqual([entry["platform"] for entry in entries], ["linux", "windows"])
        self.assertEqual(entries[0]["filename"], self.linux.name)
        self.assertEqual(entries[1]["filename"], self.windows.name)
        self.assertEqual(len(entries[0]["sha256"]), 64)
        self.assertGreater(entries[0]["bytes"], 0)
        verified = self.verify()
        self.assertEqual(verified.returncode, 0, verified.stderr)
        self.assertIn("verified 2 external archive(s)", verified.stdout)

    def test_missing_archive_fails(self) -> None:
        self.assertEqual(self.create(self.linux, self.windows).returncode, 0)
        self.windows.unlink()
        failed = self.verify()
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("missing archive for platform 'windows'", failed.stderr)

    def test_duplicate_platform_or_filename_fails_on_create_and_verify(self) -> None:
        duplicate_create = self.create(self.linux, self.linux)
        self.assertNotEqual(duplicate_create.returncode, 0)
        self.assertIn("duplicate platform 'linux'", duplicate_create.stderr)

        self.assertEqual(self.create(self.linux, self.windows).returncode, 0)
        manifest = json.loads(self.manifest.read_text(encoding="utf-8"))
        manifest["artifacts"].append(dict(manifest["artifacts"][0]))
        self.manifest.write_text(json.dumps(manifest), encoding="utf-8")
        failed = self.verify()
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("duplicate platform in manifest", failed.stderr)

        manifest = json.loads(json.dumps(manifest))
        manifest["artifacts"][-1]["platform"] = "macos"
        self.manifest.write_text(json.dumps(manifest), encoding="utf-8")
        failed = self.verify()
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("does not match expected", failed.stderr)

    def test_changed_archive_bytes_fails(self) -> None:
        self.assertEqual(self.create(self.linux, self.windows).returncode, 0)
        with self.linux.open("ab") as handle:
            handle.write(b"tampered")
        failed = self.verify()
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("archive sha256 changed for", failed.stderr)

    def test_expected_version_and_build_sha_mismatch_fails(self) -> None:
        self.assertEqual(self.create(self.linux).returncode, 0)
        failed = self.verify(version="v0.2.0")
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("manifest version", failed.stderr)
        failed = self.verify(build_sha="b" * 40)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("manifest build_sha", failed.stderr)

    def test_unlisted_archive_for_same_version_fails(self) -> None:
        self.assertEqual(self.create(self.linux).returncode, 0)
        extra = self.dist / f"openxref-{VERSION}-macos.tar.gz"
        make_archive(extra, "macos payload", platform="macos")
        failed = self.verify()
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("unlisted archive for version", failed.stderr)

    def test_archive_identity_rejects_wrong_build_sha_and_platform_rename(self) -> None:
        # Same valid archive bytes declared with another build SHA.
        wrong_sha = "b" * 40
        failed = run_cli(
            "create",
            "--version",
            VERSION,
            "--build-sha",
            wrong_sha,
            "--out",
            str(self.manifest),
            str(self.linux),
        )
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("archive identity build_sha", failed.stderr)
        self.assertFalse(self.manifest.exists())

        # Same Linux archive bytes placed under a Windows filename.
        renamed = self.dist / f"openxref-{VERSION}-windows.tar.gz"
        self.windows.unlink()
        self.linux.rename(renamed)
        failed = self.create(renamed)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("archive identity platform 'linux'", failed.stderr)
        self.assertFalse(self.manifest.exists())

        # Even a hand-written manifest cannot make verify accept it.
        data = renamed.read_bytes()
        downloaded_manifest = {
            "schema_version": 1,
            "kind": "openxref-external-sha256",
            "version": VERSION,
            "build_sha": BUILD_SHA,
            "artifacts": [
                {
                    "filename": renamed.name,
                    "platform": "windows",
                    "sha256": hashlib.sha256(data).hexdigest(),
                    "bytes": len(data),
                }
            ],
        }
        self.manifest.write_text(json.dumps(downloaded_manifest), encoding="utf-8")
        failed = self.verify()
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("archive identity platform 'linux'", failed.stderr)

    def test_missing_or_dirty_archive_identity_fails(self) -> None:
        no_identity = self.dist / f"openxref-{VERSION}-linux.tar.gz"
        self.linux.unlink()
        make_archive(no_identity, "legacy no identity", include_identity=False)
        failed = self.create(no_identity)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("archive identity missing", failed.stderr)

        dirty = self.dist / f"openxref-{VERSION}-macos.tar.gz"
        make_archive(dirty, "dirty", platform="macos", dirty=True)
        failed = self.create(dirty)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("dirty=false", failed.stderr)

    def test_create_input_validation_fails_clearly(self) -> None:
        bad_name = self.dist / "openxref-v0.1.0-other-linux.tar.gz"
        make_archive(bad_name, "x", platform="linux")
        failed = self.create(bad_name)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("does not match openxref-", failed.stderr)

        missing = self.dist / f"openxref-{VERSION}-missing.tar.gz"
        failed = self.create(missing)
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("missing or not a file", failed.stderr)

        failed = run_cli(
            "create",
            "--version",
            VERSION,
            "--build-sha",
            "XYZ",
            "--out",
            str(self.manifest),
            str(self.linux),
        )
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("invalid build SHA", failed.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
