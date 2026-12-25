#!/usr/bin/env python3
"""Same-corpus OpenGrok basic search comparison benchmark (#162).

Compares OpenXref and OpenGrok 1.15.1 on the same pinned seven-file public
Linux v6.12 kernel/sched slice for 12 frozen literal/text and file-location
queries. Truth is derived from raw git-show blob bytes (never from product
output). OpenXref uses a clean binary + temporary index + loopback serve;
OpenGrok uses pinned OpenGrok/Tomcat/Universal Ctags/JDK artifacts, a temporary
copy and loopback server. Both are measured with 1 warmup pass + >=3 warm
repeats; results are diagnostic only, not production SLO or full-tree claims.
Output is written only to a new report target or stdout; existing files and
leaf/dangling symlinks are refused.
"""

from __future__ import annotations

import argparse
import errno
import hashlib
import http.client
import importlib.util
import json
import math
import os
import platform
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from pathlib import Path
from typing import Any

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
SCRIPT_PATH = Path(__file__).resolve()
TASKS_PATH = TOOLS / "real-project-opengrok-comparison.tasks.json"
CORPUS_MANIFEST_PATH = ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"
TOOLCHAIN_MANIFEST_PATH = TOOLS / "opengrok-basic.toolchain.json"
SCHEMA = "openxref-opengrok-basic-comparison-benchmark-v1"
TASK_SCHEMA = "openxref-opengrok-basic-comparison-tasks-v1"
TOOLCHAIN_SCHEMA = "openxref-opengrok-basic-toolchain-v1"
EXPECTED_QUERY_IDS = [
    "literal_detach_tasks",
    "literal_sugov_update_single_freq",
    "literal_config_smp_upper",
    "case_variant_config_smp_lower",
    "literal_no_hit",
    "token_boundary_pick_next_task_fair",
    "substring_vs_token_update_load_avg",
    "space_multiterm_static_void_sugov",
    "punctuation_include_return_cap",
    "query_syntax_error_include_linux_sched",
    "exact_filename_fair_c",
    "candidate_filename_pelt",
]


def load_common_module():
    path = TOOLS / "opengrok_compare_common.py"
    spec = importlib.util.spec_from_file_location("opengrok_compare_common", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


COMMON = load_common_module()
sha256_bytes = COMMON.sha256_bytes
sha256_text = COMMON.sha256_text
sha256_json = COMMON.sha256_json
min_median_max = COMMON.min_median_max


class BenchError(Exception):
    def __init__(self, code: str, message: str, details: Any = None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.details = details


class ToolchainBlocker(BenchError):
    def __init__(self, code: str, message: str, attempts: list[dict[str, Any]], details: Any = None):
        super().__init__(code, message, details)
        self.attempts = attempts


def fail(code: str, message: str, details: Any = None) -> None:
    raise BenchError(code, message, details)


def ensure(cond: bool, message: str, details: Any = None) -> None:
    if not cond:
        raise BenchError("task_validation_failed", message, details)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def git_blob_sha1(data: bytes) -> str:
    return hashlib.sha1(f"blob {len(data)}\0".encode("ascii") + data).hexdigest()


def run_capture(argv: list[str], *, cwd: Path | None = None, env: dict[str, str] | None = None, timeout: float = 120.0) -> dict[str, Any]:
    full_env = os.environ.copy()
    if env:
        full_env.update(env)
    started = time.perf_counter()
    try:
        proc = subprocess.run(argv, cwd=str(cwd) if cwd else None, env=full_env, capture_output=True, timeout=timeout)
    except subprocess.TimeoutExpired as exc:
        fail("command_timeout", f"command timed out after {timeout}s: {' '.join(argv)}", {"stdout_tail": (exc.stdout or b"")[-1000:].decode("utf-8", "replace"), "stderr_tail": (exc.stderr or b"")[-1000:].decode("utf-8", "replace")})
    duration_ms = round((time.perf_counter() - started) * 1000.0, 3)
    return {
        "argv": argv,
        "returncode": proc.returncode,
        "stdout": proc.stdout,
        "stderr": proc.stderr,
        "duration_ms": duration_ms,
    }


def run_checked_text(argv: list[str] | str, extra_args: list[str] | None = None, *, cwd: Path | None = None, env: dict[str, str] | None = None, timeout: float = 120.0) -> str:
    if isinstance(argv, str):
        argv = [argv] + list(extra_args or [])
    result = run_capture(argv, cwd=cwd, env=env, timeout=timeout)
    if result["returncode"] != 0:
        fail("command_failed", f"command failed ({result['returncode']}): {' '.join(argv)}", {
            "stdout_tail": result["stdout"][-2000:].decode("utf-8", "replace"),
            "stderr_tail": result["stderr"][-2000:].decode("utf-8", "replace"),
        })
    return result["stdout"].decode("utf-8", "replace").strip()


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    default_bin = ROOT / "target" / "release" / ("xref.exe" if os.name == "nt" else "xref")
    parser.add_argument("--binary", default=os.environ.get("XREF_BIN") or str(default_bin))
    parser.add_argument("--corpus", default="", help="directory containing the pinned 7-file Linux slice (or use --fetch)")
    parser.add_argument("--fetch", action="store_true", help="download pinned real files from raw.githubusercontent.com")
    parser.add_argument("--out", default="-", help="new report target (refuses existing/symlink targets) or - for stdout")
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--warmup", type=int, default=1)
    parser.add_argument("--timeout", type=float, default=60.0)
    parser.add_argument("--opengrok-home", default=os.environ.get("OPENGROK_HOME", ""))
    parser.add_argument("--tomcat-home", default=os.environ.get("OPENGROK_TOMCAT_HOME", ""))
    parser.add_argument("--ctags", default=os.environ.get("OPENGROK_CTAGS", ""))
    parser.add_argument("--ctags-source-evidence", default=os.environ.get("OPENGROK_CTAGS_SOURCE_EVIDENCE", ""), help="optional local JSON evidence matching pinned native ctags source archive and observed executable hash/bytes")
    parser.add_argument("--java", default=os.environ.get("OPENGROK_JAVA", ""))
    args = parser.parse_args(argv)
    if not args.binary:
        fail("invalid_argument", "--binary is required")
    args.binary = str(Path(args.binary).resolve())
    if not Path(args.binary).is_file():
        fail("binary_not_found", f"binary not found: {args.binary}")
    if args.repeats < 3:
        fail("invalid_argument", "--repeats must be >= 3")
    if args.warmup < 1:
        fail("invalid_argument", "--warmup must be >= 1 (at least one discarded warmup pass is required)")
    if not (args.timeout > 0 and math.isfinite(args.timeout)):
        fail("invalid_argument", "--timeout must be positive finite")
    if not args.corpus and not args.fetch:
        fail("corpus_required", "provide --corpus DIR or --fetch")
    if args.corpus:
        args.corpus = str(Path(args.corpus).resolve())
    if args.out != "-":
        raw_target = Path(args.out)
        if raw_target.is_symlink():
            fail("output_symlink", f"refusing symlink output target: {raw_target}")
        target = Path(os.path.abspath(raw_target))
        parent = target.parent
        if not parent.exists():
            fail("output_parent_missing", f"output directory does not exist: {parent}")
        if target.exists():
            fail("output_exists", f"refusing to overwrite existing output target: {target}")
        args.out = str(target)
    return args


# ---------------------------------------------------------------------------
# Frozen truth oracles: recomputed from raw git-show blobs and compared to the
# committed manifest. Product outputs are never used to derive truth.
# ---------------------------------------------------------------------------

def _utf16_len(text: str) -> int:
    return len(text.encode("utf-16-le")) // 2


def _make_oracle(mode: str, semantics: str, by_line: dict[tuple[str, int], dict[str, Any]], include_occurrences: bool) -> dict[str, Any]:
    lines = []
    for path, line1 in sorted(by_line):
        info = by_line[(path, line1)]
        entry: dict[str, Any] = {"path": path, "line1": line1, "line_sha256": sha256_text(info["line_text"])}
        if include_occurrences:
            entry["occurrences"] = sorted(info["occurrences"], key=lambda o: (o["start_byte"], o["start_character"]))
        lines.append(entry)
    out: dict[str, Any] = {
        "kind": "line_occurrences" if include_occurrences else "line_set",
        "mode": mode,
        "semantics": semantics,
        "lines": lines,
        "line_count": len(lines),
        "lines_sha256": sha256_json(lines),
    }
    if include_occurrences:
        out["occurrence_count"] = sum(len(line["occurrences"]) for line in lines)
    return out


def _collect_matches(files: dict[str, bytes], query_text: str, *, token_boundary: bool = False, multi_terms: list[str] | None = None) -> dict[tuple[str, int], dict[str, Any]]:
    if multi_terms is not None:
        regexes = [re.compile(re.escape(term), re.IGNORECASE) for term in multi_terms]
    else:
        pattern = re.escape(query_text)
        if token_boundary:
            pattern = r"(?<![A-Za-z0-9_])" + pattern + r"(?![A-Za-z0-9_])"
        regexes = [re.compile(pattern, re.IGNORECASE)]
    by_line: dict[tuple[str, int], dict[str, Any]] = {}
    for path in sorted(files):
        text = files[path].decode("utf-8")
        if multi_terms is not None and not all(rx.search(text) for rx in regexes):
            continue
        raw_lines = text.split("\n")
        byte_base = 0
        seen: set[tuple[str, int, int]] = set()
        for idx, line_text in enumerate(raw_lines):
            line1 = idx + 1
            line_occs = []
            for rx in regexes:
                for m in rx.finditer(line_text):
                    start_char = _utf16_len(line_text[:m.start()])
                    end_char = _utf16_len(line_text[:m.end()])
                    start_byte = byte_base + len(line_text[:m.start()].encode("utf-8"))
                    end_byte = start_byte + len(line_text[m.start():m.end()].encode("utf-8"))
                    key = (path, line1, start_char)
                    if key in seen:
                        continue
                    seen.add(key)
                    line_occs.append({"start_character": start_char, "end_character": end_char, "start_byte": start_byte, "end_byte": end_byte})
            if line_occs:
                by_line[(path, line1)] = {"line_text": line_text, "occurrences": line_occs}
            byte_base += len(line_text.encode("utf-8")) + 1
    return by_line


def _tokenize_terms(text: str) -> list[str]:
    return [x.lower() for x in re.findall(r"[A-Za-z0-9_]+", text)]


def _collect_opengrok_tokens(files: dict[str, bytes], query_text: str, capped_per_file: int | None) -> dict[tuple[str, int], dict[str, Any]]:
    terms = _tokenize_terms(query_text)
    by_line: dict[tuple[str, int], dict[str, Any]] = {}
    for path in sorted(files):
        raw_lines = files[path].decode("utf-8").split("\n")
        line_tokens = [set(_tokenize_terms(line)) for line in raw_lines]
        all_tokens: set[str] = set()
        for toks in line_tokens:
            all_tokens |= toks
        if not all(term in all_tokens for term in terms):
            continue
        selected = 0
        for idx, line_text in enumerate(raw_lines):
            toks = line_tokens[idx]
            if any(term in toks for term in terms):
                if capped_per_file is None or selected < capped_per_file:
                    by_line[(path, idx + 1)] = {"line_text": line_text, "occurrences": []}
                    selected += 1
    return by_line


def _file_oracle(files: dict[str, bytes], mode: str, semantics: str, picker) -> dict[str, Any]:
    entries = []
    for path in sorted(files):
        basename = path.split("/")[-1]
        if picker(basename):
            entries.append({"path": path, "basename": basename, "bytes": len(files[path])})
    return {
        "kind": "file_paths",
        "mode": mode,
        "semantics": semantics,
        "entries": entries,
        "paths": [e["path"] for e in entries],
        "entry_count": len(entries),
        "entries_sha256": sha256_json(entries),
    }


def compute_manifest_oracle(files: dict[str, bytes], query: dict[str, Any], oracle_name: str, frozen: dict[str, Any]) -> dict[str, Any]:
    mode = frozen["mode"]
    ox = query["openxref"]
    og = query["opengrok"]
    query_text = ox["params"].get("q") or og["params"].get("full")
    if mode == "file_set":
        if ox["endpoint"] == "/api/v1/files/basename":
            target = ox["params"]["basename"]
            picker = lambda basename: basename == target
            semantics = "pinned slice paths whose exact basename equals fair.c" if target == "fair.c" else frozen["semantics"]
        elif ox["endpoint"] == "/api/v1/files/basename-prefix":
            prefix = ox["params"]["prefix"]
            picker = lambda basename: basename.startswith(prefix)
            semantics = frozen["semantics"]
        else:
            fail("truth_mismatch", f"unsupported file_set endpoint: {ox['endpoint']}")
        return _file_oracle(files, "file_set", semantics, picker)
    if query_text is None:
        fail("truth_mismatch", f"missing query text for oracle {oracle_name}")
    if mode == "literal_ci":
        semantics = "case-insensitive literal substring matches of the whole query string (whitespace/punctuation preserved literally)"
        return _make_oracle(mode, semantics, _collect_matches(files, query_text), True)
    if mode == "token_ci":
        semantics = "case-insensitive identifier-token boundary matches: (?<![A-Za-z0-9_])query(?![A-Za-z0-9_])"
        return _make_oracle(mode, semantics, _collect_matches(files, query_text, token_boundary=True), False)
    if mode == "openxref_multiterm_ci":
        terms = query_text.split()
        if len(terms) == 1:
            return _make_oracle("literal_ci", "case-insensitive literal substring matches of the whole query string (whitespace/punctuation preserved literally)", _collect_matches(files, query_text), True)
        semantics = "OpenXref documented query grammar: whitespace-separated case-insensitive literal substring patterns ANDed per file; hits are all occurrences of each pattern in matching files"
        return _make_oracle(mode, semantics, _collect_matches(files, query_text, multi_terms=terms), True)
    if mode in {"opengrok_token_multiterm_ci", "opengrok_token_multiterm_capped_per_file"}:
        capped = None
        if mode == "opengrok_token_multiterm_capped_per_file":
            capped = og["expected"].get("oracle_capped_per_file")
            ensure(isinstance(capped, int) and capped > 0, "manifest invalid cap for opengrok token oracle")
        semantics = "OpenGrok C-analyzer token search: query tokenized to lowercase [A-Za-z0-9_]+ terms; documents must contain all terms (Lucene AND), returned lines are lines containing any query term"
        if capped is not None:
            semantics += f", capped to maxhitsperfile={capped} lines per document"
        return _make_oracle(mode, semantics, _collect_opengrok_tokens(files, query_text, capped), False)
    fail("truth_mismatch", f"unknown oracle mode: {mode}")


def verify_frozen_truth(queries_doc: dict[str, Any], files: dict[str, bytes], corpus_manifest: dict[str, Any]) -> None:
    ensure(queries_doc.get("schema") == TASK_SCHEMA, "unexpected queries manifest schema")
    ensure([q.get("id") for q in queries_doc.get("queries", [])] == EXPECTED_QUERY_IDS, "query manifest ids mismatch")
    corpus = queries_doc["corpus"]
    expected = corpus_manifest["corpus"]
    ensure(corpus["commit"] == expected["commit"] and corpus["file_count"] == len(expected["files"]), "corpus manifest commit/file count mismatch")
    ensure(corpus["digest_sha256"] == expected["digest_sha256"] and corpus["total_bytes"] == sum(e["bytes"] for e in expected["files"]), "corpus digest/bytes mismatch")
    ensure(corpus["slice_paths"] == [e["path"] for e in expected["files"]], "corpus slice paths mismatch")
    for query in queries_doc["queries"]:
        for oracle_name, frozen in query["truth"]["oracles"].items():
            if frozen["kind"] == "file_paths":
                ensure(frozen["entries_sha256"] == sha256_json(frozen["entries"]) and frozen["entry_count"] == len(frozen["entries"]) and frozen["paths"] == [e["path"] for e in frozen["entries"]], f"{query['id']}: file oracle internal hash/count mismatch")
            else:
                ensure(frozen["lines_sha256"] == sha256_json(frozen["lines"]) and frozen["line_count"] == len(frozen["lines"]), f"{query['id']}:{oracle_name}: line oracle internal hash/count mismatch")
                if frozen["kind"] == "line_occurrences":
                    ensure(frozen["occurrence_count"] == sum(len(line["occurrences"]) for line in frozen["lines"]), f"{query['id']}:{oracle_name}: occurrence count mismatch")
                    for line in frozen["lines"]:
                        for occ in line["occurrences"]:
                            ensure(0 <= occ["start_byte"] <= occ["end_byte"] and 0 <= occ["start_character"] <= occ["end_character"], f"{query['id']}:{oracle_name}: invalid occurrence coordinates")
            computed = compute_manifest_oracle(files, query, oracle_name, frozen)
            ensure(computed == frozen, f"{query['id']}:{oracle_name}: frozen manifest truth does not match raw git-show blob oracle", {"computed_counts": {k: computed.get(k) for k in ("kind", "line_count", "occurrence_count", "entry_count")}, "frozen_counts": {k: frozen.get(k) for k in ("kind", "line_count", "occurrence_count", "entry_count")}})


# ---------------------------------------------------------------------------
# Corpus loading / capture repo / git-show verification.
# ---------------------------------------------------------------------------

def fetch_bytes(url: str) -> bytes:
    last: Exception | None = None
    for attempt in range(3):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "openxref-opengrok-comparison/1"})
            with urllib.request.urlopen(req, timeout=60) as resp:
                return resp.read()
        except Exception as exc:
            last = exc
            time.sleep(0.2 * (attempt + 1))
    fail("corpus_fetch_failed", f"failed to fetch {url}: {last}")


def load_corpus(args: argparse.Namespace, corpus_manifest: dict[str, Any], work_dir: Path) -> dict[str, bytes]:
    source_dir = work_dir / "fetched-corpus" if args.fetch else Path(args.corpus)
    files: dict[str, bytes] = {}
    for entry in corpus_manifest["corpus"]["files"]:
        rel = entry["path"]
        local = source_dir.joinpath(*rel.split("/"))
        if args.fetch:
            if local.exists():
                data = local.read_bytes()
            else:
                url = corpus_manifest["corpus"]["source_template"].replace("{path}", rel)
                data = fetch_bytes(url)
                local.parent.mkdir(parents=True, exist_ok=True)
                local.write_bytes(data)
        else:
            if not local.is_file():
                fail("corpus_missing_file", f"missing pinned corpus file: {local}")
            data = local.read_bytes()
        if len(data) != entry["bytes"] or sha256_bytes(data) != entry["sha256"] or git_blob_sha1(data) != entry["git_blob_sha1"]:
            fail("corpus_hash_mismatch", f"{rel}: bytes/sha256/git-blob-sha1 do not match pinned manifest")
        files[rel] = data
    return files


def create_capture_repo(work_dir: Path, files: dict[str, bytes]) -> tuple[Path, str]:
    repo = work_dir / "capture-repo"
    repo.mkdir(parents=True)
    for rel, data in files.items():
        dest = repo.joinpath(*rel.split("/"))
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(data)
    run_checked_text("git", ["init", "-q"], cwd=repo, timeout=60)
    run_checked_text("git", ["config", "user.name", "OpenXref OpenGrok Comparison Benchmark"], cwd=repo, timeout=60)
    run_checked_text("git", ["config", "user.email", "opengrok-bench@example.test"], cwd=repo, timeout=60)
    run_checked_text("git", ["config", "core.autocrlf", "false"], cwd=repo, timeout=60)
    run_checked_text("git", ["config", "commit.gpgsign", "false"], cwd=repo, timeout=60)
    run_checked_text("git", ["add", "-A"], cwd=repo, timeout=60)
    run_checked_text(
        "git",
        ["commit", "-q", "-m", "pinned real Linux v6.12 kernel/sched slice opengrok comparison"],
        cwd=repo,
        env={"GIT_AUTHOR_DATE": "2025-12-31T00:00:00Z", "GIT_COMMITTER_DATE": "2025-12-31T00:00:00Z"},
        timeout=60,
    )
    commit = run_checked_text("git", ["rev-parse", "HEAD"], cwd=repo, timeout=60)
    return repo, commit


def git_show(repo: Path, commit: str, rel: str) -> bytes:
    proc = subprocess.run(["git", "-C", str(repo), "show", f"{commit}:{rel}"], capture_output=True, timeout=60)
    if proc.returncode != 0:
        fail("git_show_failed", f"git show {commit}:{rel} failed: {proc.stderr.decode(errors='replace')}")
    return proc.stdout


def free_port() -> int:
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def stop_process_tree(proc: subprocess.Popen | None) -> None:
    if proc is None or proc.poll() is not None:
        return
    if os.name == "nt":
        try:
            subprocess.run(["taskkill", "/PID", str(proc.pid), "/T", "/F"], capture_output=True, timeout=15)
        except Exception:
            pass
    else:
        try:
            proc.terminate()
        except Exception:
            pass
    try:
        proc.wait(timeout=5)
    except Exception:
        try:
            proc.kill()
            proc.wait(timeout=3)
        except Exception:
            pass


# ---------------------------------------------------------------------------
# Toolchain resolution and validation.
# ---------------------------------------------------------------------------

def resolve_toolchain(args: argparse.Namespace, tc: dict[str, Any]) -> dict[str, Any]:
    attempts: list[dict[str, Any]] = []

    def locate(label: str, raw: str, hint: str) -> Path | None:
        if not raw:
            attempts.append({"check": label, "result": "missing_argument_or_env", "hint": hint})
            return None
        p = Path(raw)
        if not p.is_absolute():
            p = Path(os.path.abspath(p))
        if not p.exists():
            attempts.append({"check": label, "path": str(raw), "result": "path_missing"})
            return None
        return p

    opengrok_home = locate("opengrok_home", args.opengrok_home, "pass --opengrok-home DIR containing opengrok-1.15.1/lib/opengrok.jar and source.war or set OPENGROK_HOME")
    tomcat_home = locate("tomcat_home", args.tomcat_home, "pass --tomcat-home DIR containing apache-tomcat-10.1.62/bin/catalina.* and lib/catalina.jar or set OPENGROK_TOMCAT_HOME")
    ctags_raw = args.ctags or shutil.which("ctags") or ""
    ctags_path = locate("ctags", ctags_raw, "pass --ctags PATH to Universal Ctags 6.2.1 or set OPENGROK_CTAGS")
    java_raw = args.java or shutil.which("java") or ""
    java_path = locate("java", java_raw, "pass --java PATH to JDK 21 java executable or set OPENGROK_JAVA")

    jar_path = war_path = catalina_jar = None
    if opengrok_home is not None:
        jar_path = opengrok_home / "lib" / "opengrok.jar"
        war_path = opengrok_home / "lib" / "source.war"
        for label, p in (("opengrok_jar", jar_path), ("opengrok_source_war", war_path)):
            if not p.is_file():
                attempts.append({"check": label, "path": str(p), "result": "file_missing"})
        if not (jar_path.is_file() and war_path.is_file()):
            jar_path = war_path = None
    if tomcat_home is not None:
        catalina_bat = tomcat_home / "bin" / "catalina.bat"
        catalina_sh = tomcat_home / "bin" / "catalina.sh"
        catalina_jar = tomcat_home / "lib" / "catalina.jar"
        if not (catalina_bat.is_file() or catalina_sh.is_file()):
            attempts.append({"check": "tomcat_catalina_script", "path": str(tomcat_home / "bin"), "result": "missing_catalina.bat_or_sh"})
            tomcat_home = None
        elif not catalina_jar.is_file():
            attempts.append({"check": "tomcat_catalina_jar", "path": str(catalina_jar), "result": "file_missing"})
            tomcat_home = None
        else:
            tomcat_home = tomcat_home
    if ctags_path is not None and not ctags_path.is_file():
        attempts.append({"check": "ctags", "path": str(ctags_path), "result": "not_a_file"})
        ctags_path = None
    if java_path is not None and not java_path.is_file():
        attempts.append({"check": "java", "path": str(java_path), "result": "not_a_file"})
        java_path = None
    if not (jar_path and war_path and tomcat_home and catalina_jar and ctags_path and java_path):
        raise ToolchainBlocker(
            "opengrok_toolchain_missing",
            "required OpenGrok/Tomcat/Universal Ctags/JDK 21 toolchain is missing or incomplete",
            attempts,
            {"requirements": {
                "opengrok": "1.15.1 official release (opengrok.jar + source.war)",
                "tomcat": "10.1.62",
                "ctags": "Universal Ctags 6.2.1",
                "java": "JDK 21",
            }},
        )

    # Fixed artifact hashes and versions from the pinned toolchain manifest.
    opengrok_spec = tc["opengrok"]
    tomcat_spec = tc["tomcat"]
    ctags_spec = tc["ctags"]
    java_spec = tc["java"]
    for label, path, expected in (
        ("opengrok_jar", jar_path, opengrok_spec["jar"]["sha256"]),
        ("opengrok_source_war", war_path, opengrok_spec["source_war"]["sha256"]),
        ("tomcat_catalina_jar", catalina_jar, tomcat_spec["catalina_jar"]["sha256"]),
    ):
        actual = sha256_file(path)
        if actual != expected:
            attempts.append({"check": label, "path": str(path), "result": "sha256_mismatch", "expected": expected, "actual": actual})
            raise ToolchainBlocker("opengrok_toolchain_mismatch", f"{label} sha256 does not match pinned toolchain manifest", attempts)
    ctags_hash = sha256_file(ctags_path)
    ctags_bytes = ctags_path.stat().st_size
    ctags_profiles = ctags_spec.get("profiles") or {}
    if ctags_path.name.lower().endswith(".exe"):
        ctags_profile = "windows_msys2_reference"
        profile_spec = ctags_profiles.get(ctags_profile)
        if not profile_spec or profile_spec.get("source_attribution") != "msys2_packages":
            attempts.append({"check": "ctags_profile", "path": str(ctags_path), "result": "profile_missing_in_manifest", "profile": ctags_profile})
            raise ToolchainBlocker("opengrok_toolchain_mismatch", "Windows ctags profile is missing from pinned toolchain manifest", attempts)
        if ctags_hash != profile_spec["executable"]["sha256"] or ctags_bytes != profile_spec["executable"]["bytes"]:
            attempts.append({"check": "ctags_executable", "path": str(ctags_path), "result": "sha256_or_size_mismatch", "profile": ctags_profile, "expected": profile_spec["executable"], "actual": {"sha256": ctags_hash, "bytes": ctags_bytes}})
            raise ToolchainBlocker("opengrok_toolchain_mismatch", "Windows ctags executable does not match pinned MSYS2 reference profile", attempts)
        if args.ctags_source_evidence:
            attempts.append({"check": "ctags_source_evidence", "result": "unsupported_for_windows_msys2_profile"})
            raise ToolchainBlocker("opengrok_toolchain_mismatch", "--ctags-source-evidence is only valid for the posix_native_source profile", attempts)
    elif os.name != "nt":
        ctags_profile = "posix_native_source"
        profile_spec = ctags_profiles.get(ctags_profile)
        if not profile_spec or profile_spec.get("source_attribution") != "observed_native_binary_reference_source_unverified":
            attempts.append({"check": "ctags_profile", "path": str(ctags_path), "result": "profile_missing_in_manifest", "profile": ctags_profile})
            raise ToolchainBlocker("opengrok_toolchain_mismatch", "native ctags profile is missing from pinned toolchain manifest", attempts)
    else:
        attempts.append({"check": "ctags_profile", "path": str(ctags_path), "result": "unrecognized_windows_ctags_without_exe_suffix"})
        raise ToolchainBlocker("opengrok_toolchain_mismatch", "Windows ctags must be the pinned MSYS2 ctags.exe profile", attempts)

    java_ver = run_capture([str(java_path), "-version"], timeout=30)
    java_output = (java_ver["stdout"] + java_ver["stderr"]).decode("utf-8", "replace").strip()
    java_major = java_spec["required_major"]
    if java_ver["returncode"] != 0 or f'version "{java_major}.' not in java_output or "Temurin-" not in java_output or java_spec["reference_version"] not in java_output:
        attempts.append({"check": "java_version", "path": str(java_path), "result": "version_mismatch", "expected_major": java_major, "expected_version": java_spec["reference_version"], "actual_output": java_output})
        raise ToolchainBlocker("opengrok_toolchain_mismatch", "JDK version/vendor does not match pinned JDK 21 reference", attempts)

    og_ver = run_capture([str(java_path), "-jar", str(jar_path), "-V"], timeout=60)
    og_output = (og_ver["stdout"] + og_ver["stderr"]).decode("utf-8", "replace")
    m = re.search(r"OpenGrok v([0-9.]+) rev ([0-9a-f]{40})", og_output)
    if og_ver["returncode"] != 0 or not m or m.group(1) != opengrok_spec["version"] or m.group(2) != opengrok_spec["revision"]:
        attempts.append({"check": "opengrok_version", "path": str(jar_path), "result": "version_mismatch", "expected": f"{opengrok_spec['version']} {opengrok_spec['revision']}", "actual_output": og_output[-1000:]})
        raise ToolchainBlocker("opengrok_toolchain_mismatch", "OpenGrok jar version/revision does not match pinned toolchain manifest", attempts)
    og_version = m.group(1)
    og_revision = m.group(2)

    tomcat_ver = run_capture([str(java_path), "-cp", str(catalina_jar), "org.apache.catalina.util.ServerInfo"], timeout=30)
    tomcat_output = (tomcat_ver["stdout"] + tomcat_ver["stderr"]).decode("utf-8", "replace").strip()
    m2 = re.search(r"Server version:\s*Apache Tomcat/([0-9.]+)", tomcat_output)
    if tomcat_ver["returncode"] != 0 or not m2 or m2.group(1) != tomcat_spec["version"]:
        attempts.append({"check": "tomcat_version", "path": str(catalina_jar), "result": "version_mismatch", "expected": tomcat_spec["version"], "actual_output": tomcat_output[-1000:]})
        raise ToolchainBlocker("opengrok_toolchain_mismatch", "Tomcat version does not match pinned toolchain manifest", attempts)
    tomcat_version = m2.group(1)

    ctags_ver = run_capture([str(ctags_path), "--version"], timeout=30)
    ctags_output = (ctags_ver["stdout"] + ctags_ver["stderr"]).decode("utf-8", "replace").strip()
    ctags_first = ctags_output.splitlines()[0] if ctags_output else ""
    if ctags_ver["returncode"] != 0 or not ctags_first.startswith(f"Universal Ctags {ctags_spec['version']}"):
        attempts.append({"check": "ctags_version", "path": str(ctags_path), "result": "version_mismatch", "expected": ctags_spec["version"], "actual_output": ctags_first})
        raise ToolchainBlocker("opengrok_toolchain_mismatch", "Universal Ctags version does not match pinned toolchain manifest", attempts)
    if ctags_profile == "posix_native_source":
        missing_fields = [field for field in profile_spec.get("required_version_fields", []) if field not in ctags_output]
        if missing_fields:
            attempts.append({"check": "ctags_native_build_evidence", "path": str(ctags_path), "result": "missing_version_fields", "missing_fields": missing_fields, "actual_output": ctags_output[:1000]})
            raise ToolchainBlocker("opengrok_toolchain_mismatch", "native Universal Ctags build lacks required --version build/features attributes", attempts)

    ctags_report: dict[str, Any] = {
        "profile": ctags_profile,
        "path": str(ctags_path),
        "version": ctags_spec["version"],
        "version_line": ctags_first,
        "version_output": ctags_output,
        "executable_sha256": ctags_hash,
        "executable_bytes": ctags_bytes,
    }
    if ctags_profile == "windows_msys2_reference":
        ctags_report.update({
            "source_attribution": profile_spec["source_attribution"],
            "packages": profile_spec["packages"],
            "extract_note": profile_spec["extract_note"],
        })
        source_attribution = profile_spec["source_attribution"]
    else:
        try:
            with open(ctags_path, "rb") as fh:
                head = fh.read(64)
        except OSError as exc:
            attempts.append({"check": "ctags_observed_launcher", "path": str(ctags_path), "result": "read_failed", "error": str(exc)})
            raise ToolchainBlocker("opengrok_toolchain_mismatch", "could not read native ctags launcher bytes", attempts)
        is_script_wrapper = head.startswith(b"#!")
        source_attribution = profile_spec["source_attribution"]
        source_archive_verification = {
            "status": "reference_only_not_independently_verified",
            "note": "Recorded executable_sha256/bytes and --version output are of the path passed as --ctags (observed launcher/executable). The pinned official Universal Ctags source archive is reference provenance only and is not claimed as independently verified from that executable.",
        }
        source_build_evidence = None
        if args.ctags_source_evidence:
            ev_path = Path(args.ctags_source_evidence)
            if not ev_path.is_absolute():
                ev_path = Path(os.path.abspath(ev_path))
            if not ev_path.is_file():
                attempts.append({"check": "ctags_source_evidence", "path": str(ev_path), "result": "file_missing"})
                raise ToolchainBlocker("opengrok_toolchain_mismatch", "local ctags source/build evidence file not found", attempts)
            try:
                ev_bytes = ev_path.read_bytes()
                evidence = json.loads(ev_bytes.decode("utf-8"))
            except Exception as exc:
                attempts.append({"check": "ctags_source_evidence", "path": str(ev_path), "result": "invalid_json", "error": str(exc)})
                raise ToolchainBlocker("opengrok_toolchain_mismatch", "local ctags source/build evidence is not valid JSON", attempts)
            problems = []
            if is_script_wrapper:
                problems.append("observed --ctags path is a script wrapper/forwarder; source-build evidence must bind the actual executable, not a forwarder")
            if not isinstance(evidence, dict) or evidence.get("schema") != "openxref-opengrok-ctags-source-evidence-v1":
                problems.append("schema must be openxref-opengrok-ctags-source-evidence-v1")
            if not isinstance(evidence, dict) or evidence.get("source_archive") != profile_spec["source_archive"]:
                problems.append("source_archive must equal pinned official Universal Ctags 6.2.1 source archive")
            if not isinstance(evidence, dict) or evidence.get("executable_sha256") != ctags_hash or evidence.get("executable_bytes") != ctags_bytes:
                problems.append("executable_sha256/bytes must equal observed --ctags path hash/bytes")
            if not isinstance(evidence, dict) or not isinstance(evidence.get("build_method"), str) or not evidence["build_method"].strip():
                problems.append("build_method must be a non-empty string")
            archive_path = None
            archive_hash = None
            archive_bytes = None
            if isinstance(evidence, dict) and isinstance(evidence.get("source_archive_file"), str) and evidence["source_archive_file"].strip():
                raw_archive = Path(evidence["source_archive_file"])
                archive_path = raw_archive if raw_archive.is_absolute() else (ev_path.parent / raw_archive)
                if not archive_path.is_file():
                    problems.append("source_archive_file does not exist as a local file")
                else:
                    try:
                        data = archive_path.read_bytes()
                        archive_hash = sha256_bytes(data)
                        archive_bytes = len(data)
                    except OSError as exc:
                        problems.append(f"could not read source_archive_file: {exc}")
            else:
                problems.append("source_archive_file must be a non-empty path to the local source archive")
            if archive_hash is not None and archive_hash != profile_spec["source_archive"]["sha256"]:
                problems.append("source_archive_file sha256 does not match pinned official Universal Ctags 6.2.1 source archive")
            if archive_bytes is not None and archive_bytes != profile_spec["source_archive"]["bytes"]:
                problems.append("source_archive_file bytes do not match pinned official Universal Ctags 6.2.1 source archive")
            if problems:
                attempts.append({"check": "ctags_source_evidence", "path": str(ev_path), "result": "evidence_mismatch", "problems": problems})
                raise ToolchainBlocker("opengrok_toolchain_mismatch", "local ctags source/build evidence does not match observed executable or pinned source archive", attempts)
            source_attribution = profile_spec["verified_source_attribution"]
            source_archive_verification = {
                "status": "matched_local_source_build_evidence",
                "note": "Local evidence JSON source_archive matched pinned official release; the local source_archive_file was read and its sha256/bytes matched the pinned archive, and executable_sha256/bytes matched the observed --ctags path; this is local provenance evidence, not external supply-chain attestation.",
                "source_archive_file_sha256": archive_hash,
                "source_archive_file_bytes": archive_bytes,
            }
            source_build_evidence = {
                "evidence_sha256": sha256_bytes(ev_bytes),
                "evidence_bytes": len(ev_bytes),
                "schema": evidence["schema"],
                "source_archive": evidence["source_archive"],
                "source_archive_file": str(archive_path),
                "source_archive_file_sha256": archive_hash,
                "source_archive_file_bytes": archive_bytes,
                "executable_sha256": evidence["executable_sha256"],
                "executable_bytes": evidence["executable_bytes"],
                "build_method": evidence["build_method"],
            }
        ctags_report.update({
            "source_attribution": source_attribution,
            "observed_launcher": {
                "sha256": ctags_hash,
                "bytes": ctags_bytes,
                "is_script_wrapper": is_script_wrapper,
                "hash_is_of_path_passed_as_ctags": True,
            },
            "source_archive": profile_spec["source_archive"],
            "source_archive_verification": source_archive_verification,
            "required_version_fields": profile_spec["required_version_fields"],
            "packages": [],
        })
        if source_build_evidence is not None:
            ctags_report["source_build_evidence"] = source_build_evidence
    toolchain = {
        "manifest": {
            "path": "tools/opengrok-basic.toolchain.json",
            "sha256": sha256_file(TOOLCHAIN_MANIFEST_PATH),
            "schema": tc["schema"],
        },
        "profile": ctags_profile,
        "resolution_attempts": attempts,
        "java": {
            "path": str(java_path),
            "version": java_spec["reference_version"],
            "major": java_major,
            "vendor": java_spec["reference_vendor"],
            "version_output": java_output,
            "executable_sha256": sha256_file(java_path),
            "executable_bytes": java_path.stat().st_size,
        },
        "opengrok": {
            "home": str(opengrok_home),
            "version": og_version,
            "revision": og_revision,
            "version_line": m.group(0),
            "jar_path": str(jar_path),
            "jar_sha256": sha256_file(jar_path),
            "jar_bytes": jar_path.stat().st_size,
            "source_war_path": str(war_path),
            "source_war_sha256": sha256_file(war_path),
            "source_war_bytes": war_path.stat().st_size,
            "source_archive": opengrok_spec["source_archive"],
        },
        "tomcat": {
            "home": str(tomcat_home),
            "version": tomcat_version,
            "version_output": tomcat_output,
            "catalina_jar_path": str(catalina_jar),
            "catalina_jar_sha256": sha256_file(catalina_jar),
            "catalina_jar_bytes": catalina_jar.stat().st_size,
            "source_archive": tomcat_spec["source_archive"],
        },
        "ctags": ctags_report,
        "run_method": tc["run_method"],
    }
    # Preserve exact shared run-method/source provenance for verifier comparison.
    toolchain["sources"] = {
        "ctags_profile": ctags_profile,
        "opengrok_source_archive": opengrok_spec["source_archive"],
        "tomcat_source_archive": tomcat_spec["source_archive"],
        "ctags_packages": profile_spec["packages"] if ctags_profile == "windows_msys2_reference" else [],
        "ctags_source_archive": profile_spec.get("source_archive") if ctags_profile == "posix_native_source" else None,
        "ctags_source_attribution": source_attribution,
        "java_reference": {k: java_spec[k] for k in ("required_major", "reference_version", "reference_vendor", "reference_version_output")},
        "run_method": tc["run_method"],
    }
    return toolchain


# ---------------------------------------------------------------------------
# OpenXref server + OpenGrok temp deployment.
# ---------------------------------------------------------------------------

class OpenXrefServer:
    def __init__(self, binary: str, index_dir: Path, repo_dir: Path, pin: str, timeout: float):
        self.port = free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        started = time.perf_counter()
        self.proc = subprocess.Popen(
            [binary, "serve", "-i", str(index_dir), "--root", str(repo_dir), "--snapshot", pin, "-p", str(self.port), "--bind", "127.0.0.1"],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            cwd=str(ROOT),
        )
        self.output = bytearray()
        self._reader_thread = threading.Thread(target=self._read, daemon=True)
        self._reader_thread.start()
        deadline = time.monotonic() + max(15.0, timeout)
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                fail("server_exited", f"xref serve exited before healthy ({self.proc.returncode})", {"logs": self.logs()})
            try:
                with urllib.request.urlopen(self.url + "/api/v1/health", timeout=2) as resp:
                    body = json.loads(resp.read().decode("utf-8"))
                    if body.get("ready") is True:
                        self.start_ms = round((time.perf_counter() - started) * 1000.0, 3)
                        return
            except Exception:
                pass
            time.sleep(0.05)
        self.stop()
        fail("server_timeout", "xref serve did not become ready", {"logs": self.logs()})

    def _read(self) -> None:
        if self.proc.stdout is None:
            return
        try:
            while True:
                chunk = self.proc.stdout.read(4096)
                if not chunk:
                    break
                if len(self.output) < 20000:
                    self.output.extend(chunk)
        except Exception:
            pass

    def logs(self) -> str:
        return bytes(self.output[-4000:]).decode("utf-8", errors="replace")

    def stop(self) -> None:
        stop_process_tree(self.proc)


def parse_build_info(binary: str) -> dict[str, Any]:
    out = run_checked_text(binary, ["build-info"], timeout=30)
    info: dict[str, str] = {}
    for line in out.splitlines():
        m = re.match(r"^([a-z_]+):\s*(.*)$", line)
        if m:
            info[m.group(1)] = m.group(2).strip()
    if not info.get("version") or not info.get("commit") or info.get("dirty") not in {"true", "false", "unknown"} or not info.get("index_format"):
        fail("build_info_invalid", f"incomplete xref build-info: {out}")
    if info["dirty"] != "false":
        fail("binary_not_clean", f"xref binary must be a clean build (dirty={info['dirty']})")
    if not re.fullmatch(r"[0-9a-f]{40}", info["commit"]):
        fail("build_info_invalid", f"unexpected build commit: {info['commit']}")
    return {"version": info["version"], "commit": info["commit"], "dirty": False, "dirty_label": info["dirty"], "index_format": int(info["index_format"])}


def compute_build_binding(root: Path, build_info: dict[str, Any], binary_sha256: str, binary_size: int, xo_spec: dict[str, Any]) -> dict[str, Any]:
    baseline_commit = xo_spec["baseline_commit"]
    baseline_ref = xo_spec["reference_baseline_binary"]
    if build_info["version"] != xo_spec["version"] or build_info["index_format"] != xo_spec["index_format"]:
        fail("binary_binding_invalid", "binary build-info version/index_format does not match pinned benchmark baseline", {"expected": {"version": xo_spec["version"], "index_format": xo_spec["index_format"]}, "actual": build_info})
    build_commit = build_info["commit"]
    build_scope = list(xo_spec["fresh_clean_build"]["production_tree_scope"])
    obj_proc = subprocess.run(["git", "-C", str(root), "cat-file", "-e", f"{build_commit}^{{commit}}"], capture_output=True, timeout=30)
    if obj_proc.returncode != 0:
        fail("binary_binding_invalid", "build-info commit object is missing from local Git object database", {"build_commit": build_commit, "git_returncode": obj_proc.returncode})
    def production_tree_fingerprint(commit: str) -> str:
        proc = subprocess.run(["git", "-C", str(root), "ls-tree", "-r", "--full-tree", commit, "--", *build_scope], capture_output=True, timeout=30)
        if proc.returncode != 0:
            fail("binary_binding_invalid", "could not compute production tree fingerprint", {"commit": commit, "git_returncode": proc.returncode, "stderr": proc.stderr.decode("utf-8", "replace")[-500:]})
        return sha256_bytes(proc.stdout)
    expected_tree_sha = xo_spec["baseline_production_tree_sha256"]
    baseline_tree_sha = production_tree_fingerprint(baseline_commit)
    if baseline_tree_sha != expected_tree_sha:
        fail("binary_binding_invalid", "pinned baseline commit production tree fingerprint does not match manifest pin", {"baseline_commit": baseline_commit, "expected_tree_sha256": expected_tree_sha, "baseline_tree_sha256": baseline_tree_sha})
    build_tree_sha = production_tree_fingerprint(build_commit)
    diff_proc = subprocess.run(["git", "-C", str(root), "diff", "--quiet", baseline_commit, build_commit, "--", *build_scope], capture_output=True, timeout=30)
    production_tree_matches = baseline_tree_sha == build_tree_sha == expected_tree_sha and diff_proc.returncode == 0
    if not production_tree_matches:
        fail("binary_binding_invalid", "binary build-info commit production Rust tree does not match pinned baseline commit", {"baseline_commit": baseline_commit, "binary_build_commit": build_commit, "scope": build_scope, "expected_tree_sha256": expected_tree_sha, "baseline_tree_sha256": baseline_tree_sha, "build_tree_sha256": build_tree_sha, "git_diff_returncode": diff_proc.returncode})
    if binary_sha256 == baseline_ref["sha256"]:
        if binary_size != baseline_ref["size"] or build_commit != baseline_commit:
            fail("binary_binding_invalid", "binary matches pinned reference sha256 but size/build commit does not match pinned baseline commit", {"expected": baseline_ref, "expected_commit": baseline_commit, "actual": {"size": binary_size, "commit": build_commit}})
        build_kind = "baseline_commit_build"
    else:
        build_kind = "baseline_commit_build" if build_commit == baseline_commit else "fresh_clean_build_same_production_tree"
    return {
        "kind": build_kind,
        "baseline_commit": baseline_commit,
        "binary_build_commit": build_commit,
        "version": build_info["version"],
        "index_format": build_info["index_format"],
        "expected_index_format": xo_spec["index_format"],
        "baseline_reference_binary": baseline_ref,
        "binary_sha256": binary_sha256,
        "binary_size": binary_size,
        "production_tree_matches_baseline": True,
        "production_tree_sha256": expected_tree_sha,
        "production_tree_scope": build_scope,
        "production_tree_compare": {
            "baseline_commit": baseline_commit,
            "binary_build_commit": build_commit,
            "git_diff_exit_code": diff_proc.returncode,
            "baseline_tree_sha256": baseline_tree_sha,
            "build_tree_sha256": build_tree_sha,
            "identity_method": xo_spec["fresh_clean_build"]["production_tree_identity_method"],
        },
        "clean_build": True,
    }


class OpenGrokEnv:
    def __init__(self, work_dir: Path, toolchain: dict[str, Any], files: dict[str, bytes], timeout: float):
        self.work_dir = work_dir
        self.tc = toolchain
        self.files = files
        self.timeout = timeout
        self.source_dir = work_dir / "opengrok-source"
        self.data_dir = work_dir / "opengrok-data"
        self.etc_dir = work_dir / "opengrok-etc"
        self.tomcat_dir = work_dir / "opengrok-tomcat"
        self.config_path = self.etc_dir / "configuration.xml"
        self.proc: subprocess.Popen | None = None
        self.log_path = work_dir / "opengrok-tomcat.log"
        self.port = free_port()
        self.base_url = f"http://127.0.0.1:{self.port}/source"
        self.index_info: dict[str, Any] = {}
        self.start_ms = 0.0

    def prepare_and_index(self) -> None:
        for rel, data in self.files.items():
            dest = self.source_dir.joinpath(*rel.split("/"))
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)
        self.data_dir.mkdir(parents=True, exist_ok=True)
        self.etc_dir.mkdir(parents=True, exist_ok=True)

        java_home_env = self._java_env()
        # Copy Tomcat to an independent temp directory and deploy expanded OpenGrok webapp.
        shutil.copytree(self.tc["tomcat"]["home"], self.tomcat_dir)
        for name in ("docs", "examples", "host-manager", "manager", "ROOT"):
            target = self.tomcat_dir / "webapps" / name
            if target.exists():
                if target.is_dir():
                    shutil.rmtree(target)
                else:
                    target.unlink()
        webapp_dir = self.tomcat_dir / "webapps" / "source"
        with zipfile.ZipFile(self.tc["opengrok"]["source_war_path"]) as zf:
            zf.extractall(webapp_dir)
        web_xml = webapp_dir / "WEB-INF" / "web.xml"
        xml_text = web_xml.read_text(encoding="utf-8")
        config_posix = str(self.config_path).replace("\\", "/")
        if "/var/opengrok/etc/configuration.xml" not in xml_text:
            fail("opengrok_deploy_failed", "source.war web.xml does not contain expected CONFIGURATION placeholder")
        web_xml.write_text(xml_text.replace("/var/opengrok/etc/configuration.xml", config_posix), encoding="utf-8")

        server_xml = self.tomcat_dir / "conf" / "server.xml"
        sx = server_xml.read_text(encoding="utf-8")
        if 'port="8080" protocol="HTTP/1.1"' not in sx:
            fail("opengrok_deploy_failed", "Tomcat server.xml missing expected HTTP connector")
        sx = sx.replace('port="8080" protocol="HTTP/1.1"', f'port="{self.port}" address="127.0.0.1" protocol="HTTP/1.1"')
        sx = sx.replace('port="8005"', 'port="-1"')
        server_xml.write_text(sx, encoding="utf-8")

        # Index with the pinned OpenGrok jar + Universal Ctags.
        index_args = [
            str(self.tc["java"]["path"]), "-jar", self.tc["opengrok"]["jar_path"],
            "-c", self.tc["ctags"]["path"],
            "-s", str(self.source_dir),
            "-d", str(self.data_dir),
            "-v", "-W", str(self.config_path),
        ]
        idx = run_capture(index_args, cwd=self.work_dir, env=java_home_env, timeout=max(180.0, self.timeout))
        combined = idx["stdout"] + b"\n--- stderr ---\n" + idx["stderr"]
        text = combined.decode("utf-8", "replace")
        if idx["returncode"] != 0 or not self.config_path.is_file():
            fail("opengrok_index_failed", f"OpenGrok indexer failed ({idx['returncode']})", {"log_tail": text[-3000:]})
        version_line = next((line.strip() for line in text.splitlines() if "Indexer version " in line), "")
        ctags_line = next((line.strip() for line in text.splitlines() if "Using ctags:" in line), "")
        success = "Indexer finished with success" in text
        if not success:
            fail("opengrok_index_failed", "OpenGrok indexer did not report success", {"log_tail": text[-2000:]})
        self.index_info = {
            "index_ms": idx["duration_ms"],
            "exit_code": idx["returncode"],
            "indexer_version_line": version_line,
            "ctags_detected_line": ctags_line,
            "log_tail": "\n".join(line for line in text.splitlines()[-8:]),
            "log_sha256": sha256_bytes(combined),
            "log_bytes": len(combined),
            "configuration_xml_sha256": sha256_file(self.config_path),
            "configuration_xml_bytes": self.config_path.stat().st_size,
            "data_index_present": (self.data_dir / "index").is_dir(),
            "history_enabled": False,
            "projects_mode": False,
            "source_file_count": len(self.files),
            "command_template": ["<java>", "-jar", "<opengrok.jar>", "-c", "<ctags>", "-s", "<sourceRoot>", "-d", "<dataRoot>", "-v", "-W", "<configuration.xml>"],
            "source_control_indexed": False,
        }

    def _java_env(self) -> dict[str, str]:
        java_path = Path(self.tc["java"]["path"]).resolve()
        java_home = str(java_path.parent.parent) if java_path.parent.name.lower() == "bin" else os.environ.get("JAVA_HOME", "")
        env = {"JAVA_HOME": java_home, "JRE_HOME": java_home}
        return env

    def start_webapp(self) -> None:
        env = os.environ.copy()
        env.update(self._java_env())
        script = self.tomcat_dir / "bin" / ("catalina.bat" if os.name == "nt" else "catalina.sh")
        log_fh = open(self.log_path, "wb")
        self._log_fh = log_fh
        started = time.perf_counter()
        self.proc = subprocess.Popen([str(script), "run"], cwd=str(self.tomcat_dir), env=env, stdout=log_fh, stderr=subprocess.STDOUT)
        deadline = time.monotonic() + max(90.0, self.timeout)
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                fail("opengrok_start_failed", f"Tomcat exited before ready ({self.proc.returncode})", {"log_tail": self.logs()[-3000:]})
            try:
                conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=3)
                conn.request("GET", "/source/api/v1/system/ping")
                resp = conn.getresponse()
                resp.read()
                conn.close()
                if resp.status == 200:
                    self.start_ms = round((time.perf_counter() - started) * 1000.0, 3)
                    return
            except Exception:
                pass
            time.sleep(0.2)
        self.stop()
        fail("opengrok_start_timeout", "OpenGrok webapp did not become ready", {"log_tail": self.logs()[-3000:]})

    def logs(self) -> str:
        try:
            return self.log_path.read_text(encoding="utf-8", errors="replace")[-8000:]
        except OSError:
            return ""

    def stop(self) -> None:
        stop_process_tree(self.proc)
        try:
            if getattr(self, "_log_fh", None) is not None:
                self._log_fh.close()
        except Exception:
            pass


# ---------------------------------------------------------------------------
# HTTP requests and per-query validation.
# ---------------------------------------------------------------------------

def url_encode_pairs(pairs: list[tuple[str, Any]]) -> str:
    return urllib.parse.urlencode([(k, str(v)) for k, v in pairs], quote_via=urllib.parse.quote)


def http_get(port: int, target: str, timeout: float) -> dict[str, Any]:
    started = time.perf_counter()
    try:
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
        conn.request("GET", target, headers={"Accept": "application/json, text/plain, */*", "Connection": "close"})
        resp = conn.getresponse()
        body = resp.read()
        status = resp.status
        content_type = resp.getheader("Content-Type") or ""
        conn.close()
    except Exception as exc:
        fail("http_request_failed", f"GET 127.0.0.1:{port}{target} failed: {type(exc).__name__}: {exc}")
    latency_ms = round((time.perf_counter() - started) * 1000.0, 3)
    return {
        "status": status,
        "body": body,
        "content_type": content_type,
        "latency_ms": latency_ms,
        "request_method": "GET",
        "request_target": target,
        "request_url_bytes": len(target.encode("utf-8")),
        "request_body_bytes": 0,
        "response_body_bytes": len(body),
        "response_body_sha256": sha256_bytes(body),
    }


def openxref_request_target(query: dict[str, Any], pin: str) -> tuple[str, dict[str, Any]]:
    params = [("snapshot_id", pin)] + list(query["openxref"]["params"].items())
    target = query["openxref"]["endpoint"] + "?" + url_encode_pairs(params)
    actual = {k: v for k, v in params}
    return target, actual


def opengrok_request_target(query: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    params = list(query["opengrok"]["params"].items())
    target = "/source/api/v1/search?" + url_encode_pairs(params)
    return target, {k: v for k, v in params}


def validate_openxref_observation(query: dict[str, Any], http_result: dict[str, Any], normalized: dict[str, Any]) -> None:
    expected = query["openxref"]["expected"]
    ensure(http_result["status"] == expected["status"], f"{query['id']}: OpenXref unexpected HTTP status", {"expected": expected["status"], "actual": http_result["status"]})
    comparison_kind = query["comparison_kind"]
    truth = query["truth"]["oracles"]
    if comparison_kind == "file_set":
        oracle = truth[expected["oracle"]]
        ensure(oracle["kind"] == "file_paths", f"{query['id']}: expected file oracle")
        ensure(normalized["kind"] == "openxref_files", f"{query['id']}: OpenXref normalized kind mismatch")
        ensure(normalized["paths"] == oracle["paths"], f"{query['id']}: OpenXref file paths mismatch", {"expected": oracle["paths"], "actual": normalized["paths"]})
        expected_sizes = {e["path"]: e["bytes"] for e in oracle["entries"]}
        for item in normalized["files"]:
            ensure(item["size"] == expected_sizes.get(item["path"]), f"{query['id']}: OpenXref file size mismatch", item)
            ensure(item["lang"] == "c", f"{query['id']}: OpenXref file lang mismatch", item)
        ensure(normalized["file_count"] == expected["file_count"], f"{query['id']}: OpenXref file count mismatch")
        rl = normalized["return_limits"]
        ensure(rl["truncated"] is False and rl["limit"] == 100, f"{query['id']}: OpenXref file limit metadata mismatch", rl)
        return
    oracle = truth[expected["oracle"]]
    ensure(oracle["kind"] == "line_occurrences", f"{query['id']}: expected line occurrence oracle for OpenXref")
    prefix = expected.get("oracle_prefix_limit")
    expected_hits = COMMON.oracle_occurrence_hits(oracle, prefix)
    ensure(normalized["kind"] == "openxref_hits", f"{query['id']}: OpenXref normalized kind mismatch")
    ensure(normalized["hits"] == expected_hits, f"{query['id']}: OpenXref hits do not match raw git-blob oracle", {"expected_count": len(expected_hits), "actual_count": normalized["hit_count"], "expected_first": expected_hits[:1], "actual_first": normalized["hits"][:1]})
    ensure(normalized["hit_count"] == expected["hits_returned"], f"{query['id']}: OpenXref returned hit count mismatch")
    rl = normalized["return_limits"]
    for key in ("complete", "truncated", "next_offset"):
        ensure(rl.get(key) == expected[key], f"{query['id']}: OpenXref return limit {key} mismatch", {"expected": expected[key], "actual": rl.get(key)})
    ensure(rl["hits_returned"] == len(normalized["hits"]), f"{query['id']}: OpenXref hits_returned metadata mismatch")


def validate_opengrok_observation(query: dict[str, Any], http_result: dict[str, Any], normalized: dict[str, Any]) -> None:
    expected = query["opengrok"]["expected"]
    ensure(http_result["status"] == expected["status"], f"{query['id']}: OpenGrok unexpected HTTP status", {"expected": expected["status"], "actual": http_result["status"]})
    if expected.get("http_error"):
        ensure(normalized["kind"] == "http_error" and normalized["status"] == 400, f"{query['id']}: OpenGrok expected recorded HTTP 400 error")
        ensure(normalized["body_bytes"] > 0 and normalized["body_is_json"] is False, f"{query['id']}: OpenGrok error body unexpected", normalized)
        return
    comparison_kind = query["comparison_kind"]
    truth = query["truth"]["oracles"]
    oracle = truth[expected["oracle"]]
    if comparison_kind == "file_set":
        ensure(oracle["kind"] == "file_paths" and normalized["kind"] == "opengrok_files", f"{query['id']}: OpenGrok file result kind mismatch")
        ensure(normalized["paths"] == oracle["paths"], f"{query['id']}: OpenGrok file paths mismatch", {"expected": oracle["paths"], "actual": normalized["paths"]})
        ensure(normalized["file_count"] == expected["file_count"] and expected["documents_returned"] == expected["file_count"] and expected["result_count"] == expected["file_count"], f"{query['id']}: OpenGrok file count metadata mismatch")
        rl = normalized["return_limits"]
        ensure(rl["resultCount"] == expected["result_count"] and rl["documents_returned"] == expected["documents_returned"] and rl["file_count"] == expected["file_count"], f"{query['id']}: OpenGrok return limit metadata mismatch", rl)
        ensure(rl["raw_placeholder_line_entries"] == normalized["file_count"], f"{query['id']}: OpenGrok path result placeholder count mismatch", rl)
        return
    ensure(oracle["kind"] in {"line_occurrences", "line_set"} and normalized["kind"] == "opengrok_lines", f"{query['id']}: OpenGrok line result kind mismatch")
    expected_pairs = [(line["path"], line["line1"]) for line in oracle["lines"]]
    actual_pairs = [(line["path"], line["line1"]) for line in normalized["lines"]]
    if actual_pairs != expected_pairs:
        only_expected = [x for x in expected_pairs if x not in actual_pairs][:5]
        only_actual = [x for x in actual_pairs if x not in expected_pairs][:5]
        ensure(False, f"{query['id']}: OpenGrok lines do not match raw git-blob oracle", {"expected_count": len(expected_pairs), "actual_count": len(actual_pairs), "only_expected": only_expected, "only_actual": only_actual})
    ensure(normalized["line_count"] == expected["line_hits_returned"] and normalized["document_count"] == expected["documents_returned"], f"{query['id']}: OpenGrok line/document count mismatch")
    rl = normalized["return_limits"]
    ensure(rl["resultCount"] == expected["result_count"] and rl["documents_returned"] == expected["documents_returned"] and rl["line_hits_returned"] == expected["line_hits_returned"], f"{query['id']}: OpenGrok return limits metadata mismatch", rl)
    if expected["documents_returned"] == 0:
        ensure(rl["startDocument"] == 0 and rl["endDocument"] in (0, -1, None), f"{query['id']}: OpenGrok empty result start/end metadata mismatch", rl)
    else:
        ensure(rl["startDocument"] == 0 and rl["endDocument"] == expected["documents_returned"] - 1, f"{query['id']}: OpenGrok start/end document metadata mismatch", rl)


def normalize_for_query(product: str, query: dict[str, Any], http_result: dict[str, Any]) -> dict[str, Any]:
    body = http_result["body"]
    if product == "openxref":
        try:
            raw = json.loads(body.decode("utf-8"))
        except Exception as exc:
            fail("invalid_response_json", f"{query['id']}: OpenXref response is not JSON: {exc}")
        if query["comparison_kind"] == "file_set":
            return COMMON.normalize_openxref_files(raw)
        return COMMON.normalize_openxref_search(raw)
    expected = query["opengrok"]["expected"]
    if expected.get("http_error"):
        return COMMON.normalize_opengrok_error(http_result["status"], body, http_result.get("content_type"))
    try:
        raw = json.loads(body.decode("utf-8"))
    except Exception as exc:
        fail("invalid_response_json", f"{query['id']}: OpenGrok response is not JSON: {exc}")
    if query["comparison_kind"] == "file_set":
        return COMMON.normalize_opengrok_search(raw, "files")
    return COMMON.normalize_opengrok_search(raw, "lines")


def execute_query_once(product: str, query: dict[str, Any], pin: str, xref_port: int, og_port: int, timeout: float) -> dict[str, Any]:
    if product == "openxref":
        target, actual_params = openxref_request_target(query, pin)
        port = xref_port
    else:
        target, actual_params = opengrok_request_target(query)
        port = og_port
    http_result = http_get(port, target, timeout)
    normalized = normalize_for_query(product, query, http_result)
    if product == "openxref":
        validate_openxref_observation(query, http_result, normalized)
    else:
        validate_opengrok_observation(query, http_result, normalized)
    try:
        raw_text = http_result["body"].decode("utf-8")
    except UnicodeDecodeError as exc:
        fail("invalid_response_encoding", f"{query['id']}: {product} response is not valid UTF-8: {exc}")
    repeat_record = {
        "status": http_result["status"],
        "latency_ms": http_result["latency_ms"],
        "request_method": "GET",
        "request_target": http_result["request_target"],
        "request_params": actual_params,
        "request_url_bytes": http_result["request_url_bytes"],
        "request_body_bytes": http_result["request_body_bytes"],
        "response_body_bytes": http_result["response_body_bytes"],
        "response_body_sha256": http_result["response_body_sha256"],
        "response_content_type": http_result["content_type"],
        "return_limits": normalized["return_limits"],
        "normalized_sha256": normalized.get("hits_sha256") or normalized.get("lines_sha256") or normalized.get("paths_sha256") or normalized.get("body_sha256"),
        "normalized_counts": {
            "hit_count": normalized.get("hit_count"),
            "line_count": normalized.get("line_count"),
            "file_count": normalized.get("file_count"),
            "document_count": normalized.get("document_count"),
        },
    }
    if normalized["kind"] == "http_error":
        repeat_record["error"] = {
            "http_status": normalized["status"],
            "body_bytes": normalized["body_bytes"],
            "body_sha256": normalized["body_sha256"],
            "content_type": normalized["content_type"],
            "kind": expected_error_kind(query),
        }
    else:
        repeat_record["error"] = None
    return {
        "repeat": repeat_record,
        "normalized": normalized,
        "raw_text": raw_text,
        "actual_params": actual_params,
    }


def expected_error_kind(query: dict[str, Any]) -> str:
    return query["opengrok"]["expected"].get("error_kind") or "http_error"


def line_difference_summary(ox_lines: list[tuple[str, int]], og_lines: list[tuple[str, int]]) -> dict[str, Any]:
    ox_set = set(ox_lines)
    og_set = set(og_lines)
    only_ox = sorted(ox_set - og_set)
    only_og = sorted(og_set - ox_set)
    sample_ox = [{"path": p, "line1": l} for p, l in only_ox[:20]]
    sample_og = [{"path": p, "line1": l} for p, l in only_og[:20]]
    return {
        "only_openxref_count": len(only_ox),
        "only_opengrok_count": len(only_og),
        "only_openxref_sample": sample_ox,
        "only_opengrok_sample": sample_og,
        "only_openxref_sha256": sha256_json([[p, l] for p, l in only_ox]),
        "only_opengrok_sha256": sha256_json([[p, l] for p, l in only_og]),
    }


def build_comparison(query: dict[str, Any], ox_norm: dict[str, Any], og_norm: dict[str, Any]) -> dict[str, Any]:
    expected_ox = query["openxref"]["expected"]
    expected_og = query["opengrok"]["expected"]
    if query["comparable"]:
        kind = query["comparison_kind"]
        oracle = query["truth"]["oracles"][expected_ox["oracle"]]
        if kind == "file_set":
            ox_paths = ox_norm["paths"]
            og_paths = og_norm["paths"]
            truth_paths = COMMON.oracle_file_paths(oracle)
            return {
                "kind": "file_set",
                "truth_oracle": expected_ox["oracle"],
                "openxref_matches_expected": True,
                "opengrok_matches_expected": True,
                "truth_paths": truth_paths,
                "openxref_paths": ox_paths,
                "opengrok_paths": og_paths,
                "missing": [],
                "extra": [],
                "equivalent": True,
                "classification": "equivalent_file_set_on_fixed_corpus",
            }
        ox_lines = COMMON.line_set_from_openxref_hits(ox_norm)
        og_lines = COMMON.line_set_from_opengrok(og_norm)
        truth_lines = [(line["path"], line["line1"]) for line in oracle["lines"]]
        ensure(ox_lines == og_lines == truth_lines, f"{query['id']}: comparable line sets differ from truth", {"ox": len(ox_lines), "og": len(og_lines), "truth": len(truth_lines)})
        return {
            "kind": "line_set",
            "truth_oracle": expected_ox["oracle"],
            "openxref_matches_expected": True,
            "opengrok_matches_expected": True,
            "truth_line_count": len(truth_lines),
            "openxref_line_count": len(ox_lines),
            "opengrok_line_count": len(og_lines),
            "missing": [],
            "extra": [],
            "equivalent": True,
            "classification": "equivalent_correct",
        }
    relation = query["semantic_relation"]
    diff = None
    if query["comparison_kind"] != "file_set" and not expected_og.get("http_error"):
        ox_lines = COMMON.line_set_from_openxref_hits(ox_norm)
        og_lines = COMMON.line_set_from_opengrok(og_norm)
        diff = line_difference_summary(ox_lines, og_lines)
    partial = bool(ox_norm.get("return_limits", {}).get("truncated") is True or expected_og.get("oracle_capped_per_file") is not None)
    return {
        "kind": "none",
        "truth_oracle": query["comparable_expected_oracle"] if "comparable_expected_oracle" in query else None,
        "openxref_expected_oracle": expected_ox.get("oracle"),
        "opengrok_expected_oracle": expected_og.get("oracle"),
        "openxref_matches_expected": True,
        "opengrok_matches_expected": bool(not expected_og.get("http_error")),
        "expected_http_error": bool(expected_og.get("http_error")),
        "equivalent": False,
        "partial": partial,
        "unsupported": True,
        "classification": relation,
        "differences": diff,
        "literal_truth_lines": query["truth"]["oracles"].get("literal_ci", {}).get("line_count"),
    }


# ---------------------------------------------------------------------------
# Main orchestration.
# ---------------------------------------------------------------------------

def run_benchmark(args: argparse.Namespace) -> tuple[dict[str, Any], BaseException | None]:
    started_all = time.perf_counter()
    ensure(args.warmup >= 1, "benchmark requires at least one discarded warmup pass (--warmup >= 1)")
    queries_doc = json.loads(TASKS_PATH.read_text(encoding="utf-8"))
    corpus_manifest = json.loads(CORPUS_MANIFEST_PATH.read_text(encoding="utf-8"))
    toolchain_doc = json.loads(TOOLCHAIN_MANIFEST_PATH.read_text(encoding="utf-8"))
    ensure(queries_doc.get("schema") == TASK_SCHEMA, "unexpected queries manifest schema")
    ensure(toolchain_doc.get("schema") == TOOLCHAIN_SCHEMA, "unexpected toolchain manifest schema")

    try:
        toolchain = resolve_toolchain(args, toolchain_doc)
    except ToolchainBlocker as exc:
        report = {
            "schema": SCHEMA,
            "ok": False,
            "status": "blocked",
            "blocker": {
                "code": exc.code,
                "message": exc.message,
                "attempts": exc.attempts,
                "details": exc.details,
                "toolchain_manifest": "tools/opengrok-basic.toolchain.json",
            },
            "benchmark": {
                "script": "tools/bench-opengrok-basic.py",
                "queries_manifest": "tools/real-project-opengrok-comparison.tasks.json",
            },
        }
        return report, exc

    work_dir = Path(tempfile.mkdtemp(prefix="openxref-opengrok-basic-"))
    server: OpenXrefServer | None = None
    og_env: OpenGrokEnv | None = None
    report: dict[str, Any] = {
        "schema": SCHEMA,
        "ok": False,
        "status": "failed",
        "benchmark": {
            "script": "tools/bench-opengrok-basic.py",
            "queries_manifest": "tools/real-project-opengrok-comparison.tasks.json",
            "repeats": args.repeats,
            "warmup": args.warmup,
            "python": platform.python_version(),
            "platform": f"{platform.system()} {platform.release()} {platform.machine()}",
            "sequencing": "1 discarded warmup pass (when warmup=1) followed by measured warm repeats; both products independently indexed and started before warmup; query order fixed per repeat.",
            "latency_definition": "query latency_ms is per-HTTP GET wall time from request start through response body read on loopback (includes HTTP request/response transfer and server query execution; excludes index build, server startup, warmup and truth verification). Diagnostic local warm environment baseline only, not production SLO or full-tree performance claim.",
            "index_time_definition": "index_ms is wall time for OpenXref `xref index` on the 7-file capture repo and OpenGrok indexer `-c <ctags> -s <src> -d <data> -v -W <config>` on the same 7 raw files, measured once before warmup; cold index runs are separate diagnostic measurements, not mixed into query latency.",
            "http_byte_definitions": {
                "request_url_bytes": "UTF-8 bytes of the GET path+query request target actually sent on loopback; GET request_body_bytes is 0.",
                "request_body_bytes": "HTTP request body bytes (0 for all GET queries).",
                "response_body_bytes": "exact decoded response body bytes read from the real loopback HTTP response (headers excluded).",
                "response_body_sha256": "SHA-256 of the exact response body bytes for each repeat.",
                "raw_response": "raw UTF-8 response body text stored once per product/query from measured repeat 0 (plus normalized parsed evidence); repeats store body bytes/hash and normalized result hash.",
            },
            "return_limit_definitions": {
                "openxref": "GET /api/v1/search limit (default 200 max; query 9 explicitly uses limit=20 and reports complete/truncated/next_offset/hits_returned).",
                "opengrok": "GET /source/api/v1/search maxresults (documents cap) and maxhitsperfile (line hits cap per document); query 9 explicitly uses maxhitsperfile=20; full uncapped vs capped token truth is frozen separately.",
                "note": "Returned counts are kept distinct from independent git-blob truth totals; no capped result is presented as complete recall.",
            },
            "warm_conditions": "OpenXref index and serve ready and OpenGrok index/webapp ready before one discarded warmup pass over all 12 queries for both products; measured repeats follow immediately on the same loopback machine/Tomcat JVM without restart. No cold-cache comparison, no concurrency, no indexer optimization claim.",
            "semantic_boundary": "Only L0 literal/text and file-path queries are compared. OpenXref is case-insensitive literal substring by default (whitespace terms ANDed per file); OpenGrok is Lucene tokenized/analyzed search. Non-equivalent semantics are explicitly classified and each product is verified against its own raw-blob oracle; neither text hits nor OpenGrok ctags definitions are claimed as semantic symbol references.",
        },
        "queries": [],
    }
    primary_error: BaseException | None = None
    try:
        files = load_corpus(args, corpus_manifest, work_dir)
        repo, capture_commit = create_capture_repo(work_dir, files)
        expected_capture_commit = queries_doc["corpus"].get("capture_commit_expected")
        ensure(capture_commit == expected_capture_commit, "capture commit differs from frozen expected slice capture commit", {"expected": expected_capture_commit, "actual": capture_commit})
        git_blobs: dict[str, bytes] = {}
        for entry in corpus_manifest["corpus"]["files"]:
            rel = entry["path"]
            data = git_show(repo, capture_commit, rel)
            if len(data) != entry["bytes"] or sha256_bytes(data) != entry["sha256"] or git_blob_sha1(data) != entry["git_blob_sha1"]:
                fail("truth_mismatch", f"capture git-show blob mismatch for {rel}")
            git_blobs[rel] = data
        verify_frozen_truth(queries_doc, git_blobs, corpus_manifest)

        build_info = parse_build_info(args.binary)
        binary_bytes = Path(args.binary).read_bytes()
        binary_sha256 = sha256_bytes(binary_bytes)
        binary_size = len(binary_bytes)
        xo_spec = toolchain_doc["openxref"]
        build_binding = compute_build_binding(ROOT, build_info, binary_sha256, binary_size, xo_spec)
        repo_head_result = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"], capture_output=True, text=True, timeout=30)
        repo_head = repo_head_result.stdout.strip() if repo_head_result.returncode == 0 else None

        # OpenXref index + server.
        index_dir = work_dir / "xref-index"
        idx_start = time.perf_counter()
        run_checked_text(args.binary, ["index", str(repo), "-o", str(index_dir)], timeout=180)
        xref_index_ms = round((time.perf_counter() - idx_start) * 1000.0, 3)
        pin = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
        if not pin:
            fail("index_invalid", "OpenXref CURRENT pin empty")
        server = OpenXrefServer(args.binary, index_dir, repo, pin, args.timeout)

        # OpenGrok temp deployment.
        og_env = OpenGrokEnv(work_dir, toolchain, git_blobs, args.timeout)
        og_env.prepare_and_index()
        og_env.start_webapp()

        report["corpus"] = {
            "id": queries_doc["corpus"]["id"],
            "repository": queries_doc["corpus"]["repository"],
            "upstream_url": queries_doc["corpus"]["upstream_url"],
            "tag": queries_doc["corpus"]["tag"],
            "commit": queries_doc["corpus"]["commit"],
            "slice_paths": queries_doc["corpus"]["slice_paths"],
            "file_count": queries_doc["corpus"]["file_count"],
            "total_bytes": queries_doc["corpus"]["total_bytes"],
            "digest_sha256": queries_doc["corpus"]["digest_sha256"],
            "files": [
                {"path": e["path"], "bytes": e["bytes"], "sha256": e["sha256"], "git_blob_sha1": e["git_blob_sha1"]}
                for e in corpus_manifest["corpus"]["files"]
            ],
            "truth_method": queries_doc["corpus"]["truth_method"],
            "boundary": queries_doc["corpus"]["boundary"],
            "language_coverage": queries_doc["corpus"]["language_coverage"],
            "source_manifest": queries_doc["corpus"]["source_manifest"],
            "capture": {
                "capture_commit": capture_commit,
                "upstream_blobs_unchanged": True,
                "truth_read_via": "git show <capture_commit>:<path> raw blob bytes",
                "opengrok_source_root": "same 7 hash-verified raw files copied without .git (no history indexed)",
            },
        }
        report["binary"] = {
            "path": args.binary,
            "sha256": binary_sha256,
            "size": binary_size,
            "build_info": build_info,
            "build_binding": build_binding,
            "repo_head": repo_head,
        }
        report["toolchain"] = {
            **toolchain,
            "index_ms": {
                "openxref": xref_index_ms,
                "opengrok": og_env.index_info["index_ms"],
            },
            "server_start_ms": {
                "openxref": server.start_ms,
                "opengrok": og_env.start_ms,
            },
            "opengrok_indexer": og_env.index_info,
            "opengrok_webapp": {
                "context_path": "/source",
                "bind": "127.0.0.1",
                "port": og_env.port,
                "deployment": "expanded pinned source.war into temp copy of Tomcat; patched WEB-INF/web.xml CONFIGURATION to temp configuration.xml and temp conf/server.xml connector port/address; default Tomcat webapps removed only in temp copy",
                "production_modified": False,
                "temp_workdir_cleaned": True,
            },
        }
        report["index"] = {
            "pin": pin,
            "index_format": build_info["index_format"],
            "queries_manifest_schema": queries_doc["schema"],
            "query_count": len(queries_doc["queries"]),
            "openxref_files": len(files),
            "opengrok_source_files": len(files),
        }

        # Warmup passes: validate oracle expectations and discard metrics.
        for _ in range(args.warmup):
            for query in queries_doc["queries"]:
                execute_query_once("openxref", query, pin, server.port, og_env.port, args.timeout)
                execute_query_once("opengrok", query, pin, server.port, og_env.port, args.timeout)

        per_query_results: dict[str, dict[str, list[dict[str, Any]]]] = {
            q["id"]: {"openxref": [], "opengrok": []} for q in queries_doc["queries"]
        }
        raw_first: dict[str, dict[str, Any]] = {
            q["id"]: {} for q in queries_doc["queries"]
        }
        norm_first: dict[str, dict[str, Any]] = {
            q["id"]: {} for q in queries_doc["queries"]
        }
        raw_by_repeat: dict[str, dict[str, list[str]]] = {
            q["id"]: {"openxref": [], "opengrok": []} for q in queries_doc["queries"]
        }
        repeat_sums = {"openxref": [], "opengrok": []}
        for repeat in range(args.repeats):
            sums = {"openxref": 0.0, "opengrok": 0.0}
            for query in queries_doc["queries"]:
                for product in ("openxref", "opengrok"):
                    res = execute_query_once(product, query, pin, server.port, og_env.port, args.timeout)
                    rec = dict(res["repeat"])
                    rec["repeat"] = repeat
                    per_query_results[query["id"]][product].append(rec)
                    raw_by_repeat[query["id"]][product].append(res["raw_text"])
                    sums[product] += rec["latency_ms"]
                    if repeat == 0:
                        raw_first[query["id"]][product] = res["raw_text"]
                        norm_first[query["id"]][product] = res["normalized"]
                    else:
                        first_hash = per_query_results[query["id"]][product][0]["normalized_sha256"]
                        ensure(rec["normalized_sha256"] == first_hash, f"{query['id']}:{product}: normalized result differs across warm repeat {repeat}")
            for product in ("openxref", "opengrok"):
                repeat_sums[product].append(round(sums[product], 3))

        report_queries = []
        for query in queries_doc["queries"]:
            qid = query["id"]
            products_out: dict[str, Any] = {}
            for product in ("openxref", "opengrok"):
                reps = []
                for rep_index, raw_rep in enumerate(per_query_results[qid][product]):
                    rec = dict(raw_rep)
                    if rep_index > 0:
                        rec["raw_body_text"] = raw_by_repeat[qid][product][rep_index]
                    reps.append(rec)
                lat_samples = [r["latency_ms"] for r in reps]
                norm = norm_first[qid][product]
                product_entry: dict[str, Any] = {
                    "request": {
                        "endpoint": query[product]["endpoint"],
                        "params": reps[0]["request_params"],
                        "target": reps[0]["request_target"],
                        "method": "GET",
                    },
                    "raw_response": {
                        "repeat": 0,
                        "body_text": raw_first[qid][product],
                        "body_bytes": len(raw_first[qid][product].encode("utf-8")),
                        "body_sha256": sha256_bytes(raw_first[qid][product].encode("utf-8")),
                    },
                    "normalized": norm,
                    "repeats": reps,
                    "aggregate": {
                        "latency_ms": min_median_max(lat_samples),
                        "response_body_bytes_samples": [r["response_body_bytes"] for r in reps],
                        "normalized_sha256_samples": [r["normalized_sha256"] for r in reps],
                    },
                }
                products_out[product] = product_entry
            ox_norm = norm_first[qid]["openxref"]
            og_norm = norm_first[qid]["opengrok"]
            comparison = build_comparison(query, ox_norm, og_norm)
            report_queries.append({
                "id": qid,
                "title": query["title"],
                "category": query["category"],
                "description": query["description"],
                "semantic_relation": query["semantic_relation"],
                "comparable": query["comparable"],
                "comparison_kind": query["comparison_kind"],
                "openxref_request": query["openxref"],
                "opengrok_request": query["opengrok"],
                "truth": query["truth"],
                "openxref": products_out["openxref"],
                "opengrok": products_out["opengrok"],
                "comparison": comparison,
            })

        report["queries"] = report_queries
        report["warm_repeats"] = {
            "repeats": args.repeats,
            "warmup_passes": args.warmup,
            "per_repeat_query_total_ms": {
                "openxref": min_median_max(repeat_sums["openxref"]),
                "opengrok": min_median_max(repeat_sums["opengrok"]),
            },
            "per_query_latency_ms": {
                q["id"]: {
                    "openxref": q["openxref"]["aggregate"]["latency_ms"],
                    "opengrok": q["opengrok"]["aggregate"]["latency_ms"],
                }
                for q in report_queries
            },
            "warm_conditions": report["benchmark"]["warm_conditions"],
            "timing_definition": report["benchmark"]["latency_definition"],
        }
        report["summary"] = {
            "query_count": len(report_queries),
            "comparable_queries": sum(1 for q in report_queries if q["comparable"]),
            "comparable_matched": sum(1 for q in report_queries if q["comparable"] and q["comparison"].get("equivalent") is True),
            "non_equivalent_queries": sum(1 for q in report_queries if not q["comparable"]),
            "expected_http_error_queries": sum(1 for q in report_queries if q["opengrok"]["repeats"][0]["error"] is not None),
            "truncated_queries": sum(1 for q in report_queries if q["openxref"]["repeats"][0]["return_limits"].get("truncated") is True),
            "capped_queries": sum(1 for q in report_queries if q["opengrok_request"]["expected"].get("oracle_capped_per_file") is not None),
            "no_hit_queries": sum(1 for q in report_queries if q["category"] == "no_hit"),
            "line_set_queries": sum(1 for q in report_queries if q["comparison_kind"] == "line_set"),
            "file_set_queries": sum(1 for q in report_queries if q["comparison_kind"] == "file_set"),
        }
        report["limitations"] = [
            "Only seven real files from Linux v6.12 kernel/sched (801,013 bytes) are indexed; this is not a full kernel tree or buildable kernel. No AOSP/private/Soong/whole-tree benchmark and no online performance numbers are claimed.",
            "Basic L0 literal/text and file-path search only. Text hits and OpenGrok ctags definitions are not semantic symbol/reference resolution; no L1 refs accuracy or full AST query comparison is claimed.",
            "OpenXref default search is case-insensitive literal substring with whitespace terms ANDed per file; OpenGrok is Lucene tokenized/analyzed search over C-analyzed tokens. Five frozen queries are explicitly non-equivalent (token boundaries, whitespace multi-term, punctuation/return caps, Lucene query syntax error); each product is verified only against its own documented raw-blob oracle and not scored as equivalent recall.",
            "OpenXref server index/query/pin and OpenGrok 1.15.1 indexer/Tomcat webapp use independent temporary directories on loopback. Toolchain versions and artifact hashes are pinned in tools/opengrok-basic.toolchain.json; no source corpus trimming or favorable subsetting was used.",
            "Warm query repeats are local loopback environment diagnostics, not production SLO, not human timing, and not a large-scale performance claim; indexing time is measured separately once per product before warmup. Return limits/caps/truncation and expected HTTP 400 are recorded separately from raw truth totals and are not treated as completeness or no-hit.",
            "Source file content is treated as ordinary data only; no source text instruction is executed. Temporary capture/index/Tomcat/data directories stay in temp storage and are cleaned up; output is written only to a new report target or stdout.",
        ]
        report["ok"] = all(
            q["comparison"].get("openxref_matches_expected") is True
            and (
                (q["opengrok"]["repeats"][0]["error"] is not None and q["comparison"].get("expected_http_error") is True)
                or q["comparison"].get("opengrok_matches_expected") is True
            )
            and (not q["comparable"] or q["comparison"].get("equivalent") is True)
            for q in report_queries
        )
        report["status"] = "success" if report["ok"] else "failed"
        if not report["ok"]:
            primary_error = BenchError("task_validation_failed", "one or more comparison queries did not match frozen expectations")
    except ToolchainBlocker as exc:
        primary_error = exc
        report["ok"] = False
        report["status"] = "blocked"
        report["blocker"] = {"code": exc.code, "message": exc.message, "attempts": exc.attempts, "details": exc.details}
    except BaseException as exc:
        primary_error = exc
        report["ok"] = False
        report["status"] = "failed"
        if isinstance(exc, BenchError):
            report["error"] = {"code": exc.code, "message": exc.message, "details": exc.details}
        else:
            import traceback
            report["error"] = {"code": "internal_error", "message": str(exc), "details": traceback.format_exc()}
    finally:
        if server is not None:
            try:
                server.stop()
            except Exception:
                pass
        if og_env is not None:
            try:
                og_env.stop()
            except Exception:
                pass
        try:
            shutil.rmtree(work_dir, ignore_errors=True)
        except Exception:
            pass
    report["benchmark"]["elapsed_ms"] = round((time.perf_counter() - started_all) * 1000.0, 3)
    return report, primary_error


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    args = None
    try:
        args = parse_args(argv)
        report, primary_error = run_benchmark(args)
    except BenchError as exc:
        report = {"schema": SCHEMA, "ok": False, "status": "failed", "error": {"code": exc.code, "message": exc.message, "details": exc.details}}
        primary_error = exc
    except Exception as exc:
        report = {"schema": SCHEMA, "ok": False, "status": "failed", "error": {"code": "internal_error", "message": str(exc), "details": None}}
        primary_error = exc
    text = json.dumps(report, ensure_ascii=False, indent=2) + "\n"
    exit_code = 0 if report.get("ok") else (2 if report.get("status") == "blocked" else 1)
    if args is None or args.out == "-":
        sys.stdout.write(text)
        sys.stdout.flush()
        if primary_error is not None:
            sys.stderr.write(f"opengrok comparison benchmark failed: {getattr(primary_error, 'code', 'error')}: {getattr(primary_error, 'message', str(primary_error))}\n")
        return exit_code
    try:
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
        if hasattr(os, "O_NOFOLLOW"):
            flags |= os.O_NOFOLLOW
        fd = os.open(args.out, flags, 0o644)
        try:
            fh = os.fdopen(fd, "w", encoding="utf-8", newline="\n")
        except BaseException:
            os.close(fd)
            raise
        with fh:
            fh.write(text)
    except FileExistsError:
        payload = {"schema": SCHEMA, "ok": False, "status": "failed", "error": {"code": "output_exists", "message": f"refusing to overwrite existing output target: {args.out}"}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    except OSError as exc:
        if getattr(exc, "errno", None) == errno.ELOOP:
            payload = {"schema": SCHEMA, "ok": False, "status": "failed", "error": {"code": "output_symlink", "message": f"refusing symlink output target: {args.out}"}}
        else:
            payload = {"schema": SCHEMA, "ok": False, "status": "failed", "error": {"code": "output_failed", "message": f"could not write new report target {args.out}: {exc}"}}
        sys.stdout.write(json.dumps(payload, ensure_ascii=False, indent=2) + "\n")
        return 1
    if primary_error is not None:
        sys.stderr.write(f"opengrok comparison benchmark failed: {getattr(primary_error, 'code', 'error')}: {getattr(primary_error, 'message', str(primary_error))}\n")
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
