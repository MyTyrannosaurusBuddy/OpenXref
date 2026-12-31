#!/usr/bin/env python3
"""Hermetic positive/negative tests for deploy/release/install-smoke.{sh,py}.

Each fixture is a tiny extracted release root with a fake packaged binary
implementing --version/build-info/index/search/xref/serve and the golden JSON
responses.  No Rust build or network is required.  The same tests run on POSIX
and Windows Git Bash (the fake shebang script is executed through bash on
Windows).
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import socket
import subprocess
import sys
import tarfile
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent
WRAPPER = ROOT / "install-smoke.sh"
VERIFY_ARCHIVE = ROOT / "verify-archive.sh"
GOLDEN = ROOT / "install-smoke.golden.json"
GOLDEN_DATA = json.loads(GOLDEN.read_text(encoding="utf-8"))
EXPECTED_COMMIT = "a" * 40
INDEX_FORMAT = 22
VERSION = "0.1.0"

FAKE_BINARY_TEMPLATE = r'''#!/usr/bin/env python3
import json
import posixpath
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

VERSION = "0.1.0"
BUILD_SHA = "__BUILD_SHA__"
INDEX_FORMAT = __INDEX_FORMAT__
MODE = "__MODE__"
LOG_PATH = __LOG_PATH_REPR__
GOLDEN = json.loads(__GOLDEN_JSON_REPR__)
GEN = "gen-smoke-fixture"


def log(message):
    try:
        with open(LOG_PATH, "a", encoding="utf-8") as handle:
            handle.write(message + "\n")
    except OSError:
        pass


def mode(*names):
    return MODE in names


def parse_opt(args, name, default=None):
    if name in args:
        i = args.index(name)
        if i + 1 < len(args):
            return args[i + 1]
    return default


def load_index(index_dir):
    index = Path(index_dir)
    gen = (index / "CURRENT").read_text(encoding="utf-8").strip()
    manifest = json.loads(
        (index / "generations" / gen / "manifest.json").read_text(encoding="utf-8")
    )
    return gen, manifest


def normalized_source_revision():
    source = json.loads(json.dumps(GOLDEN["source_revision"]))
    if mode("wrong_source_revision"):
        source["commit"] = "1" * 40
        source["observed_head"] = "1" * 40
    return source


def report_gen(gen):
    return "gen-imposter" if mode("imposter_snapshot") else gen


def http_commit():
    return ("b" * 40) if mode("http_wrong_build") else BUILD_SHA


def cmd_build_info():
    commit = ("c" * 40) if mode("wrong_build_info") else BUILD_SHA
    print(f"version: {VERSION}")
    print(f"commit: {commit}")
    print("dirty: false")
    print(f"index_format: {INDEX_FORMAT}")


def cmd_index(args):
    out = Path(parse_opt(args, "-o") or ".xref")
    gen = GEN
    gen_dir = out / "generations" / gen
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
        "extractor_version": 43,
        "source_revision": normalized_source_revision(),
        "files": GOLDEN["index"]["files"],
        "symbols": GOLDEN["index"]["symbols"],
        "refs": GOLDEN["index"]["refs"],
    }
    (gen_dir / "manifest.json").write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
    )
    (gen_dir / "index.sqlite").write_text("fake sqlite\n", encoding="utf-8")
    (out / "CURRENT").write_text(gen, encoding="utf-8")
    print(json.dumps({"snapshot_id": gen}))
    log("index")


def search_payload(gen, http=False):
    hits = json.loads(json.dumps(GOLDEN["search"]["hits"]))
    if mode("search_empty") or (http and mode("other_fixture_http")):
        hits = []
    elif mode("search_wrong") or (http and mode("http_search_wrong")):
        hits[0]["text"] = hits[0]["text"].replace("return 0", "return 999")
    snapshot = report_gen(gen) if http else gen
    return {
        "snapshot_id": snapshot,
        "hits": hits,
        "complete": True,
        "truncated": False,
        "candidate_files": GOLDEN["search"]["candidate_files"],
        "scanned_files": GOLDEN["search"]["scanned_files"],
    }


def file_payload(gen):
    body = json.loads(json.dumps(GOLDEN["file"]["expected"]))
    body["snapshot_id"] = report_gen(gen)
    if mode("other_fixture_http"):
        body["lines"][0] = body["lines"][0].replace("return 0", "return 999")
    return body


def xref_payload(gen, path, line, character, http=False):
    snapshot = report_gen(gen) if http else gen
    for point in GOLDEN["xref"]["points"]:
        if (
            point["path"] == path
            and int(point["line"]) == line
            and int(point["character"]) == character
        ):
            expected = json.loads(json.dumps(point["expected"]))
            target = expected["targets"][0]
            definition = target["definition"]
            location = target["location"]
            return {
                "snapshot_id": snapshot,
                "status": expected["status"],
                "via_reference": expected["via_reference"],
                "candidate_count": expected["candidate_count"],
                "candidate_count_raw": expected["candidate_count"],
                "candidates_truncated": False,
                "primary_symbol_id": 1,
                "refs_endpoint": "/api/v1/refs",
                "refs_for": 1,
                "targets": [
                    {
                        "confidence": "heuristic",
                        "confidence_scope": "current",
                        "definition": definition,
                        "definitions": [definition],
                        "kind": target["kind"],
                        "location": location,
                        "locations": [definition],
                        "name": target["name"],
                        "origins": target["origins"],
                        "rank": 0,
                        "raw_symbol": "c|src/a.c||function|xref_smoke_alpha#(void)",
                        "role": target["role"],
                        "scheme": target["scheme"],
                        "symbol_id": 1,
                        "via": target["via"],
                    }
                ],
            }
    return {
        "snapshot_id": snapshot,
        "status": "unresolved",
        "via_reference": False,
        "candidate_count": None,
        "candidate_count_raw": None,
        "candidates_truncated": False,
        "primary_symbol_id": None,
        "refs_endpoint": "/api/v1/refs",
        "refs_for": None,
        "targets": [],
    }


def cmd_search(args):
    index = parse_opt(args, "-i") or ".xref"
    pin = parse_opt(args, "--snapshot")
    if "--json" in args and (pin is None or not pin.strip()):
        print("Error: --json requires a non-empty --snapshot <generation>", file=sys.stderr)
        raise SystemExit(1)
    gen, _ = load_index(index)
    if pin is not None and pin != gen and not mode("wrong_pin_accept_cli"):
        print(f"Error: snapshot mismatch: expected {pin}, loaded {gen}", file=sys.stderr)
        raise SystemExit(1)
    print(json.dumps(search_payload(gen)))
    log("search")


def cmd_xref(args):
    path = args[1]
    index = parse_opt(args, "-i") or ".xref"
    gen, _ = load_index(index)
    pin = parse_opt(args, "--snapshot")
    if pin is None:
        print("Error: --snapshot is required with --json", file=sys.stderr)
        raise SystemExit(1)
    if pin != gen and not mode("wrong_pin_accept_cli"):
        print(f"Error: snapshot mismatch: expected {pin}, loaded {gen}", file=sys.stderr)
        raise SystemExit(1)
    line = int(parse_opt(args, "--line-0") or "0")
    character = int(parse_opt(args, "--character-utf16") or "0")
    print(json.dumps(xref_payload(gen, path, line, character)))
    log("xref")


def cmd_serve(args):
    index = parse_opt(args, "-i") or ".xref"
    static_dir = Path(parse_opt(args, "--static-dir") or "web")
    port = int(parse_opt(args, "--port") or "0")
    gen, _ = load_index(index)
    log("serve")
    if mode("child_exit_early"):
        print("fake serve: simulated early exit", file=sys.stderr)
        raise SystemExit(3)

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

        def send_bytes(self, data, status=200, content_type="application/octet-stream"):
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            parsed = urlparse(self.path)
            path = parsed.path
            query = parse_qs(parsed.query, keep_blank_values=True)
            pin = query.get("snapshot_id", [None])[0]
            if (
                path in ("/api/v1/search", "/api/v1/file", "/api/v1/xref")
                and pin is not None
                and pin != gen
                and not mode("wrong_pin_http_accept")
            ):
                self.send_json(
                    {
                        "code": "snapshot_mismatch",
                        "error": f"snapshot {pin} is not the loaded snapshot {gen}",
                        "retryable": False,
                    },
                    409,
                )
                return
            if path == "/api/v1/health":
                report = report_gen(gen)
                self.send_json(
                    {
                        "status": "ok",
                        "liveness": "ok",
                        "readiness": "loaded_snapshot",
                        "ready": True,
                        "failed_checks": [],
                        "overloaded": False,
                        "snapshot_id": report,
                        "loaded_generation": report,
                        "workers": 4,
                        "active_jobs": 0,
                        "available_workers": 4,
                        "queue_timeout_ms": 10000,
                        "admission": {},
                        "build": {
                            "version": VERSION,
                            "commit": http_commit(),
                            "dirty": "false",
                            "index_format": INDEX_FORMAT,
                        },
                    }
                )
            elif path == "/api/v1/capabilities":
                self.send_json(
                    {
                        "api_version": "v1",
                        "snapshot_id": report_gen(gen),
                        "index_format": INDEX_FORMAT,
                        "build": {
                            "version": VERSION,
                            "commit": http_commit(),
                            "dirty": "false",
                        },
                        "endpoints": [
                            "/api/v1/health",
                            "/api/v1/workspace",
                            "/api/v1/capabilities",
                            "/api/v1/stats",
                            "/api/v1/search",
                            "/api/v1/file",
                            "/api/v1/xref",
                        ],
                        "features": {"full_text": True},
                    }
                )
            elif path == "/api/v1/stats":
                report = report_gen(gen)
                body = {
                    "snapshot_id": report,
                    "generation": report,
                    "build": {
                        "version": VERSION,
                        "commit": http_commit(),
                        "dirty": "false",
                        "index_format": INDEX_FORMAT,
                    },
                }
                body.update(GOLDEN["stats"])
                self.send_json(body)
            elif path == "/api/v1/workspace":
                report = report_gen(gen)
                self.send_json(
                    {
                        "snapshot_id": report,
                        "generation": report,
                        "repositories": [],
                        "selection": None,
                        "source_revision": normalized_source_revision(),
                        "runtime_build": {
                            "version": VERSION,
                            "commit": http_commit(),
                            "dirty": "false",
                            "index_format": INDEX_FORMAT,
                        },
                    }
                )
            elif path == "/api/v1/search":
                self.send_json(search_payload(gen, http=True))
            elif path == "/api/v1/file":
                self.send_json(file_payload(gen))
            elif path == "/api/v1/xref":
                req_path = query.get("path", [""])[0]
                line = int(query.get("line", ["0"])[0])
                character = int(query.get("character", ["0"])[0])
                self.send_json(xref_payload(gen, req_path, line, character, http=True))
            elif path == "/":
                self.send_bytes(
                    (static_dir / "index.html").read_bytes(), content_type="text/html"
                )
            else:
                rel = posixpath.normpath(path.lstrip("/"))
                if rel in ("", ".") or rel.startswith("../"):
                    self.send_json({"error": "not found"}, 404)
                    return
                candidate = (static_dir / rel).resolve()
                try:
                    candidate.relative_to(static_dir.resolve())
                except ValueError:
                    self.send_json({"error": "not found"}, 404)
                    return
                if not candidate.is_file():
                    self.send_json({"error": "not found"}, 404)
                    return
                data = candidate.read_bytes()
                if mode("tamper_asset") and "/assets/" in path:
                    data = data + b"/* tampered */"
                content_type = (
                    "text/javascript"
                    if rel.endswith(".js")
                    else ("text/css" if rel.endswith(".css") else "application/octet-stream")
                )
                self.send_bytes(data, content_type=content_type)

    try:
        server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    except OSError as exc:
        print(f"fake serve: cannot bind port {port}: {exc}", file=sys.stderr)
        raise SystemExit(1)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


def main():
    args = sys.argv[1:]
    if not args:
        raise SystemExit("missing subcommand")
    cmd = args[0]
    if cmd == "--version":
        print(f"xref {VERSION}")
    elif cmd == "build-info":
        cmd_build_info()
    elif cmd == "index":
        cmd_index(args)
    elif cmd == "search":
        cmd_search(args)
    elif cmd == "xref":
        cmd_xref(args)
    elif cmd == "serve":
        cmd_serve(args)
    else:
        raise SystemExit(f"unexpected fake command: {cmd}")


if __name__ == "__main__":
    main()
'''


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def py_for_subprocess() -> str:
    if os.name == "nt":
        return Path(sys.executable).as_posix()
    return sys.executable


class InstallSmokeTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.dist = self.root / "dist"
        self.dist.mkdir()
        self.counter = 0

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def make_root(
        self,
        name: str,
        *,
        mode: str = "normal",
        build_sha: str = EXPECTED_COMMIT,
        index_format: int = INDEX_FORMAT,
        version_label: str = "v0.1.0-smoke",
        platform: str = "linux",
    ) -> Path:
        self.counter += 1
        root = self.dist / f"openxref-{version_label}-{platform}-{self.counter}-{name}"
        root.mkdir(parents=True)
        (root / "web" / "assets").mkdir(parents=True)
        (root / "web" / "index.html").write_text(
            '<!doctype html><html><head>'
            '<script type="module" src="/assets/app-123.js"></script>'
            "</head><body>smoke</body></html>\n",
            encoding="utf-8",
        )
        (root / "web" / "assets" / "app-123.js").write_text(
            'console.log("openxref smoke fixture");\n', encoding="utf-8"
        )
        (root / "web" / "build-info.json").write_text(
            json.dumps(
                {"commit": build_sha, "short": build_sha[:12], "dirty": "false"},
                indent=2,
            )
            + "\n",
            encoding="utf-8",
        )
        (root / "README.md").write_text("fake readme\n", encoding="utf-8")
        (root / "LICENSE").write_text("fake license\n", encoding="utf-8")
        (root / "THIRD-PARTY.md").write_text("fake notices\n", encoding="utf-8")
        (root / "api-v1.md").write_text("fake api\n", encoding="utf-8")
        (root / "compatibility.md").write_text("fake compat\n", encoding="utf-8")
        log_path = self.root / f"fake-log-{self.counter}.txt"
        binary = FAKE_BINARY_TEMPLATE
        for placeholder, value in {
            "__BUILD_SHA__": build_sha,
            "__INDEX_FORMAT__": str(index_format),
            "__MODE__": mode,
            "__LOG_PATH_REPR__": repr(str(log_path)),
            "__GOLDEN_JSON_REPR__": repr(json.dumps(GOLDEN_DATA)),
        }.items():
            binary = binary.replace(placeholder, value)
        binary_bytes = binary.encode("utf-8")
        (root / "xref").write_bytes(binary_bytes)
        (root / "xref").chmod(0o755)
        identity = {
            "schema_version": 1,
            "kind": "openxref-release-identity",
            "version": version_label,
            "platform": platform,
            "build_sha": build_sha,
            "build_version": VERSION,
            "index_format": index_format,
            "binary": "xref",
            "binary_sha256": sha256_bytes(binary_bytes),
            "dirty": False,
        }
        (root / "RELEASE-INFO.json").write_text(
            json.dumps(identity, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        self.last_log = log_path
        return root

    def root_state(self, root: Path) -> dict[str, str]:
        return {
            path.relative_to(root).as_posix(): sha256_bytes(path.read_bytes())
            for path in sorted(root.rglob("*"))
            if path.is_file()
        }

    def run_smoke(
        self,
        root: Path,
        *,
        port: str = "0",
        expected_commit: str = EXPECTED_COMMIT,
        timeout: float = 90.0,
    ) -> tuple[subprocess.CompletedProcess[str], float]:
        env = os.environ.copy()
        env["PYTHON"] = py_for_subprocess()
        before = self.root_state(root)
        started = time.monotonic()
        completed = subprocess.run(
            ["bash", str(WRAPPER), str(root), port, expected_commit],
            cwd=str(self.root),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            env=env,
        )
        elapsed = time.monotonic() - started
        self.assertEqual(before, self.root_state(root), "install smoke modified the extracted root")
        return completed, elapsed

    def assert_fails_with(
        self, completed: subprocess.CompletedProcess[str], *needles: str
    ) -> None:
        self.assertNotEqual(completed.returncode, 0, completed.stdout)
        for needle in needles:
            self.assertIn(needle, completed.stderr, completed.stderr)

    def free_port(self) -> int:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
            sock.bind(("127.0.0.1", 0))
            return int(sock.getsockname()[1])

    def assert_port_closed(self, port: int) -> None:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
            sock.settimeout(0.5)
            with self.assertRaises(OSError):
                sock.connect(("127.0.0.1", port))

    def test_valid_bundle_passes_and_runs_real_cli_http_web_checks(self) -> None:
        root = self.make_root("valid")
        completed, elapsed = self.run_smoke(root)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertLess(elapsed, 60)
        self.assertIn("xref 0.1.0", completed.stdout)
        self.assertIn(f"build_sha={EXPECTED_COMMIT}", completed.stdout)
        self.assertIn("install smoke static assets verified: assets/app-123.js", completed.stdout)
        self.assertTrue(completed.stdout.rstrip().endswith(f"install smoke ok: {root.resolve()}"))
        log = self.last_log.read_text(encoding="utf-8").splitlines()
        for command in ("index", "search", "xref", "serve"):
            self.assertIn(command, log)

    def test_archive_gate_and_missing_or_wrong_archive_negative_controls(self) -> None:
        root = self.make_root("archive")
        env = os.environ.copy()
        env["PYTHON"] = py_for_subprocess()

        missing = self.dist / "missing.tar.gz"
        result = subprocess.run(
            ["bash", str(VERIFY_ARCHIVE), str(missing), str(self.root / "out")],
            capture_output=True,
            text=True,
            timeout=60,
            env=env,
        )
        self.assertNotEqual(result.returncode, 0)

        # Build a canonical archive that verify-archive.sh accepts.
        archive_root = self.dist / "openxref-v0.1.0-smoke-linux"
        shutil.copytree(root, archive_root)
        files = []
        for path in sorted(archive_root.rglob("*")):
            if path.is_file():
                rel = path.relative_to(archive_root).as_posix()
                files.append(f"{sha256_bytes(path.read_bytes())}  {rel}")
        (archive_root / "SHA256SUMS").write_text("\n".join(files) + "\n", encoding="utf-8")
        tarball = self.dist / "openxref-v0.1.0-smoke-linux.tar.gz"
        with tarfile.open(tarball, "w:gz") as tar:
            tar.add(archive_root, arcname=archive_root.name)
        extracted = subprocess.run(
            ["bash", str(VERIFY_ARCHIVE), str(tarball), str(self.root / "extract")],
            capture_output=True,
            text=True,
            timeout=60,
            env=env,
        )
        self.assertEqual(extracted.returncode, 0, extracted.stderr)
        extracted_text = extracted.stdout.strip().splitlines()[-1]
        if os.name == "nt":
            converted = subprocess.run(
                ["bash", "-c", 'cygpath -w "$1"', "_", extracted_text],
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(converted.returncode, 0, converted.stderr)
            extracted_root = Path(converted.stdout.strip())
        else:
            extracted_root = Path(extracted_text)
        self.assertTrue(extracted_root.is_dir(), extracted_root)
        completed, _ = self.run_smoke(extracted_root)
        self.assertEqual(completed.returncode, 0, completed.stderr)

        tampered = self.dist / "tampered.tar.gz"
        tampered.write_bytes(tarball.read_bytes() + b"x")
        result = subprocess.run(
            ["bash", str(VERIFY_ARCHIVE), str(tampered), str(self.root / "out2")],
            capture_output=True,
            text=True,
            timeout=60,
            env=env,
        )
        self.assertNotEqual(result.returncode, 0)

    def test_wrong_expected_build_sha_rejected(self) -> None:
        root = self.make_root("wrong-sha")
        completed, elapsed = self.run_smoke(root, expected_commit="b" * 40)
        self.assertLess(elapsed, 15)
        self.assert_fails_with(completed, "expected build SHA", "does not match RELEASE-INFO")

    def test_wrong_build_info_and_wrong_source_revision_rejected(self) -> None:
        root = self.make_root("wrong-build-info", mode="wrong_build_info")
        completed, _ = self.run_smoke(root)
        self.assert_fails_with(completed, "build-info.commit")

        root = self.make_root("wrong-source", mode="wrong_source_revision")
        completed, _ = self.run_smoke(root)
        self.assert_fails_with(completed, "index.manifest.source_revision.commit")

    def test_same_sha_other_snapshot_http_200_rejected(self) -> None:
        root = self.make_root("imposter-snapshot", mode="imposter_snapshot")
        completed, elapsed = self.run_smoke(root)
        self.assertLess(elapsed, 30)
        self.assert_fails_with(completed, "health.snapshot_id")

    def test_same_sha_other_fixture_http_200_rejected(self) -> None:
        root = self.make_root("other-fixture-http", mode="other_fixture_http")
        completed, elapsed = self.run_smoke(root)
        self.assertLess(elapsed, 30)
        self.assert_fails_with(completed, "HTTP search.hits")

    def test_http_wrong_build_sha_rejected(self) -> None:
        root = self.make_root("http-wrong-build", mode="http_wrong_build")
        completed, _ = self.run_smoke(root)
        self.assert_fails_with(completed, "health.build.commit")

    def test_empty_or_wrong_cli_search_rejected(self) -> None:
        root = self.make_root("search-empty", mode="search_empty")
        completed, _ = self.run_smoke(root)
        self.assert_fails_with(completed, "CLI search.hits")

        root = self.make_root("search-wrong", mode="search_wrong")
        completed, _ = self.run_smoke(root)
        self.assert_fails_with(completed, "CLI search.hits[0].text")

    def test_tampered_static_asset_rejected(self) -> None:
        root = self.make_root("tamper-asset", mode="tamper_asset")
        port = self.free_port()
        completed, _ = self.run_smoke(root, port=str(port))
        self.assert_fails_with(completed, "static asset 'assets/app-123.js'", "SHA-256 mismatch")
        self.assert_port_closed(port)

    def test_missing_required_app_script_or_stylesheet_rejected_and_restore_passes(self) -> None:
        root = self.make_root("missing-entry")
        assets = root / "web" / "assets"
        (assets / "app-123.css").write_text("body { color: black; }\n", encoding="utf-8")
        (root / "web" / "index.html").write_text(
            '<!doctype html><html><head>'
            '<script type="module" src="/assets/app-123.js"></script>'
            '<link rel="stylesheet" href="/assets/app-123.css">'
            '<link rel="icon" href="/favicon-optional-missing.ico">'
            '</head><body><a href="/optional-missing-page">x</a>'
            '<script src="https://cdn.example.invalid/optional.js"></script>'
            "</body></html>\n",
            encoding="utf-8",
        )
        completed, _ = self.run_smoke(root)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn(
            "install smoke static assets verified: assets/app-123.js, assets/app-123.css",
            completed.stdout,
        )

        js = assets / "app-123.js"
        original_js = js.read_bytes()
        js.unlink()
        # Coherent SHA256SUMS/archive: verify-archive must accept the damaged
        # web bundle, while install smoke must reject the missing JS entry even
        # though the stylesheet and all other files remain present and valid.
        archive_root = self.dist / "openxref-v0.1.0-smoke-linux-damaged"
        shutil.copytree(root, archive_root)
        sums = []
        for path in sorted(archive_root.rglob("*")):
            if path.is_file():
                rel = path.relative_to(archive_root).as_posix()
                sums.append(f"{sha256_bytes(path.read_bytes())}  {rel}")
        (archive_root / "SHA256SUMS").write_text("\n".join(sums) + "\n", encoding="utf-8")
        tarball = self.dist / "openxref-v0.1.0-smoke-linux-damaged.tar.gz"
        with tarfile.open(tarball, "w:gz") as tar:
            tar.add(archive_root, arcname=archive_root.name)
        env = os.environ.copy()
        env["PYTHON"] = py_for_subprocess()
        extracted = subprocess.run(
            ["bash", str(VERIFY_ARCHIVE), str(tarball), str(self.root / "extract-damaged")],
            capture_output=True,
            text=True,
            timeout=60,
            env=env,
        )
        self.assertEqual(extracted.returncode, 0, extracted.stderr)
        extracted_text = extracted.stdout.strip().splitlines()[-1]
        if os.name == "nt":
            converted = subprocess.run(
                ["bash", "-c", 'cygpath -w "$1"', "_", extracted_text],
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(converted.returncode, 0, converted.stderr)
            extracted_root = Path(converted.stdout.strip())
        else:
            extracted_root = Path(extracted_text)
        completed, _ = self.run_smoke(extracted_root)
        self.assert_fails_with(
            completed,
            "required script asset 'assets/app-123.js'",
            "missing under web/",
        )
        self.assertNotIn("install smoke ok", completed.stdout)

        # Restoring the original script makes the same extracted bundle pass.
        restored_js = extracted_root / "web" / "assets" / "app-123.js"
        restored_js.write_bytes(original_js)
        completed, _ = self.run_smoke(extracted_root)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn(
            "install smoke static assets verified: assets/app-123.js, assets/app-123.css",
            completed.stdout,
        )

        # A required stylesheet referenced by HTML is equally mandatory.
        restored_css = extracted_root / "web" / "assets" / "app-123.css"
        original_css = restored_css.read_bytes()
        restored_css.unlink()
        completed, _ = self.run_smoke(extracted_root)
        self.assert_fails_with(
            completed,
            "required stylesheet asset 'assets/app-123.css'",
            "missing under web/",
        )
        restored_css.write_bytes(original_css)
        completed, _ = self.run_smoke(extracted_root)
        self.assertEqual(completed.returncode, 0, completed.stderr)

        # Non-executable script data blocks (JSON/plain/importmap/etc.) are
        # verified local resources but never count as the executable app entry;
        # Chromium would not run them, so install smoke must fail closed.
        html_path = extracted_root / "web" / "index.html"
        original_html = html_path.read_text(encoding="utf-8")
        for bad_type in (
            "application/json",
            "text/plain",
            "importmap",
            "speculationrules",
            "application/ld+json",
        ):
            html_path.write_text(
                original_html.replace('type="module"', f'type="{bad_type}"', 1),
                encoding="utf-8",
            )
            completed, _ = self.run_smoke(extracted_root)
            self.assert_fails_with(
                completed,
                "did not reference a verified executable local app script/module entry",
            )
            self.assertNotIn("install smoke ok", completed.stdout)
        # nomodule classic scripts are ignored by modern module-capable browsers.
        html_path.write_text(
            original_html.replace(
                '<script type="module" src="/assets/app-123.js"></script>',
                '<script nomodule src="/assets/app-123.js"></script>',
                1,
            ),
            encoding="utf-8",
        )
        completed, _ = self.run_smoke(extracted_root)
        self.assert_fails_with(
            completed,
            "did not reference a verified executable local app script/module entry",
        )
        # Classic JavaScript (no type attribute) is executable and accepted.
        html_path.write_text(
            original_html.replace(' type="module"', "", 1), encoding="utf-8"
        )
        completed, _ = self.run_smoke(extracted_root)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn(
            "install smoke static assets verified: assets/app-123.js, assets/app-123.css",
            completed.stdout,
        )
        # Restore the original module HTML and confirm positive control again.
        html_path.write_text(original_html, encoding="utf-8")
        completed, _ = self.run_smoke(extracted_root)
        self.assertEqual(completed.returncode, 0, completed.stderr)
        self.assertIn("install smoke ok", completed.stdout)

    def test_wrong_pin_accepted_by_http_or_cli_rejected(self) -> None:
        root = self.make_root("wrong-pin-http", mode="wrong_pin_http_accept")
        completed, _ = self.run_smoke(root)
        self.assert_fails_with(completed, "HTTP search wrong pin", "expected HTTP 409")

        root = self.make_root("wrong-pin-cli", mode="wrong_pin_accept_cli")
        completed, _ = self.run_smoke(root)
        self.assert_fails_with(completed, "CLI search wrong pin", "accepted a wrong snapshot pin")

    def test_occupied_port_rejected_bounded_without_attaching(self) -> None:
        root = self.make_root("port-occupied")
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen(1)
            port = listener.getsockname()[1]
            completed, elapsed = self.run_smoke(root, port=str(port))
        self.assertLess(elapsed, 15)
        self.assert_fails_with(completed, f"port {port} is already in use")
        log = self.last_log.read_text(encoding="utf-8").splitlines()
        self.assertNotIn("serve", log)

    def test_child_exits_early_rejected_bounded(self) -> None:
        root = self.make_root("child-exit", mode="child_exit_early")
        port = self.free_port()
        completed, elapsed = self.run_smoke(root, port=str(port))
        self.assertLess(elapsed, 15)
        self.assert_fails_with(completed, "serve exited early (code 3)", "simulated early exit")
        self.assert_port_closed(port)

    def test_missing_identity_or_web_bundle_rejected(self) -> None:
        root = self.make_root("missing-identity")
        (root / "RELEASE-INFO.json").unlink()
        completed, _ = self.run_smoke(root)
        self.assert_fails_with(completed, "missing RELEASE-INFO.json")

        root = self.make_root("missing-web")
        (root / "web" / "index.html").unlink()
        completed, _ = self.run_smoke(root)
        self.assert_fails_with(completed, "missing packaged web/index.html")


if __name__ == "__main__":
    unittest.main()
