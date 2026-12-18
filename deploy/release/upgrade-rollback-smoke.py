#!/usr/bin/env python3
"""Local release-bundle upgrade/rollback compatibility gate.

Verifies and extracts two fixed local release bundles with verify-archive.sh,
uses the old packaged binary to build a tiny index, then checks either:

- same-format newer package read: the new binary reads/serves the old index
  (CLI search + HTTP health/capabilities/stats/search/file) without changing
  CURRENT or any file in the retained generation tree, and the old binary can
  still read/serve the original generation (rollback);
- unsupported format: the new binary explicitly rejects the old index via CLI
  and serve with a format/rebuild error and never changes CURRENT or any old
  file; the old binary still reads/serves the original generation (rollback).

This is a dry-run/local gate only: it does not tag, publish, sign, migrate or
rewrite any index; use --dry-run to verify bundle identities/formats without
executing either bundled binary.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

REPORT_ORDER = (
    "mode",
    "old_archive",
    "old_archive_sha256",
    "old_build_sha",
    "old_platform",
    "old_index_format",
    "old_extractor_version",
    "new_archive",
    "new_archive_sha256",
    "new_build_sha",
    "new_platform",
    "new_index_format",
    "new_extractor_version",
    "old_generation",
    "checks",
    "dry_run",
    "host_platform",
)


def fail(message: str) -> None:
    raise SystemExit(f"upgrade-rollback gate FAILED: {message}")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run_checked(
    argv: list[str],
    *,
    timeout: float = 120,
    what: str,
    env: dict[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
    try:
        completed = subprocess.run(
            argv,
            capture_output=True,
            text=True,
            timeout=timeout,
            env=env,
        )
    except OSError as exc:
        fail(f"{what}: cannot execute {argv[0]}: {exc}")
    except subprocess.TimeoutExpired:
        fail(f"{what}: timed out after {timeout}s: {' '.join(argv)}")
    return completed


def verify_and_extract(script_dir: Path, tarball: Path, out_dir: Path) -> Path:
    out_dir.mkdir(parents=True, exist_ok=True)
    completed = run_checked(
        [
            "bash",
            str(script_dir / "verify-archive.sh"),
            str(tarball),
            str(out_dir),
        ],
        what=f"verify archive {tarball}",
    )
    if completed.returncode != 0:
        fail(
            f"verify-archive.sh rejected {tarball}:\n"
            f"stdout:\n{completed.stdout}\nstderr:\n{completed.stderr}"
        )
    if not tarball.name.endswith(".tar.gz"):
        fail(f"release bundle must be a .tar.gz archive: {tarball}")
    # derive the extraction root from the native temp path instead of parsing
    # verify-archive.sh stdout, which is a POSIX path under Git Bash on Windows
    root = out_dir / tarball.name[: -len(".tar.gz")]
    if not root.is_dir():
        fail(f"verify-archive.sh completed without extracted root {root}")
    return root


def load_identity(extracted_root: Path) -> dict:
    path = extracted_root / "RELEASE-INFO.json"
    try:
        identity = json.loads(path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        fail(f"cannot read {path}: {exc}")
    return identity


def parse_build_info(binary: Path, label: str) -> dict[str, str]:
    completed = run_checked(
        [str(binary), "build-info"], timeout=30, what=f"{label} build-info"
    )
    if completed.returncode != 0:
        fail(
            f"{label} build-info failed ({completed.returncode}): "
            f"{completed.stderr}\n{completed.stdout}"
        )
    fields: dict[str, str] = {}
    for line in completed.stdout.splitlines():
        if ":" in line:
            key, value = line.split(":", 1)
            fields[key.strip()] = value.strip()
    return fields


def check_binary_identity(binary: Path, identity: dict, label: str) -> None:
    info = parse_build_info(binary, label)
    if info.get("commit") != identity["build_sha"]:
        fail(
            f"{label} binary build-info commit {info.get('commit')!r} != "
            f"RELEASE-INFO build_sha {identity['build_sha']!r}"
        )
    if info.get("dirty") != "false":
        fail(f"{label} binary reports dirty/unknown: {info.get('dirty')!r}")
    if info.get("index_format") != str(identity["index_format"]):
        fail(
            f"{label} binary build-info index_format {info.get('index_format')!r} != "
            f"RELEASE-INFO index_format {identity['index_format']}"
        )
    if info.get("version") != identity["build_version"]:
        fail(
            f"{label} binary build-info version {info.get('version')!r} != "
            f"RELEASE-INFO build_version {identity['build_version']!r}"
        )


def manifest_for(index_dir: Path, label: str) -> tuple[str, dict]:
    current_path = index_dir / "CURRENT"
    if not current_path.is_file():
        fail(f"{label}: missing CURRENT at {current_path}")
    generation = current_path.read_text(encoding="utf-8").strip()
    if not generation:
        fail(f"{label}: CURRENT is empty")
    manifest_path = index_dir / "generations" / generation / "manifest.json"
    if not manifest_path.is_file():
        fail(f"{label}: missing manifest {manifest_path}")
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except Exception as exc:  # noqa: BLE001
        fail(f"{label}: invalid manifest {manifest_path}: {exc}")
    return generation, manifest


def build_index(
    binary: Path, source_dir: Path, index_dir: Path, label: str
) -> tuple[str, dict]:
    completed = run_checked(
        [str(binary), "index", str(source_dir), "-o", str(index_dir), "--json"],
        what=f"{label} index",
    )
    if completed.returncode != 0:
        fail(
            f"{label} index failed ({completed.returncode}):\n"
            f"stdout:\n{completed.stdout}\nstderr:\n{completed.stderr}"
        )
    return manifest_for(index_dir, label)


def is_sqlite_wal_sidecar(rel: str) -> bool:
    """SQLite read-only WAL connections may create/refresh these sidecars.

    They are transient lock-index/WAL files, not the retained generation
    payload. Every other path (CURRENT, manifest, index.sqlite, content packs,
    segments, and any new generation directory) is hashed and compared.
    """
    parts = rel.split("/")
    return bool(parts) and parts[-1] in ("index.sqlite-wal", "index.sqlite-shm")


def tree_state(
    index_dir: Path, label: str, *, ignore_sqlite_sidecars: bool = True
) -> dict[str, str]:
    state: dict[str, str] = {}
    for path in sorted(index_dir.rglob("*")):
        if path.is_symlink():
            fail(f"{label}: unexpected symlink in index tree: {path}")
        if path.is_dir():
            continue
        if not path.is_file():
            fail(f"{label}: unexpected non-file in index tree: {path}")
        rel = path.relative_to(index_dir).as_posix()
        if ignore_sqlite_sidecars and is_sqlite_wal_sidecar(rel):
            continue
        state[rel] = sha256_file(path)
    if "CURRENT" not in state:
        fail(f"{label}: index tree has no CURRENT")
    return state


def assert_tree_unchanged(
    before: dict[str, str], after: dict[str, str], label: str
) -> None:
    if before == after:
        return
    keys = sorted(set(before) | set(after))
    changed = []
    for key in keys:
        if key not in after:
            changed.append(f"removed:{key}")
        elif key not in before:
            changed.append(f"added:{key}")
        elif before[key] != after[key]:
            changed.append(f"modified:{key}")
    fail(f"{label}: retained index tree changed: {', '.join(changed[:20])}")


def run_cli_search(binary: Path, index_dir: Path, expected_gen: str, label: str) -> None:
    completed = run_checked(
        [str(binary), "search", "f", "-i", str(index_dir), "--json"],
        timeout=60,
        what=f"{label} CLI search",
    )
    if completed.returncode != 0:
        fail(
            f"{label}: CLI search failed ({completed.returncode}):\n"
            f"{completed.stderr}\n{completed.stdout}"
        )
    try:
        payload = json.loads(completed.stdout)
    except json.JSONDecodeError as exc:
        fail(f"{label}: CLI search returned invalid JSON: {exc}: {completed.stdout!r}")
    if payload.get("snapshot_id") != expected_gen:
        fail(
            f"{label}: CLI search snapshot_id {payload.get('snapshot_id')!r} != "
            f"expected {expected_gen!r}"
        )
    if not payload.get("hits"):
        fail(f"{label}: CLI search returned no hits for the tiny fixture")


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def http_json(url: str, timeout: float = 5) -> tuple[int, dict]:
    with urllib.request.urlopen(url, timeout=timeout) as response:
        status = response.status
        body = response.read().decode("utf-8")
    return status, json.loads(body)


def http_text(url: str, timeout: float = 5) -> tuple[int, str]:
    with urllib.request.urlopen(url, timeout=timeout) as response:
        status = response.status
        body = response.read().decode("utf-8", errors="replace")
    return status, body


def stop_process(proc: subprocess.Popen[str]) -> None:
    if proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)


def run_serve_checks(
    binary: Path,
    web_dir: Path,
    index_dir: Path,
    expected_sha: str,
    expected_format: int,
    expected_gen: str,
    log_path: Path,
    label: str,
) -> None:
    port = free_port()
    argv = [
        str(binary),
        "serve",
        "-i",
        str(index_dir),
        "--static-dir",
        str(web_dir),
        "--port",
        str(port),
    ]
    with log_path.open("w", encoding="utf-8") as log:
        proc = subprocess.Popen(
            argv,
            stdout=log,
            stderr=subprocess.STDOUT,
            text=True,
        )
        try:
            deadline = time.time() + 20
            health: dict | None = None
            last_error = "no response"
            while time.time() < deadline:
                if proc.poll() is not None:
                    log.flush()
                    fail(
                        f"{label}: serve exited early ({proc.returncode}):\n"
                        f"{log_path.read_text(encoding='utf-8', errors='replace')}"
                    )
                try:
                    status, body = http_json(
                        f"http://127.0.0.1:{port}/api/v1/health", timeout=1
                    )
                    if status == 200 and body.get("ready") is True:
                        health = body
                        break
                    last_error = f"health status={status} body={body}"
                except Exception as exc:  # noqa: BLE001
                    last_error = str(exc)
                time.sleep(0.1)
            if health is None:
                fail(f"{label}: health never reported ready=true: {last_error}")
            if health.get("failed_checks") != []:
                fail(f"{label}: health failed_checks={health.get('failed_checks')!r}")
            if health.get("snapshot_id") != expected_gen:
                fail(
                    f"{label}: health snapshot_id {health.get('snapshot_id')!r} != "
                    f"expected {expected_gen!r}"
                )
            if health.get("build", {}).get("commit") != expected_sha:
                fail(
                    f"{label}: health build.commit {health.get('build', {}).get('commit')!r} "
                    f"!= expected {expected_sha!r}"
                )
            _, caps = http_json(f"http://127.0.0.1:{port}/api/v1/capabilities")
            caps_build = caps.get("build", {})
            if caps_build.get("commit") != expected_sha:
                fail(
                    f"{label}: capabilities build.commit {caps_build.get('commit')!r} != "
                    f"expected {expected_sha!r}"
                )
            if caps_build.get("dirty") != "false":
                fail(f"{label}: capabilities build.dirty {caps_build.get('dirty')!r} != false")
            if caps.get("index_format") != expected_format:
                fail(
                    f"{label}: capabilities index_format {caps.get('index_format')!r} != "
                    f"expected {expected_format}"
                )
            if caps.get("snapshot_id") != expected_gen:
                fail(
                    f"{label}: capabilities snapshot_id {caps.get('snapshot_id')!r} != "
                    f"expected {expected_gen!r}"
                )
            _, stats = http_json(f"http://127.0.0.1:{port}/api/v1/stats")
            if stats.get("snapshot_id") != expected_gen:
                fail(
                    f"{label}: stats snapshot_id {stats.get('snapshot_id')!r} != "
                    f"expected {expected_gen!r}"
                )
            if stats.get("build", {}).get("commit") != expected_sha:
                fail(
                    f"{label}: stats build.commit {stats.get('build', {}).get('commit')!r} "
                    f"!= expected {expected_sha!r}"
                )
            if stats.get("build", {}).get("index_format") != expected_format:
                fail(
                    f"{label}: stats build.index_format {stats.get('build', {}).get('index_format')!r} "
                    f"!= expected {expected_format}"
                )
            _, search = http_json(f"http://127.0.0.1:{port}/api/v1/search?q=f")
            if search.get("snapshot_id") != expected_gen:
                fail(
                    f"{label}: HTTP search snapshot_id {search.get('snapshot_id')!r} != "
                    f"expected {expected_gen!r}"
                )
            if not search.get("hits"):
                fail(f"{label}: HTTP search returned no hits")
            _, file_body = http_json(f"http://127.0.0.1:{port}/api/v1/file?path=a.c")
            if file_body.get("path") != "a.c":
                fail(f"{label}: HTTP file response path mismatch: {file_body!r}")
            if file_body.get("snapshot_id") not in (None, expected_gen):
                fail(
                    f"{label}: HTTP file snapshot_id {file_body.get('snapshot_id')!r} != "
                    f"expected {expected_gen!r}"
                )
            _, root_html = http_text(f"http://127.0.0.1:{port}/")
            if "assets/" not in root_html:
                fail(f"{label}: bundled web root did not serve index assets: {root_html!r}")
        finally:
            stop_process(proc)


def assert_format_rejection_text(text: str, old_format: int, new_format: int, label: str) -> None:
    if not re.search(r"format", text, re.IGNORECASE):
        fail(f"{label}: rejection does not mention index format: {text!r}")
    if not re.search(r"not supported|incompatible|unsupported", text, re.IGNORECASE):
        fail(f"{label}: rejection does not state unsupported/incompatible format: {text!r}")
    if "rebuild" not in text.lower():
        fail(f"{label}: rejection does not tell the operator to rebuild: {text!r}")
    if str(old_format) not in text or str(new_format) not in text:
        fail(
            f"{label}: rejection must name actual format {old_format} and expected "
            f"{new_format}: {text!r}"
        )


def expect_mismatch_rejection(
    new_bin: Path,
    index_dir: Path,
    old_format: int,
    new_format: int,
) -> None:
    completed = run_checked(
        [str(new_bin), "search", "f", "-i", str(index_dir)],
        timeout=60,
        what="new package CLI mismatch rejection",
    )
    if completed.returncode == 0:
        fail("new package unexpectedly accepted an unsupported-format index via CLI")
    text = completed.stdout + "\n" + completed.stderr
    assert_format_rejection_text(text, old_format, new_format, "new package CLI")

    port = free_port()
    proc = subprocess.Popen(
        [
            str(new_bin),
            "serve",
            "-i",
            str(index_dir),
            "--port",
            str(port),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        try:
            output, _ = proc.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            stop_process(proc)
            fail("new package serve did not reject an unsupported-format index")
    finally:
        stop_process(proc)
    if proc.returncode == 0:
        fail("new package serve unexpectedly accepted an unsupported-format index")
    assert_format_rejection_text(
        output or "", old_format, new_format, "new package serve"
    )


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Verified local release-bundle upgrade/rollback compatibility gate"
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="verify/extract bundles and report planned mode without executing binaries",
    )
    parser.add_argument("old_archive", type=Path)
    parser.add_argument("new_archive", type=Path)
    args = parser.parse_args()

    script_dir = Path(__file__).resolve().parent
    old_archive = args.old_archive.resolve()
    new_archive = args.new_archive.resolve()
    if not old_archive.is_file():
        fail(f"old archive missing: {old_archive}")
    if not new_archive.is_file():
        fail(f"new archive missing: {new_archive}")
    if old_archive == new_archive:
        fail("old and new archives must be two distinct release bundles")

    tmp = Path(tempfile.mkdtemp(prefix="openxref-upgrade-"))
    try:
        old_root = verify_and_extract(script_dir, old_archive, tmp / "extract-old")
        new_root = verify_and_extract(script_dir, new_archive, tmp / "extract-new")
        old_id = load_identity(old_root)
        new_id = load_identity(new_root)
        old_archive_sha = sha256_file(old_archive)
        new_archive_sha = sha256_file(new_archive)
        if old_id["platform"] != new_id["platform"]:
            fail(
                "old/new release bundles have different platforms: "
                f"{old_id['platform']!r} vs {new_id['platform']!r}"
            )
        if old_archive_sha == new_archive_sha:
            fail("old and new archives have identical SHA-256; expected two distinct release bundles")
        if old_id["build_sha"] == new_id["build_sha"]:
            fail(
                "old and new bundles must have distinct build_sha values, got "
                f"{old_id['build_sha']!r} for both"
            )
        old_format = int(old_id["index_format"])
        new_format = int(new_id["index_format"])
        mode = (
            "same-format-read"
            if old_format == new_format
            else "unsupported-format-reject"
        )
        report: dict[str, str] = {
            "mode": mode,
            "old_archive": str(old_archive),
            "old_archive_sha256": old_archive_sha,
            "old_build_sha": str(old_id["build_sha"]),
            "old_platform": str(old_id["platform"]),
            "old_index_format": str(old_format),
            "old_extractor_version": "not-executed (dry-run)",
            "new_archive": str(new_archive),
            "new_archive_sha256": new_archive_sha,
            "new_build_sha": str(new_id["build_sha"]),
            "new_platform": str(new_id["platform"]),
            "new_index_format": str(new_format),
            "new_extractor_version": "not-executed (dry-run)",
            "old_generation": "not-executed (dry-run)",
            "checks": "archive-verify, bundle-identity",
            "dry_run": "true" if args.dry_run else "false",
            "host_platform": f"{platform.system().lower()}/{platform.machine().lower()}",
        }
        if args.dry_run:
            for key in REPORT_ORDER:
                print(f"{key}: {report[key]}")
            print("upgrade rollback smoke ok (dry-run)")
            return 0

        old_bin = old_root / old_id["binary"]
        new_bin = new_root / new_id["binary"]
        if not old_bin.is_file() or not os.access(old_bin, os.X_OK):
            fail(
                f"old bundle binary is not executable on this host: {old_bin}; "
                "use --dry-run for cross-platform identity checks"
            )
        if not new_bin.is_file() or not os.access(new_bin, os.X_OK):
            fail(
                f"new bundle binary is not executable on this host: {new_bin}; "
                "use --dry-run for cross-platform identity checks"
            )
        check_binary_identity(old_bin, old_id, "old package")
        check_binary_identity(new_bin, new_id, "new package")

        source_dir = tmp / "src"
        source_dir.mkdir()
        (source_dir / "a.c").write_text(
            "int f(void) { return 0; }\nint use(void) { return f(); }\n",
            encoding="utf-8",
        )

        old_index = tmp / "index-old"
        old_generation, old_manifest = build_index(
            old_bin, source_dir, old_index, "old package"
        )
        if old_manifest.get("format") != old_format:
            fail(
                f"old package produced manifest format {old_manifest.get('format')!r} "
                f"!= RELEASE-INFO index_format {old_format}"
            )
        if old_manifest.get("builder", {}).get("commit") != old_id["build_sha"]:
            fail(
                f"old index builder commit {old_manifest.get('builder', {}).get('commit')!r} "
                f"!= old package build_sha {old_id['build_sha']!r}"
            )
        if old_manifest.get("builder", {}).get("dirty") != "false":
            fail("old index builder dirty flag is not false")
        old_extractor = old_manifest.get("extractor_version")
        if not isinstance(old_extractor, int):
            fail(f"old index manifest has no integer extractor_version: {old_extractor!r}")

        # Derive the new binary's extractor version in an independent temp index
        # so the retained old snapshot/CURRENT are never touched by a build.
        new_index = tmp / "index-new"
        new_generation, new_manifest = build_index(
            new_bin, source_dir, new_index, "new package"
        )
        if new_manifest.get("format") != new_format:
            fail(
                f"new package produced manifest format {new_manifest.get('format')!r} "
                f"!= RELEASE-INFO index_format {new_format}"
            )
        if new_manifest.get("builder", {}).get("commit") != new_id["build_sha"]:
            fail(
                f"new index builder commit {new_manifest.get('builder', {}).get('commit')!r} "
                f"!= new package build_sha {new_id['build_sha']!r}"
            )
        if new_manifest.get("builder", {}).get("dirty") != "false":
            fail("new index builder dirty flag is not false")
        new_extractor = new_manifest.get("extractor_version")
        if not isinstance(new_extractor, int):
            fail(f"new index manifest has no integer extractor_version: {new_extractor!r}")

        report["old_extractor_version"] = str(old_extractor)
        report["new_extractor_version"] = str(new_extractor)
        report["old_generation"] = old_generation

        before = tree_state(old_index, "old index before new-package checks")
        if mode == "same-format-read":
            run_cli_search(new_bin, old_index, old_generation, "new package")
            run_serve_checks(
                new_bin,
                new_root / "web",
                old_index,
                new_id["build_sha"],
                new_format,
                old_generation,
                tmp / "serve-new.log",
                "new package",
            )
            assert_tree_unchanged(
                before,
                tree_state(old_index, "old index after new-package read"),
                "same-format new-package read",
            )
            run_cli_search(old_bin, old_index, old_generation, "old package rollback")
            run_serve_checks(
                old_bin,
                old_root / "web",
                old_index,
                old_id["build_sha"],
                old_format,
                old_generation,
                tmp / "serve-old.log",
                "old package rollback",
            )
            assert_tree_unchanged(
                before,
                tree_state(old_index, "old index after rollback"),
                "same-format rollback",
            )
            report["checks"] = (
                "archive-verify, old-index, new-read, "
                "old-index-unchanged, rollback-old-read, rollback-index-unchanged"
            )
        else:
            strict_before = tree_state(
                old_index,
                "old index before format rejection",
                ignore_sqlite_sidecars=False,
            )
            expect_mismatch_rejection(new_bin, old_index, old_format, new_format)
            assert_tree_unchanged(
                strict_before,
                tree_state(
                    old_index,
                    "old index after format rejection",
                    ignore_sqlite_sidecars=False,
                ),
                "unsupported-format rejection",
            )
            run_cli_search(old_bin, old_index, old_generation, "old package rollback")
            run_serve_checks(
                old_bin,
                old_root / "web",
                old_index,
                old_id["build_sha"],
                old_format,
                old_generation,
                tmp / "serve-old.log",
                "old package rollback",
            )
            assert_tree_unchanged(
                before,
                tree_state(old_index, "old index after rollback"),
                "unsupported-format rollback",
            )
            report["checks"] = (
                "archive-verify, old-index, new-format-rejected, "
                "old-index-unchanged, rollback-old-read, rollback-index-unchanged"
            )
        # Keep references alive/used for clarity.
        del new_generation
        for key in REPORT_ORDER:
            print(f"{key}: {report[key]}")
        print("upgrade rollback smoke ok")
        return 0
    finally:
        # Best-effort cleanup of the gate's private temp tree.
        if os.environ.get("OPENXREF_UPGRADE_KEEP_TMP") != "1":
            shutil.rmtree(tmp, ignore_errors=True)
        else:
            print(f"kept temp dir: {tmp}", file=sys.stderr)


if __name__ == "__main__":
    raise SystemExit(main())
