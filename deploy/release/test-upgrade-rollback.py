#!/usr/bin/env python3
"""Hermetic tests for deploy/release/upgrade-rollback-smoke.{sh,py}.

The gate is exercised with tiny fake release bundles whose packaged binary is
a small Python program implementing build-info/index/search/serve. This tests
both the same-format read/rollback path and the unsupported-format rejection
path without requiring a real Rust build or a network.
"""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent
WRAPPER = ROOT / "upgrade-rollback-smoke.sh"
GOLDEN = ROOT / "upgrade-rollback.golden.json"
GOLDEN_DATA = json.loads(GOLDEN.read_text(encoding="utf-8"))
FILE_TEMPLATE_KEYS = (
    "path",
    "start_line",
    "end_line",
    "total_lines",
    "lang",
    "encoding",
    "lines",
)
FAKE_BINARY_TEMPLATE = r'''#!/usr/bin/env python3
import json
import os
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

BUILD_SHA = "__BUILD_SHA__"
VERSION = "__VERSION__"
INDEX_FORMAT = __INDEX_FORMAT__
EXTRACTOR = __EXTRACTOR__
MUTATE_ON_READ = __MUTATE_ON_READ__
ACCEPT_ANY_FORMAT = __ACCEPT_ANY_FORMAT__
SIDECAR_MODE = "__SIDECAR_MODE__"
TAMPER_READ = "__TAMPER_READ__"
CRLF_ON_READ = __CRLF_ON_READ__
SEARCH_HITS = json.loads(__SEARCH_HITS_JSON__)
FILE_TEMPLATE = json.loads(__FILE_TEMPLATE_JSON__)

marker = os.environ.get("OPENXREF_FAKE_EXEC_MARKER")
if marker:
    with Path(marker).open("a", encoding="utf-8") as handle:
        handle.write("executed\n")


def parse_opt(args, name):
    if name not in args:
        return None
    return args[args.index(name) + 1]


def load_index(index_dir):
    index = Path(index_dir)
    gen = (index / "CURRENT").read_text(encoding="utf-8").strip()
    manifest_path = index / "generations" / gen / "manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    return gen, manifest


def format_mismatch(manifest):
    return (
        f"incompatible index format {manifest.get('format')} "
        f"(expected {INDEX_FORMAT}); rebuild with `xref index`"
    )


def check_readable(manifest):
    if ACCEPT_ANY_FORMAT:
        return
    if manifest.get("format") != INDEX_FORMAT:
        print(format_mismatch(manifest), file=sys.stderr)
        raise SystemExit(1)


def cmd_build_info():
    print(f"version: {VERSION}")
    print(f"commit: {BUILD_SHA}")
    print("dirty: false")
    print(f"index_format: {INDEX_FORMAT}")


def cmd_index(args):
    src = args[1]
    out = parse_opt(args, "-o") or ".xref"
    out_dir = Path(out)
    gen = f"gen-{BUILD_SHA[:7]}-{EXTRACTOR}"
    gen_dir = out_dir / "generations" / gen
    gen_dir.mkdir(parents=True, exist_ok=True)
    manifest = {
        "format": INDEX_FORMAT,
        "builder": {
            "version": VERSION,
            "commit": BUILD_SHA,
            "dirty": "false",
            "index_format": INDEX_FORMAT,
        },
        "generation": gen,
        "extractor_version": EXTRACTOR,
        "root": src,
        "files": 1,
        "symbols": 2,
        "refs": 1,
    }
    (gen_dir / "manifest.json").write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
    )
    (gen_dir / "index.sqlite").write_text("fake sqlite\n", encoding="utf-8")
    tmp = out_dir / "CURRENT.tmp"
    tmp.write_text(gen, encoding="utf-8")
    tmp.replace(out_dir / "CURRENT")
    print(json.dumps({"snapshot_id": gen, "format": INDEX_FORMAT}))


def add_sidecars(index, gen):
    gen_dir = Path(index) / "generations" / gen
    if SIDECAR_MODE == "empty":
        (gen_dir / "index.sqlite-wal").write_bytes(b"")
        (gen_dir / "index.sqlite-shm").write_bytes(b"sidecar")
    elif SIDECAR_MODE == "nonzero_wal":
        (gen_dir / "index.sqlite-wal").write_bytes(b"not-empty")
        (gen_dir / "index.sqlite-shm").write_bytes(b"sidecar")
    elif SIDECAR_MODE == "stray":
        (Path(index) / "index.sqlite-wal").write_bytes(b"")
    elif SIDECAR_MODE == "lease":
        lease_dir = Path(index) / ".reader-leases" / gen
        lease_dir.mkdir(parents=True, exist_ok=True)
        (lease_dir / "123-1-1-0.lease").write_text("lease\n", encoding="utf-8")


def search_payload(gen):
    hits = json.loads(json.dumps(SEARCH_HITS))
    if CRLF_ON_READ:
        for hit in hits:
            hit["text"] = hit["text"] + "\r"
    if TAMPER_READ == "search_text":
        hits[0]["text"] = hits[0]["text"].replace("return 0", "return 999")
    return {
        "snapshot_id": gen,
        "hits": hits,
        "complete": True,
        "truncated": False,
        "candidate_files": 1,
        "scanned_files": 1,
    }


def file_payload(gen):
    body = json.loads(json.dumps(FILE_TEMPLATE))
    if TAMPER_READ == "file_return_999":
        body["lines"][0] = body["lines"][0].replace("return 0", "return 999")
    if CRLF_ON_READ:
        body["lines"] = [line + "\r" for line in body["lines"]]
    if TAMPER_READ != "omit_file_snapshot_id":
        body["snapshot_id"] = gen
    return body


def cmd_search(args):
    index = parse_opt(args, "-i") or ".xref"
    pin = parse_opt(args, "--snapshot")
    if "--json" in args and (pin is None or not pin.strip()):
        print("Error: --json requires a non-empty --snapshot <generation>", file=sys.stderr)
        raise SystemExit(1)
    gen, manifest = load_index(index)
    check_readable(manifest)
    if pin is not None and pin != gen:
        print(f"Error: snapshot mismatch: expected {pin}, loaded {gen}", file=sys.stderr)
        raise SystemExit(1)
    add_sidecars(index, gen)
    print(json.dumps(search_payload(gen)))


def cmd_serve(args):
    index = parse_opt(args, "-i") or ".xref"
    port = int(parse_opt(args, "--port") or "0")
    gen, manifest = load_index(index)
    check_readable(manifest)
    add_sidecars(index, gen)
    if MUTATE_ON_READ:
        (Path(index) / "MUTATED_BY_NEW_READ").write_text("oops\n", encoding="utf-8")

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def send_json(self, obj, status=200):
            data = json.dumps(obj).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            path = self.path.split("?", 1)[0]
            if path == "/api/v1/health":
                self.send_json(
                    {
                        "status": "ok",
                        "liveness": "ok",
                        "readiness": "loaded_snapshot",
                        "ready": True,
                        "failed_checks": [],
                        "snapshot_id": gen,
                        "build": {
                            "version": VERSION,
                            "commit": BUILD_SHA,
                            "dirty": "false",
                            "index_format": INDEX_FORMAT,
                        },
                    }
                )
            elif path == "/api/v1/capabilities":
                self.send_json(
                    {
                        "api_version": "v1",
                        "snapshot_id": gen,
                        "index_format": INDEX_FORMAT,
                        "build": {
                            "version": VERSION,
                            "commit": BUILD_SHA,
                            "dirty": "false",
                        },
                    }
                )
            elif path == "/api/v1/stats":
                self.send_json(
                    {
                        "snapshot_id": gen,
                        "generation": gen,
                        "build": {
                            "version": VERSION,
                            "commit": BUILD_SHA,
                            "dirty": "false",
                            "index_format": INDEX_FORMAT,
                        },
                        "files": 1,
                        "symbols": 1,
                        "refs": 1,
                    }
                )
            elif path == "/api/v1/search":
                self.send_json(search_payload(gen))
            elif path == "/api/v1/file":
                self.send_json(file_payload(gen))
            elif path == "/":
                data = (
                    b'<!doctype html><html><body><script src="assets/app.js">'
                    b"</script></body></html>"
                )
                self.send_response(200)
                self.send_header("Content-Type", "text/html")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
            else:
                self.send_json({"error": "not found"}, 404)

    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


def main():
    args = sys.argv[1:]
    if not args:
        raise SystemExit("missing subcommand")
    cmd = args[0]
    if cmd == "build-info":
        cmd_build_info()
    elif cmd == "index":
        cmd_index(args)
    elif cmd == "search":
        cmd_search(args)
    elif cmd == "serve":
        cmd_serve(args)
    else:
        raise SystemExit(f"unexpected fake command: {cmd}")


if __name__ == "__main__":
    main()
'''


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def make_bundle(
    dist: Path,
    *,
    version: str,
    platform: str,
    build_sha: str,
    index_format: int,
    extractor: int = 43,
    mutate: bool = False,
    accept_any: bool = False,
    sidecars: bool = False,
    sidecar_mode: str | None = None,
    tamper: str = "none",
    crlf: bool = False,
) -> Path:
    root_name = f"openxref-{version}-{platform}"
    root = dist / root_name
    if root.exists():
        raise AssertionError(f"bundle root already exists: {root}")
    (root / "web").mkdir(parents=True)
    binary_name = "xref.exe" if platform == "windows" else "xref"
    binary = FAKE_BINARY_TEMPLATE
    effective_sidecar_mode = (
        sidecar_mode if sidecar_mode is not None else ("empty" if sidecars else "none")
    )
    file_template = {key: GOLDEN_DATA["file"][key] for key in FILE_TEMPLATE_KEYS}
    for key, value in {
        "__BUILD_SHA__": build_sha,
        "__VERSION__": "0.1.0",
        "__INDEX_FORMAT__": str(index_format),
        "__EXTRACTOR__": str(extractor),
        "__MUTATE_ON_READ__": "True" if mutate else "False",
        "__ACCEPT_ANY_FORMAT__": "True" if accept_any else "False",
        "__SIDECAR_MODE__": effective_sidecar_mode,
        "__TAMPER_READ__": tamper,
        "__CRLF_ON_READ__": "True" if crlf else "False",
        "__SEARCH_HITS_JSON__": repr(json.dumps(GOLDEN_DATA["search"]["hits"])),
        "__FILE_TEMPLATE_JSON__": repr(json.dumps(file_template)),
    }.items():
        binary = binary.replace(key, value)
    binary_bytes = binary.encode("utf-8")
    (root / binary_name).write_bytes(binary_bytes)
    (root / binary_name).chmod(0o755)
    (root / "README.md").write_text("fake readme\n", encoding="utf-8")
    (root / "LICENSE").write_text("fake license\n", encoding="utf-8")
    (root / "THIRD-PARTY.md").write_text("fake notices\n", encoding="utf-8")
    (root / "api-v1.md").write_text("fake api\n", encoding="utf-8")
    (root / "compatibility.md").write_text("fake compat\n", encoding="utf-8")
    (root / "web" / "index.html").write_text(
        '<!doctype html><script src="assets/app.js"></script>\n', encoding="utf-8"
    )
    (root / "web" / "build-info.json").write_text(
        json.dumps({"commit": build_sha, "dirty": "false"}, indent=2) + "\n",
        encoding="utf-8",
    )
    identity = {
        "schema_version": 1,
        "kind": "openxref-release-identity",
        "version": version,
        "platform": platform,
        "build_sha": build_sha,
        "build_version": "0.1.0",
        "index_format": index_format,
        "binary": binary_name,
        "binary_sha256": sha256_bytes(binary_bytes),
        "dirty": False,
    }
    (root / "RELEASE-INFO.json").write_text(
        json.dumps(identity, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    files = []
    for path in sorted(root.rglob("*")):
        if path.is_file():
            files.append(path.relative_to(root).as_posix())
    sums = []
    for rel in files:
        sums.append(f"{sha256_bytes((root / rel).read_bytes())}  {rel}")
    (root / "SHA256SUMS").write_text("\n".join(sums) + "\n", encoding="utf-8")
    tarball = dist / f"{root_name}.tar.gz"
    with tarfile.open(tarball, "w:gz") as tar:
        tar.add(root, arcname=root_name)
    return tarball


def parse_report(stdout: str) -> dict[str, str]:
    report: dict[str, str] = {}
    for line in stdout.splitlines():
        key, sep, value = line.partition(": ")
        if sep:
            report[key] = value
    return report


class UpgradeRollbackTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.dist = self.root / "dist"
        self.dist.mkdir()
        self.marker = self.root / "executed.marker"

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def make(
        self,
        name: str,
        *,
        fmt: int,
        sha: str,
        extractor: int = 43,
        platform: str = "linux",
        mutate: bool = False,
        accept_any: bool = False,
        sidecars: bool = False,
        sidecar_mode: str | None = None,
        tamper: str = "none",
        crlf: bool = False,
    ) -> Path:
        return make_bundle(
            self.dist,
            version=f"v0.1.0-{name}",
            platform=platform,
            build_sha=sha,
            index_format=fmt,
            extractor=extractor,
            mutate=mutate,
            accept_any=accept_any,
            sidecars=sidecars,
            sidecar_mode=sidecar_mode,
            tamper=tamper,
            crlf=crlf,
        )

    def run_gate(
        self, old: Path, new: Path, *extra: str
    ) -> subprocess.CompletedProcess[str]:
        env = os.environ.copy()
        env["PYTHON"] = sys.executable
        env["OPENXREF_FAKE_EXEC_MARKER"] = str(self.marker)
        return subprocess.run(
            ["bash", str(WRAPPER), *extra, str(old), str(new)],
            capture_output=True,
            text=True,
            timeout=90,
            env=env,
        )

    def test_dry_run_reports_both_modes_without_executing_binaries(self) -> None:
        old22 = self.make("old22", fmt=22, sha="a" * 40, extractor=43)
        new22 = self.make("new22", fmt=22, sha="b" * 40, extractor=44)
        ok = self.run_gate(old22, new22, "--dry-run")
        self.assertEqual(ok.returncode, 0, ok.stderr)
        report = parse_report(ok.stdout)
        self.assertEqual(report["mode"], "same-format-read")
        self.assertEqual(report["dry_run"], "true")
        self.assertEqual(report["old_archive_sha256"], sha256_bytes(old22.read_bytes()))
        self.assertEqual(report["new_archive_sha256"], sha256_bytes(new22.read_bytes()))
        self.assertEqual(report["old_build_sha"], "a" * 40)
        self.assertEqual(report["new_build_sha"], "b" * 40)
        self.assertEqual(report["old_index_format"], "22")
        self.assertEqual(report["new_index_format"], "22")
        self.assertEqual(report["old_extractor_version"], "not-executed (dry-run)")
        self.assertEqual(report["new_extractor_version"], "not-executed (dry-run)")
        self.assertEqual(
            report["golden_sha256"], sha256_bytes(GOLDEN.read_bytes())
        )
        self.assertEqual(report["sqlite_sidecars"], "not-executed (dry-run)")
        self.assertEqual(
            report["checks"], "archive-verify, bundle-identity, golden-versions"
        )
        self.assertTrue(report["host_platform"].startswith("linux/"))
        self.assertIn("upgrade rollback smoke ok (dry-run)", ok.stdout)
        self.assertFalse(self.marker.exists())

        old21 = self.make("old21", fmt=21, sha="c" * 40, extractor=43)
        unsupported = self.run_gate(old21, new22, "--dry-run")
        self.assertEqual(unsupported.returncode, 0, unsupported.stderr)
        report = parse_report(unsupported.stdout)
        self.assertEqual(report["mode"], "unsupported-format-reject")
        self.assertEqual(report["old_index_format"], "21")
        self.assertEqual(report["new_index_format"], "22")
        self.assertFalse(self.marker.exists())

    def test_supported_same_format_new_reads_then_rollback_opens_original(self) -> None:
        old = self.make("old", fmt=22, sha="a" * 40, extractor=43)
        # Real SQLite read-only WAL opens may create these sidecars; the gate
        # must ignore only those transient files and still hash the payload.
        new = self.make(
            "new", fmt=22, sha="b" * 40, extractor=43, sidecars=True
        )
        result = self.run_gate(old, new)
        self.assertEqual(result.returncode, 0, result.stderr)
        report = parse_report(result.stdout)
        self.assertEqual(report["mode"], "same-format-read")
        self.assertEqual(report["dry_run"], "false")
        self.assertEqual(report["old_index_format"], "22")
        self.assertEqual(report["new_index_format"], "22")
        self.assertEqual(report["old_extractor_version"], "43")
        self.assertEqual(report["new_extractor_version"], "43")
        self.assertEqual(report["old_generation"], f"gen-{'a' * 7}-43")
        self.assertIn("content-golden", report["checks"])
        self.assertIn("sidecars-validated", report["checks"])
        self.assertIn("new-read", report["checks"])
        self.assertIn("old-index-unchanged", report["checks"])
        self.assertIn("rollback-old-read", report["checks"])
        self.assertIn("rollback-index-unchanged", report["checks"])
        self.assertIn("index.sqlite-wal=0", report["sqlite_sidecars"])
        self.assertIn("index.sqlite-shm=7", report["sqlite_sidecars"])
        self.assertIn("upgrade rollback smoke ok", result.stdout)
        self.assertTrue(self.marker.exists())

    def test_unsupported_format_rejects_and_preserves_old_index_then_rollback(self) -> None:
        old = self.make("old", fmt=21, sha="a" * 40, extractor=43)
        new = self.make("new", fmt=22, sha="b" * 40, extractor=43)
        result = self.run_gate(old, new)
        self.assertEqual(result.returncode, 0, result.stderr)
        report = parse_report(result.stdout)
        self.assertEqual(report["mode"], "unsupported-format-reject")
        self.assertEqual(report["old_index_format"], "21")
        self.assertEqual(report["new_index_format"], "22")
        self.assertEqual(report["old_extractor_version"], "43")
        self.assertEqual(report["new_extractor_version"], "43")
        self.assertEqual(report["old_generation"], f"gen-{'a' * 7}-43")
        self.assertIn("content-golden", report["checks"])
        self.assertIn("sidecars-validated", report["checks"])
        self.assertIn("new-format-rejected", report["checks"])
        self.assertIn("old-index-unchanged", report["checks"])
        self.assertIn("rollback-old-read", report["checks"])
        self.assertIn("rollback-index-unchanged", report["checks"])
        self.assertIn("upgrade rollback smoke ok", result.stdout)
        self.assertTrue(self.marker.exists())

    def test_same_format_read_detects_tampering_of_retained_generation(self) -> None:
        old = self.make("old", fmt=22, sha="a" * 40)
        new = self.make("new", fmt=22, sha="b" * 40, mutate=True)
        result = self.run_gate(old, new)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("retained index tree changed", result.stderr)
        self.assertIn("MUTATED_BY_NEW_READ", result.stderr)

    def test_unsupported_format_requires_explicit_cli_rejection(self) -> None:
        old = self.make("old", fmt=21, sha="a" * 40)
        new = self.make("new", fmt=22, sha="b" * 40, accept_any=True)
        result = self.run_gate(old, new)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unexpectedly accepted an unsupported-format index", result.stderr)

    def test_pair_and_archive_validation_fails_closed(self) -> None:
        old = self.make("old", fmt=22, sha="a" * 40)
        same_sha = self.make("new", fmt=22, sha="a" * 40)
        result = self.run_gate(old, same_sha, "--dry-run")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("distinct build_sha", result.stderr)

        other_platform = self.make(
            "mac", fmt=22, sha="c" * 40, platform="macos"
        )
        result = self.run_gate(old, other_platform, "--dry-run")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("different platforms", result.stderr)

        identical = self.run_gate(old, old, "--dry-run")
        self.assertNotEqual(identical.returncode, 0)
        self.assertIn("distinct release bundles", identical.stderr)

        plain = self.root / "plain.tar.gz"
        plain.write_bytes(b"not a release archive")
        result = self.run_gate(old, plain, "--dry-run")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("verify-archive.sh rejected", result.stderr)

        # A byte-level archive tamper must be caught before any extraction use.
        tampered = self.root / "tampered.tar.gz"
        tampered.write_bytes(old.read_bytes() + b"x")
        new = self.make("new2", fmt=22, sha="d" * 40)
        result = self.run_gate(tampered, new, "--dry-run")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("verify-archive.sh rejected", result.stderr)

    def test_golden_fixture_versions_and_content_are_explicit(self) -> None:
        self.assertEqual(GOLDEN_DATA["schema_version"], 1)
        self.assertEqual(
            GOLDEN_DATA["kind"], "openxref-upgrade-rollback-golden"
        )
        self.assertEqual(
            GOLDEN_DATA["versions"]["old_format_21"],
            {"index_format": 21, "extractor_version": 43},
        )
        self.assertEqual(
            GOLDEN_DATA["versions"]["old_format_22"],
            {"index_format": 22, "extractor_version": 43},
        )
        self.assertEqual(
            GOLDEN_DATA["versions"]["new_format_22"],
            {"index_format": 22, "extractor_version": 43},
        )
        self.assertEqual(GOLDEN_DATA["fixture"]["path"], "a.c")
        self.assertIn("return f()", GOLDEN_DATA["fixture"]["content"])
        self.assertEqual(len(GOLDEN_DATA["search"]["hits"]), 2)
        self.assertEqual(
            GOLDEN_DATA["file"]["lines"][0], "int f(void) { return 0; }"
        )
        self.assertEqual(GOLDEN_DATA["file"]["total_lines"], 3)

    def test_extractor_mismatch_against_golden_fails_closed(self) -> None:
        old = self.make("old", fmt=21, sha="a" * 40, extractor=42)
        new = self.make("new", fmt=22, sha="b" * 40, extractor=43)
        result = self.run_gate(old, new)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(
            "old index manifest extractor_version 42", result.stderr
        )
        self.assertIn("golden expected 43", result.stderr)

    def test_wrong_file_content_http_200_fails_with_specific_diff(self) -> None:
        old = self.make("old", fmt=22, sha="a" * 40)
        new = self.make(
            "new", fmt=22, sha="b" * 40, tamper="file_return_999"
        )
        result = self.run_gate(old, new)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("upgrade-rollback gate FAILED", result.stderr)
        self.assertIn("file 'a.c' field lines[0] mismatch", result.stderr)
        self.assertIn("int f(void) { return 0; }", result.stderr)
        self.assertIn("int f(void) { return 999; }", result.stderr)
        self.assertIn("expected", result.stderr)
        self.assertIn("got", result.stderr)

    def test_rollback_wrong_file_content_fails_with_specific_diff(self) -> None:
        old = self.make(
            "old", fmt=22, sha="a" * 40, tamper="file_return_999"
        )
        new = self.make("new", fmt=22, sha="b" * 40)
        result = self.run_gate(old, new)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("old package rollback", result.stderr)
        self.assertIn("file 'a.c' field lines[0] mismatch", result.stderr)
        self.assertIn("expected 'int f(void) { return 0; }'", result.stderr)
        self.assertIn("got 'int f(void) { return 999; }'", result.stderr)

    def test_wrong_search_content_fails_with_specific_diff(self) -> None:
        old = self.make("old", fmt=22, sha="a" * 40)
        new = self.make("new", fmt=22, sha="b" * 40, tamper="search_text")
        result = self.run_gate(old, new)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("search hit[0] field text mismatch", result.stderr)
        self.assertIn("path 'a.c' line 0", result.stderr)
        self.assertIn("expected 'int f(void) { return 0; }'", result.stderr)
        self.assertIn("got 'int f(void) { return 999; }'", result.stderr)

    def test_missing_snapshot_id_fails_closed(self) -> None:
        old = self.make("old", fmt=22, sha="a" * 40)
        new = self.make(
            "new", fmt=22, sha="b" * 40, tamper="omit_file_snapshot_id"
        )
        result = self.run_gate(old, new)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("file 'a.c' snapshot_id mismatch", result.stderr)
        self.assertIn("expected 'gen-", result.stderr)
        self.assertIn("got None", result.stderr)

    def test_crlf_content_is_normalized_before_comparison(self) -> None:
        old = self.make("old", fmt=22, sha="a" * 40)
        new = self.make("new", fmt=22, sha="b" * 40, crlf=True)
        result = self.run_gate(old, new)
        self.assertEqual(result.returncode, 0, result.stderr)
        report = parse_report(result.stdout)
        self.assertIn("content-golden", report["checks"])
        self.assertIn("upgrade rollback smoke ok", result.stdout)

    def test_nonzero_wal_sidecar_fails_closed(self) -> None:
        old = self.make("old", fmt=22, sha="a" * 40)
        new = self.make(
            "new", fmt=22, sha="b" * 40, sidecar_mode="nonzero_wal"
        )
        result = self.run_gate(old, new)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("SQLite WAL", result.stderr)
        self.assertIn("must be 0 bytes or absent", result.stderr)
        self.assertIn("got 9 bytes", result.stderr)

    def test_stray_sidecar_path_fails_closed(self) -> None:
        old = self.make("old", fmt=22, sha="a" * 40)
        new = self.make(
            "new", fmt=22, sha="b" * 40, sidecar_mode="stray"
        )
        result = self.run_gate(old, new)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unexpected SQLite sidecar path", result.stderr)

    def test_reader_lease_metadata_is_not_treated_as_retained_payload(self) -> None:
        old = self.make("old", fmt=22, sha="a" * 40)
        new = self.make(
            "new", fmt=22, sha="b" * 40, sidecar_mode="lease"
        )
        result = self.run_gate(old, new)
        self.assertEqual(result.returncode, 0, result.stderr)
        report = parse_report(result.stdout)
        self.assertIn("new-read", report["checks"])
        self.assertIn("old-index-unchanged", report["checks"])
        self.assertIn("rollback-index-unchanged", report["checks"])
        self.assertIn("upgrade rollback smoke ok", result.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)
