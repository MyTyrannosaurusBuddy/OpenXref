#!/usr/bin/env python3
"""Reproducible small-corpus mixed add/delete/rename semantic benchmark (#32).

Reuses the existing scale harness helpers for environment/tool discovery,
measured child-process wall/peak-RSS, manifest/index fields, disk bytes and
logical SQLite digests. Builds a deterministic initial corpus, applies a fixed
mixed add/delete/rename mutation, then compares:
  - incremental rebuild over the retained index (old generation kept);
  - clean rebuild from an empty output directory on the same final source tree.

An independent golden JSON lists expected removed/added/old paths, search and
point-xref results, old-generation readability, and the expected extractor /
index format versions. The old pinned generation is read through a temporary
`xref serve --snapshot <old>` loopback process after the mutation build.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import re
import shutil
import socket
import sqlite3
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

TOOL = "tools/bench-incremental-semantics.py"
GENERATOR_VERSION = 1
DEFAULT_SEED = 20261218
DEFAULT_GOLDEN = Path(__file__).resolve().parent.parent / "docs" / "data" / "incremental-mutations.golden.json"
BASE_MOD_FILES = 10
IGNORED_GENERATION_SIDECARS = ("index.sqlite-wal", "index.sqlite-shm")


def load_bench_scale():
    path = Path(__file__).with_name("bench-scale.py")
    spec = importlib.util.spec_from_file_location("openxref_bench_scale", path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {path}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


BS = load_bench_scale()

KEEP_PATH = "src/keep.c"
KEEP_CONTENT = (
    "int mutation_keep_symbol(void) { return 1; }\n"
    "int keep_caller(void) { return mutation_keep_symbol(); }\n"
)

DELETE_FILES = {
    "src/delete_a.c": (
        "int mutation_deleted_a(void) { return 2; }\n"
        "int deleted_a_caller(void) { return mutation_deleted_a(); }\n"
    ),
    "src/delete_b.c": (
        "int mutation_deleted_b(void) { return 3; }\n"
        "int deleted_b_caller(void) { return mutation_deleted_b(); }\n"
    ),
}

RENAME_FILES = [
    (
        "src/rename_before_a.c",
        "src/rename_after_a.c",
        "int mutation_rename_a(void) { return 4; }\n"
        "int rename_a_caller(void) { return mutation_rename_a(); }\n",
    ),
    (
        "src/rename_before_b.c",
        "src/rename_after_b.c",
        "int mutation_rename_b(void) { return 5; }\n"
        "int rename_b_caller(void) { return mutation_rename_b(); }\n",
    ),
]

ADDED_FILES = {
    "src/added_a.c": (
        "int mutation_added_a(void) { return 6; }\n"
        "int added_a_caller(void) { return mutation_added_a(); }\n"
    ),
    "src/added_b.c": (
        "int mutation_added_b(void) { return 7; }\n"
        "int added_b_caller(void) { return mutation_added_b(); }\n"
    ),
}


def mod_path(index: int) -> str:
    return f"src/mod_{index:02d}.c"


def mod_content(index: int, seed: int) -> str:
    digest = hashlib.sha256(f"{seed}:{index}".encode("utf-8")).digest()
    value = int.from_bytes(digest[:4], "little") % 97
    return (
        f"/* incremental mutation fixture seed={seed} index={index} */\n"
        f"int mutation_base_{index:02d}(void) {{ return {value}; }}\n"
        f"int mutation_base_caller_{index:02d}(void) {{ return mutation_base_{index:02d}(); }}\n"
    )


def initial_fixture(seed: int) -> dict[str, str]:
    files: dict[str, str] = {}
    for index in range(BASE_MOD_FILES):
        files[mod_path(index)] = mod_content(index, seed)
    files[KEEP_PATH] = KEEP_CONTENT
    for path, content in DELETE_FILES.items():
        files[path] = content
    for old_path, _new_path, content in RENAME_FILES:
        files[old_path] = content
    return files


def mutation_operations() -> list[dict]:
    operations: list[dict] = []
    for path in sorted(ADDED_FILES):
        operations.append({"op": "add", "path": path})
    for path in sorted(DELETE_FILES):
        operations.append({"op": "delete", "path": path})
    for old_path, new_path, _content in RENAME_FILES:
        operations.append({"op": "rename", "old_path": old_path, "new_path": new_path})
    return operations


def write_initial_corpus(root: Path, seed: int) -> dict:
    root.mkdir(parents=True, exist_ok=True)
    files = initial_fixture(seed)
    for rel, content in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
    return corpus_digest(root)


def apply_mutations(root: Path) -> dict:
    deleted: list[str] = []
    for path in sorted(DELETE_FILES):
        (root / path).unlink()
        deleted.append(path)
    renamed: list[dict] = []
    for old_path, new_path, _content in RENAME_FILES:
        new_full = root / new_path
        new_full.parent.mkdir(parents=True, exist_ok=True)
        (root / old_path).rename(new_full)
        renamed.append({"old_path": old_path, "new_path": new_path})
    added: list[str] = []
    for path, content in sorted(ADDED_FILES.items()):
        full = root / path
        full.parent.mkdir(parents=True, exist_ok=True)
        full.write_text(content, encoding="utf-8")
        added.append(path)
    return {
        "deleted_files": deleted,
        "added_files": added,
        "renamed_files": renamed,
        "operations": mutation_operations(),
        "corpus": corpus_digest(root),
    }


def corpus_digest(root: Path) -> dict:
    paths: list[str] = []
    digest = hashlib.sha256()
    total_bytes = 0
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        rel = path.relative_to(root).as_posix()
        data = path.read_bytes()
        paths.append(rel)
        total_bytes += len(data)
        digest.update(rel.encode("utf-8"))
        digest.update(b"\0")
        digest.update(hashlib.sha256(data).digest())
        digest.update(b"\n")
    return {
        "files": len(paths),
        "bytes": total_bytes,
        "digest_sha256": digest.hexdigest(),
        "paths": paths,
    }


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def directory_digest(root: Path, ignore_names: tuple[str, ...] = ()) -> str:
    digest = hashlib.sha256()
    ignored = set(ignore_names)
    for path in sorted(entry for entry in root.rglob("*") if entry.is_file()):
        if path.name in ignored:
            continue
        rel = path.relative_to(root).as_posix()
        digest.update(rel.encode("utf-8"))
        digest.update(b"\0")
        digest.update(bytes.fromhex(sha256_file(path)))
        digest.update(b"\n")
    return digest.hexdigest()


def generation_payload_digest(root: Path) -> str:
    return directory_digest(root, IGNORED_GENERATION_SIDECARS)


def index_manifest_path(index: Path, generation: str) -> Path:
    return index / "generations" / generation / "manifest.json"


def sqlite_file_paths(index: Path, generation: str) -> list[str]:
    db = index / "generations" / generation / "index.sqlite"
    conn = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    try:
        return [row[0] for row in conn.execute("SELECT path FROM files ORDER BY path")]
    finally:
        conn.close()


def facts_from_stdout(stdout: str) -> dict | None:
    line = next(
        (line.strip() for line in stdout.splitlines() if line.strip().startswith("facts:")),
        None,
    )
    return BS.parse_facts(line) if line else None


def phase_summary(command_result: dict, stdout: str) -> dict:
    out = {key: value for key, value in command_result.items() if key not in ("stdout", "stderr")}
    out["facts"] = facts_from_stdout(stdout)
    return out


def _count_map_sum(mapping: object, label: str) -> int:
    if not isinstance(mapping, dict) or not mapping:
        raise ValueError(f"{label} must be a non-empty object")
    total = 0
    for key, value in mapping.items():
        if not isinstance(key, str) or not isinstance(value, int):
            raise ValueError(f"{label} must map strings to integers")
        total += value
    return total


def _validate_delta_counts(
    old: object, new: object, delta: object, label: str
) -> tuple[int, int, int]:
    old_sum = _count_map_sum(old, f"{label}.old")
    new_sum = _count_map_sum(new, f"{label}.new")
    delta_sum = _count_map_sum(delta, f"{label}.delta")
    old_map, new_map, delta_map = old, new, delta
    assert isinstance(old_map, dict) and isinstance(new_map, dict) and isinstance(delta_map, dict)
    if set(old_map) != set(new_map) or set(old_map) != set(delta_map):
        raise ValueError(f"{label} keys differ across old/new/delta")
    for key in sorted(old_map):
        if new_map[key] - old_map[key] != delta_map[key]:
            raise ValueError(f"{label} delta mismatch for {key}")
    return old_sum, new_sum, delta_sum


def validate_extractor_bump(bump: object) -> None:
    if not isinstance(bump, dict):
        raise ValueError("golden extractor_bump must be an object")
    required = (
        "from",
        "to",
        "verification_generation",
        "corpus",
        "commit",
        "reason",
        "symbols",
        "refs",
    )
    for key in required:
        if key not in bump:
            raise ValueError(f"golden extractor_bump missing {key}")
    from_side = bump["from"]
    to_side = bump["to"]
    verification = bump["verification_generation"]
    if not all(isinstance(item, dict) for item in (from_side, to_side, verification)):
        raise ValueError("golden extractor_bump from/to/verification_generation must be objects")
    from_version = from_side.get("extractor_version")
    to_version = to_side.get("extractor_version")
    if not isinstance(from_version, int) or not isinstance(to_version, int):
        raise ValueError("golden extractor_bump versions must be integers")
    if to_version <= from_version:
        raise ValueError("golden extractor_bump must advance extractor_version")
    for side, label in ((from_side, "from"), (to_side, "to")):
        if not isinstance(side.get("index_format"), int):
            raise ValueError(f"golden extractor_bump {label}.index_format must be an integer")
        if not isinstance(side.get("generation"), str) or not side["generation"]:
            raise ValueError(f"golden extractor_bump {label}.generation must be non-empty")
    if verification.get("extractor_version") != to_version:
        raise ValueError("golden extractor_bump verification_generation must match target extractor")
    if not isinstance(verification.get("index_format"), int):
        raise ValueError("golden extractor_bump verification_generation.index_format must be an integer")
    if not isinstance(verification.get("generation"), str) or not verification["generation"]:
        raise ValueError("golden extractor_bump verification_generation.generation must be non-empty")
    if not isinstance(verification.get("symbols"), int) or not isinstance(
        verification.get("refs"), int
    ):
        raise ValueError("golden extractor_bump verification_generation counts must be integers")

    corpus = bump["corpus"]
    if not isinstance(corpus, dict):
        raise ValueError("golden extractor_bump corpus must be an object")
    source_commit = corpus.get("source_commit")
    if not isinstance(source_commit, str) or not re.fullmatch(r"[0-9a-f]{40,64}", source_commit):
        raise ValueError("golden extractor_bump corpus.source_commit must be a full Git commit")
    if not isinstance(corpus.get("files"), int) or corpus["files"] <= 0:
        raise ValueError("golden extractor_bump corpus.files must be positive")
    commit = bump["commit"]
    if not isinstance(commit, str) or not re.fullmatch(r"[0-9a-f]{40,64}", commit):
        raise ValueError("golden extractor_bump commit must be a full Git commit")
    reason = bump["reason"]
    if not isinstance(reason, str) or len(reason.strip()) < 20:
        raise ValueError("golden extractor_bump reason must be a meaningful explanation")

    symbols = bump["symbols"]
    if not isinstance(symbols, dict):
        raise ValueError("golden extractor_bump symbols must be an object")
    old_symbols, new_symbols, delta_symbols = _validate_delta_counts(
        symbols.get("old_by_kind"),
        symbols.get("new_by_kind"),
        symbols.get("delta_by_kind"),
        "symbols",
    )
    for key, expected in (
        ("old_total", old_symbols),
        ("new_total", new_symbols),
        ("delta_total", delta_symbols),
    ):
        if symbols.get(key) != expected:
            raise ValueError(f"golden extractor_bump symbols.{key} != computed {expected}")

    refs = bump["refs"]
    if not isinstance(refs, dict):
        raise ValueError("golden extractor_bump refs must be an object")
    old_refs, new_refs, delta_refs = _validate_delta_counts(
        refs.get("old_by_status"),
        refs.get("new_by_status"),
        refs.get("delta_by_status"),
        "refs",
    )
    for key, expected in (
        ("old_total", old_refs),
        ("new_total", new_refs),
        ("delta_total", delta_refs),
    ):
        if refs.get(key) != expected:
            raise ValueError(f"golden extractor_bump refs.{key} != computed {expected}")
    old_matrix = refs.get("old_by_kind_status")
    new_matrix = refs.get("new_by_kind_status")
    delta_matrix = refs.get("delta_by_kind_status")
    if not all(isinstance(item, dict) and item for item in (old_matrix, new_matrix, delta_matrix)):
        raise ValueError("golden extractor_bump refs kind/status matrices must be non-empty objects")
    if set(old_matrix) != set(new_matrix) or set(old_matrix) != set(delta_matrix):
        raise ValueError("golden extractor_bump refs kind/status matrix kinds differ")
    old_status_totals: dict[str, int] = {}
    new_status_totals: dict[str, int] = {}
    delta_status_totals: dict[str, int] = {}
    for kind in sorted(old_matrix):
        kind_old, kind_new, kind_delta = _validate_delta_counts(
            old_matrix[kind],
            new_matrix[kind],
            delta_matrix[kind],
            f"refs.kind_status.{kind}",
        )
        if kind_delta != kind_new - kind_old:
            raise ValueError(f"golden extractor_bump refs kind total mismatch for {kind}")
        for status, count in old_matrix[kind].items():
            old_status_totals[status] = old_status_totals.get(status, 0) + count
        for status, count in new_matrix[kind].items():
            new_status_totals[status] = new_status_totals.get(status, 0) + count
        for status, count in delta_matrix[kind].items():
            delta_status_totals[status] = delta_status_totals.get(status, 0) + count
    if old_status_totals != refs["old_by_status"]:
        raise ValueError("golden extractor_bump refs matrix old status totals mismatch")
    if new_status_totals != refs["new_by_status"]:
        raise ValueError("golden extractor_bump refs matrix new status totals mismatch")
    if delta_status_totals != refs["delta_by_status"]:
        raise ValueError("golden extractor_bump refs matrix delta status totals mismatch")
    if verification["symbols"] != new_symbols or verification["refs"] != new_refs:
        raise ValueError(
            "golden extractor_bump verification_generation counts must match target totals"
        )


def check_golden_shape(golden: dict) -> None:
    if golden.get("schema_version") != 1:
        raise ValueError("golden schema_version must be 1")
    if golden.get("kind") != "openxref-incremental-mutations-golden":
        raise ValueError("golden kind mismatch")
    for key in (
        "generator",
        "expected_versions",
        "expected_files",
        "queries",
        "point_xrefs",
        "old_generation",
        "extractor_bump",
    ):
        if key not in golden:
            raise ValueError(f"golden missing {key}")
    validate_extractor_bump(golden["extractor_bump"])


def normalize_query_payload(payload: dict) -> dict:
    out = dict(payload)
    out.pop("snapshot_id", None)
    out.pop("generation", None)
    return out


def summarize_search(payload: dict) -> dict:
    hits = payload.get("hits") if isinstance(payload.get("hits"), list) else []
    paths = sorted(
        {hit.get("path") for hit in hits if isinstance(hit, dict) and isinstance(hit.get("path"), str)}
    )
    return {
        "hit_count": len(hits),
        "paths": paths,
        "complete": payload.get("complete"),
        "truncated": payload.get("truncated"),
    }


def check_search_summary(summary: dict, spec: dict) -> list[str]:
    errors: list[str] = []
    if summary["paths"] != spec.get("expected_paths", []):
        errors.append(
            f"paths {summary['paths']} != expected {spec.get('expected_paths', [])}"
        )
    if "expected_hit_count" in spec and summary["hit_count"] != spec["expected_hit_count"]:
        errors.append(
            f"hit_count {summary['hit_count']} != expected {spec['expected_hit_count']}"
        )
    if spec.get("expected_complete") is not None and summary["complete"] != spec["expected_complete"]:
        errors.append(
            f"complete {summary['complete']} != expected {spec['expected_complete']}"
        )
    return errors


def point_definitions(payload: dict) -> list[dict]:
    definitions: list[dict] = []
    for target in payload.get("targets", []):
        if not isinstance(target, dict):
            continue
        definition = target.get("definition")
        if isinstance(definition, dict):
            definitions.append(
                {
                    "target_name": target.get("name"),
                    "target_kind": target.get("kind"),
                    "path": definition.get("path"),
                    "start_line": definition.get("start_line"),
                    "start_character": definition.get("start_character"),
                }
            )
    return definitions


def check_point_payload(payload: dict, spec: dict) -> list[str]:
    errors: list[str] = []
    if payload.get("status") != spec["expected_status"]:
        errors.append(
            f"status {payload.get('status')!r} != expected {spec['expected_status']!r}"
        )
    matching = [
        item
        for item in point_definitions(payload)
        if item["target_name"] == spec["symbol"]
        and item["path"] == spec["expected_definition_path"]
    ]
    if not matching:
        errors.append(
            f"no resolved definition target {spec['symbol']} at {spec['expected_definition_path']}; "
            f"got {point_definitions(payload)}"
        )
    expected_line = spec.get("expected_definition_line")
    if expected_line is not None and matching and not any(
        item["start_line"] == expected_line for item in matching
    ):
        errors.append(
            f"definition start_line {[item['start_line'] for item in matching]} != expected {expected_line}"
        )
    return errors


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def http_json(port: int, path: str) -> tuple[int, dict]:
    url = f"http://127.0.0.1:{port}{path}"
    try:
        with urllib.request.urlopen(url, timeout=10) as response:
            status = response.status
            payload = json.loads(response.read().decode("utf-8"))
        if not isinstance(payload, dict):
            payload = {"error": f"expected JSON object, got {type(payload).__name__}"}
        return status, payload
    except urllib.error.HTTPError as error:
        body = error.read().decode("utf-8", errors="replace")
        try:
            payload = json.loads(body)
        except json.JSONDecodeError:
            payload = {"error": body}
        if not isinstance(payload, dict):
            payload = {"error": f"expected JSON object, got {type(payload).__name__}"}
        return error.code, payload


def stop_process(proc: subprocess.Popen) -> None:
    if proc.poll() is not None:
        return
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)


def start_retained_server(
    binary: str, index: Path, corpus: Path, generation: str, log_path: Path
) -> tuple[subprocess.Popen, int]:
    port = free_port()
    log = log_path.open("w", encoding="utf-8")
    try:
        proc = subprocess.Popen(
            [
                binary,
                "serve",
                "-i",
                str(index),
                "-r",
                str(corpus),
                "--snapshot",
                generation,
                "--bind",
                "127.0.0.1",
                "-p",
                str(port),
            ],
            stdout=log,
            stderr=subprocess.STDOUT,
        )
    finally:
        log.close()
    deadline = time.time() + 15
    while time.time() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(
                f"retained snapshot server exited early ({proc.returncode}): "
                f"{log_path.read_text(encoding='utf-8', errors='replace')}"
            )
        try:
            status, health = http_json(port, "/api/v1/health")
            if status == 200 and health.get("ready") is True and health.get("snapshot_id") == generation:
                return proc, port
        except OSError:
            pass
        time.sleep(0.05)
    stop_process(proc)
    raise RuntimeError(f"retained snapshot server did not become ready on port {port}")


def run_search_cli(binary: str, index: Path, generation: str, query: str, limit: int) -> dict:
    result = BS.run_measured(
        [
            binary,
            "search",
            query,
            "-i",
            str(index),
            "--json",
            "-l",
            str(limit),
            "--snapshot",
            generation,
        ],
        None,
    )
    payload = None
    if result["exit"] == 0:
        try:
            parsed = json.loads(result["stdout"])
        except json.JSONDecodeError:
            parsed = None
        payload = parsed if isinstance(parsed, dict) else None
    return {"result": result, "payload": payload}


def run_point_cli(
    binary: str, index: Path, generation: str, path: str, line: int, character: int
) -> dict:
    result = BS.run_measured(
        [
            binary,
            "xref",
            path,
            "--json",
            "--snapshot",
            generation,
            "--line-0",
            str(line),
            "--character-utf16",
            str(character),
            "-i",
            str(index),
        ],
        None,
    )
    payload = None
    if result["exit"] == 0:
        try:
            parsed = json.loads(result["stdout"])
        except json.JSONDecodeError:
            parsed = None
        payload = parsed if isinstance(parsed, dict) else None
    return {"result": result, "payload": payload}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--binary", default="target/release/xref")
    parser.add_argument("--golden", type=Path, default=DEFAULT_GOLDEN)
    parser.add_argument("--seed", type=int, default=DEFAULT_SEED)
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--limit", type=int, default=20)
    parser.add_argument("--force", action="store_true")
    parser.add_argument("--keep", action="store_true")
    parser.add_argument("--smoke", action="store_true")
    args = parser.parse_args()

    binary = str(Path(args.binary).resolve())
    if not Path(binary).is_file():
        raise SystemExit(f"binary not found: {binary}")
    golden_path = args.golden.resolve()
    if not golden_path.is_file():
        raise SystemExit(f"golden file not found: {golden_path}")
    try:
        golden = json.loads(golden_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise SystemExit(f"invalid golden {golden_path}: {exc}") from exc
    try:
        check_golden_shape(golden)
    except ValueError as exc:
        raise SystemExit(f"invalid golden {golden_path}: {exc}") from exc
    if args.seed != golden["generator"].get("seed"):
        raise SystemExit(
            f"--seed {args.seed} must match golden seed {golden['generator'].get('seed')}"
        )
    if args.out.exists():
        if not args.force:
            raise SystemExit(f"output exists (use --force): {args.out}")
        shutil.rmtree(args.out)
    args.out.mkdir(parents=True)
    corpus = args.out / "corpus"
    index_inc = args.out / "index-incremental"
    index_clean = args.out / "index-clean"
    time_bin = "/usr/bin/time" if Path("/usr/bin/time").exists() else None
    env = dict(os.environ, RAYON_NUM_THREADS=str(args.threads))

    golden_sha = sha256_file(golden_path)
    manifest = {
        "schema_version": 1,
        "kind": "openxref-incremental-mutations-benchmark",
        "generator": {
            "name": TOOL,
            "version": GENERATOR_VERSION,
            "seed": args.seed,
            "base_mod_files": BASE_MOD_FILES,
            "initial_file_count": len(initial_fixture(args.seed)),
            "final_file_count": len(initial_fixture(args.seed))
            - len(DELETE_FILES)
            + len(ADDED_FILES),
            "mutations": mutation_operations(),
        },
        "golden": {
            "path": str(golden_path),
            "sha256": golden_sha,
            "schema_version": golden["schema_version"],
            "expected_versions": golden["expected_versions"],
            "extractor_bump": {
                "from_extractor_version": golden["extractor_bump"]["from"]["extractor_version"],
                "to_extractor_version": golden["extractor_bump"]["to"]["extractor_version"],
                "commit": golden["extractor_bump"]["commit"],
                "symbols_delta_total": golden["extractor_bump"]["symbols"]["delta_total"],
                "refs_delta_total": golden["extractor_bump"]["refs"]["delta_total"],
            },
        },
        "tool": BS.tool_info(binary),
        "environment": BS.environment(args.out, args.threads),
        "command": [str(Path(sys.argv[0])), *sys.argv[1:]],
        "cache_clause": (
            "initial and incremental builds reuse index-incremental/facts "
            "content-addressed parse facts; clean rebuild uses an empty output "
            "directory on the same final source tree; old pinned generation is "
            "retained in index-incremental and served read-only via --snapshot"
        ),
        "measurement": {
            "wall": "Python time.perf_counter around each child process",
            "peak_rss": "/usr/bin/time -v Maximum resident set size (kbytes)"
            if time_bin
            else "unavailable (no /usr/bin/time)",
            "time_bin": time_bin,
        },
    }
    manifest_path = args.out / "manifest.json"
    results_path = args.out / "results.json"
    results = {
        "schema_version": 1,
        "status": "failed",
        "seed": args.seed,
        "generator_version": GENERATOR_VERSION,
        "corpus": {},
        "mutations": {},
        "versions": {},
        "extractor_bump_record": {},
        "phases": {},
        "golden_checks": {
            "queries": [],
            "points": [],
            "old_files": [],
            "failures": [],
        },
        "file_set_checks": {},
        "old_generation": {},
        "comparison": {},
        "limitations": [
            "small synthetic fixture only; not AOSP/XNU/10k/100k rerun evidence",
            "CLI process startup is included in per-query timings; not a warm-server SLO",
            "golden is bound to the recorded index format and extractor version; update deliberately when those versions change",
            "read-only old pinned generation check uses a temporary loopback `xref serve --snapshot` process",
            "old-generation payload digest covers manifest/index/content/segments and ignores only SQLite index.sqlite-wal/index.sqlite-shm sidecars",
        ],
    }

    errors: list[str] = []

    def write_outputs() -> None:
        manifest_path.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        results_path.write_text(json.dumps(results, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    def fail(message: str) -> int:
        errors.append(message)
        results["error"] = message
        results["status"] = "failed"
        results["golden_checks"]["failures"] = list(errors)
        write_outputs()
        return 1

    print("generating deterministic initial corpus...", flush=True)
    initial_corpus = write_initial_corpus(corpus, args.seed)
    manifest["corpus"] = initial_corpus
    results["corpus"]["before"] = initial_corpus

    print("index full initial corpus...", flush=True)
    full = BS.run_measured(
        [binary, "index", str(corpus), "-o", str(index_inc)], time_bin, env
    )
    results["phases"]["index_full"] = phase_summary(full, full["stdout"])
    if full["exit"] != 0:
        return fail(f"initial index failed with exit code {full['exit']}")
    try:
        full_index = BS.load_index_fields(index_inc)
    except BS.ArtifactError as exc:
        return fail(f"initial index artifacts unusable: {exc}")
    results["index_after_full"] = full_index
    old_generation = full_index["generation"]
    old_generation_dir = index_inc / "generations" / old_generation
    old_manifest = index_manifest_path(index_inc, old_generation)
    old_manifest_sha = sha256_file(old_manifest)
    old_payload_sha = generation_payload_digest(old_generation_dir)
    old_file_paths = sqlite_file_paths(index_inc, old_generation)
    expected_initial_files = golden["expected_files"]["initial"]
    file_set_errors: list[str] = []
    if old_file_paths != expected_initial_files:
        file_set_errors.append(
            f"old generation files {old_file_paths} != golden initial {expected_initial_files}"
        )
    if full_index["files"] != len(expected_initial_files):
        file_set_errors.append(
            f"initial manifest files={full_index['files']} != {len(expected_initial_files)}"
        )

    print("applying deterministic add/delete/rename mutations...", flush=True)
    mutations = apply_mutations(corpus)
    manifest["corpus_after"] = mutations["corpus"]
    results["corpus"]["after"] = mutations["corpus"]
    results["mutations"] = {k: mutations[k] for k in ("deleted_files", "added_files", "renamed_files", "operations")}
    expected_after = golden["generator"].get("mutations", [])
    if mutations["operations"] != expected_after:
        file_set_errors.append(
            f"mutation operations {mutations['operations']} != golden {expected_after}"
        )

    print("incremental index over mixed mutations...", flush=True)
    incremental = BS.run_measured(
        [binary, "index", str(corpus), "-o", str(index_inc)], time_bin, env
    )
    results["phases"]["index_incremental_mutations"] = phase_summary(
        incremental, incremental["stdout"]
    )
    if incremental["exit"] != 0:
        return fail(f"incremental mutation index failed with exit code {incremental['exit']}")
    try:
        incremental_index = BS.load_index_fields(index_inc)
    except BS.ArtifactError as exc:
        return fail(f"incremental mutation artifacts unusable: {exc}")
    results["index_after_incremental"] = incremental_index
    incremental_generation = incremental_index["generation"]
    if incremental_generation == old_generation:
        errors.append("incremental mutation build did not publish a new generation")
    old_payload_after_build = generation_payload_digest(old_generation_dir)
    if old_payload_after_build != old_payload_sha:
        errors.append("old pinned generation payload changed during incremental mutation build")
    expected_final_files = golden["expected_files"]["final"]
    incremental_paths = sqlite_file_paths(index_inc, incremental_generation)
    if incremental_paths != expected_final_files:
        file_set_errors.append(
            f"incremental files {incremental_paths} != golden final {expected_final_files}"
        )
    if incremental_index["files"] != len(expected_final_files):
        file_set_errors.append(
            f"incremental manifest files={incremental_index['files']} != {len(expected_final_files)}"
        )

    print("clean rebuild on same final corpus...", flush=True)
    clean = BS.run_measured(
        [binary, "index", str(corpus), "-o", str(index_clean)], time_bin, env
    )
    results["phases"]["index_clean_rebuild"] = phase_summary(clean, clean["stdout"])
    if clean["exit"] != 0:
        return fail(f"clean rebuild failed with exit code {clean['exit']}")
    try:
        clean_index = BS.load_index_fields(index_clean)
    except BS.ArtifactError as exc:
        return fail(f"clean rebuild artifacts unusable: {exc}")
    results["index_after_clean"] = clean_index
    clean_paths = sqlite_file_paths(index_clean, clean_index["generation"])
    if clean_paths != expected_final_files:
        file_set_errors.append(
            f"clean files {clean_paths} != golden final {expected_final_files}"
        )
    if clean_index["files"] != len(expected_final_files):
        file_set_errors.append(
            f"clean manifest files={clean_index['files']} != {len(expected_final_files)}"
        )
    results["file_set_checks"] = {
        "old_generation_files": old_file_paths,
        "incremental_files": incremental_paths,
        "clean_files": clean_paths,
        "expected_initial": expected_initial_files,
        "expected_final": expected_final_files,
        "errors": file_set_errors,
    }
    errors.extend(file_set_errors)

    expected_versions = golden["expected_versions"]
    actual_versions = {
        "index_format": incremental_index["format"],
        "extractor_version": incremental_index["extractor_version"],
    }
    version_errors: list[str] = []
    if actual_versions["index_format"] != expected_versions["index_format"]:
        version_errors.append(
            f"index format {actual_versions['index_format']} != golden {expected_versions['index_format']}"
        )
    if actual_versions["extractor_version"] != expected_versions["extractor_version"]:
        version_errors.append(
            f"extractor version {actual_versions['extractor_version']} != golden {expected_versions['extractor_version']}"
        )
    if clean_index["format"] != incremental_index["format"] or clean_index["extractor_version"] != incremental_index["extractor_version"]:
        version_errors.append("incremental and clean layouts use different format/extractor versions")
    results["versions"] = {
        "golden": expected_versions,
        "incremental": actual_versions,
        "clean": {
            "index_format": clean_index["format"],
            "extractor_version": clean_index["extractor_version"],
        },
        "tool_build_info": manifest["tool"],
        "matches_golden": not version_errors,
        "errors": version_errors,
    }
    results["extractor_bump_record"] = {
        "from_extractor_version": golden["extractor_bump"]["from"]["extractor_version"],
        "to_extractor_version": golden["extractor_bump"]["to"]["extractor_version"],
        "commit": golden["extractor_bump"]["commit"],
        "reason": golden["extractor_bump"]["reason"],
        "symbols_delta_by_kind": golden["extractor_bump"]["symbols"]["delta_by_kind"],
        "refs_delta_by_status": golden["extractor_bump"]["refs"]["delta_by_status"],
        "refs_delta_by_kind_status": golden["extractor_bump"]["refs"]["delta_by_kind_status"],
    }
    errors.extend(version_errors)

    # Incremental vs clean semantic comparison.
    normalized = lambda m: {
        key: m.get(key)
        for key in ("format", "extractor_version", "files", "symbols", "refs", "languages")
    }
    manifest_equal = normalized(incremental_index) == normalized(clean_index)
    incremental_digest = BS.logical_digest(index_inc)
    clean_digest = BS.logical_digest(index_clean)
    logical_equal = incremental_digest["combined"] == clean_digest["combined"]
    query_mismatches: list[str] = []
    point_mismatches: list[str] = []
    golden_errors: list[str] = []

    # Golden search and point xref checks. Old snapshot checks use the retained
    # snapshot HTTP server; new snapshot checks run on both incremental and
    # clean builds and are compared field-for-field after removing snapshot id.
    old_server: subprocess.Popen | None = None
    old_port: int | None = None
    try:
        print("checking old pinned generation readability...", flush=True)
        old_server, old_port = start_retained_server(
            binary, index_inc, corpus, old_generation, args.out / "serve-old.log"
        )

        for spec in golden["queries"]:
            query_id = spec["id"]
            snapshot = spec["snapshot"]
            if snapshot == "old":
                assert old_port is not None
                query_string = urllib.parse.urlencode(
                    {"q": spec["query"], "limit": args.limit, "snapshot_id": old_generation}
                )
                status, payload = http_json(old_port, "/api/v1/search?" + query_string)
                summary = summarize_search(payload)
                check_errors = check_search_summary(summary, spec)
                if status != 200:
                    check_errors.append(f"old snapshot HTTP search status {status}")
                results["golden_checks"]["queries"].append(
                    {
                        "id": query_id,
                        "snapshot": "old",
                        "generation": old_generation,
                        "query": spec["query"],
                        "transport": "retained_snapshot_http",
                        "status": status,
                        "summary": summary,
                        "ok": not check_errors,
                        "errors": check_errors,
                    }
                )
                golden_errors.extend(f"{query_id}: {e}" for e in check_errors)
            else:
                inc_result = run_search_cli(
                    binary, index_inc, incremental_generation, spec["query"], args.limit
                )
                clean_result = run_search_cli(
                    binary, index_clean, clean_index["generation"], spec["query"], args.limit
                )
                check_errors = []
                if inc_result["result"]["exit"] != 0 or inc_result["payload"] is None:
                    check_errors.append("incremental search failed")
                if clean_result["result"]["exit"] != 0 or clean_result["payload"] is None:
                    check_errors.append("clean search failed")
                summary = None
                if inc_result["payload"] is not None:
                    summary = summarize_search(inc_result["payload"])
                    check_errors.extend(check_search_summary(summary, spec))
                if (
                    inc_result["payload"] is not None
                    and clean_result["payload"] is not None
                    and normalize_query_payload(inc_result["payload"])
                    != normalize_query_payload(clean_result["payload"])
                ):
                    query_mismatches.append(query_id)
                    check_errors.append("incremental and clean search payloads differ")
                results["golden_checks"]["queries"].append(
                    {
                        "id": query_id,
                        "snapshot": "new",
                        "generation": incremental_generation,
                        "query": spec["query"],
                        "transport": "cli_json",
                        "incremental_status": inc_result["result"]["exit"],
                        "clean_status": clean_result["result"]["exit"],
                        "incremental_wall_s": inc_result["result"]["wall_s"],
                        "clean_wall_s": clean_result["result"]["wall_s"],
                        "summary": summary,
                        "ok": not check_errors,
                        "errors": check_errors,
                    }
                )
                golden_errors.extend(f"{query_id}: {e}" for e in check_errors)

        for spec in golden["point_xrefs"]:
            point_id = spec["id"]
            snapshot = spec["snapshot"]
            expect_missing = bool(spec.get("expect_missing"))
            if snapshot == "old":
                assert old_port is not None
                query_string = urllib.parse.urlencode(
                    {
                        "path": spec["path"],
                        "line": spec["line"],
                        "character": spec["character"],
                        "snapshot_id": old_generation,
                    }
                )
                status, payload = http_json(old_port, "/api/v1/xref?" + query_string)
                check_errors = []
                if expect_missing:
                    expected_code = spec.get("expected_missing_code", "not_found")
                    if status != 404:
                        check_errors.append(
                            f"old snapshot missing point xref status {status} != 404"
                        )
                    if payload.get("code") != expected_code:
                        check_errors.append(
                            f"old snapshot missing point xref code {payload.get('code')!r} "
                            f"!= {expected_code!r}"
                        )
                    results["golden_checks"]["points"].append(
                        {
                            "id": point_id,
                            "snapshot": "old",
                            "generation": old_generation,
                            "path": spec["path"],
                            "line": spec["line"],
                            "character": spec["character"],
                            "transport": "retained_snapshot_http",
                            "expected": "missing",
                            "status": status,
                            "code": payload.get("code"),
                            "ok": not check_errors,
                            "errors": check_errors,
                        }
                    )
                else:
                    check_errors.extend(check_point_payload(payload, spec))
                    if status != 200:
                        check_errors.append(f"old snapshot HTTP xref status {status}")
                    results["golden_checks"]["points"].append(
                        {
                            "id": point_id,
                            "snapshot": "old",
                            "generation": old_generation,
                            "path": spec["path"],
                            "line": spec["line"],
                            "character": spec["character"],
                            "transport": "retained_snapshot_http",
                            "status": status,
                            "definitions": point_definitions(payload),
                            "ok": not check_errors,
                            "errors": check_errors,
                        }
                    )
                golden_errors.extend(f"{point_id}: {e}" for e in check_errors)
            else:
                inc_result = run_point_cli(
                    binary,
                    index_inc,
                    incremental_generation,
                    spec["path"],
                    spec["line"],
                    spec["character"],
                )
                clean_result = run_point_cli(
                    binary,
                    index_clean,
                    clean_index["generation"],
                    spec["path"],
                    spec["line"],
                    spec["character"],
                )
                check_errors = []
                if expect_missing:
                    expected_error = spec.get("expected_missing_error", "file not found")
                    for label, probe in (
                        ("incremental", inc_result),
                        ("clean", clean_result),
                    ):
                        if probe["result"]["exit"] == 0:
                            check_errors.append(f"{label} missing point xref unexpectedly succeeded")
                        if probe["payload"] is not None:
                            check_errors.append(f"{label} missing point xref emitted JSON payload")
                        if expected_error not in probe["result"]["stderr"]:
                            check_errors.append(
                                f"{label} missing point stderr "
                                f"{probe['result']['stderr'].strip()!r} lacks {expected_error!r}"
                            )
                    results["golden_checks"]["points"].append(
                        {
                            "id": point_id,
                            "snapshot": "new",
                            "generation": incremental_generation,
                            "path": spec["path"],
                            "line": spec["line"],
                            "character": spec["character"],
                            "transport": "cli_json_error",
                            "expected": "missing",
                            "incremental_status": inc_result["result"]["exit"],
                            "clean_status": clean_result["result"]["exit"],
                            "incremental_stderr": inc_result["result"]["stderr"].strip(),
                            "clean_stderr": clean_result["result"]["stderr"].strip(),
                            "ok": not check_errors,
                            "errors": check_errors,
                        }
                    )
                else:
                    if inc_result["result"]["exit"] != 0 or inc_result["payload"] is None:
                        check_errors.append("incremental point xref failed")
                    if clean_result["result"]["exit"] != 0 or clean_result["payload"] is None:
                        check_errors.append("clean point xref failed")
                    if inc_result["payload"] is not None:
                        check_errors.extend(check_point_payload(inc_result["payload"], spec))
                    if (
                        inc_result["payload"] is not None
                        and clean_result["payload"] is not None
                        and normalize_query_payload(inc_result["payload"])
                        != normalize_query_payload(clean_result["payload"])
                    ):
                        point_mismatches.append(point_id)
                        check_errors.append("incremental and clean point payloads differ")
                    results["golden_checks"]["points"].append(
                        {
                            "id": point_id,
                            "snapshot": "new",
                            "generation": incremental_generation,
                            "path": spec["path"],
                            "line": spec["line"],
                            "character": spec["character"],
                            "transport": "cli_json",
                            "incremental_status": inc_result["result"]["exit"],
                            "clean_status": clean_result["result"]["exit"],
                            "definitions": point_definitions(inc_result["payload"])
                            if inc_result["payload"]
                            else [],
                            "ok": not check_errors,
                            "errors": check_errors,
                        }
                    )
                golden_errors.extend(f"{point_id}: {e}" for e in check_errors)

        print("checking old pinned file contents via retained server...", flush=True)
        for item in golden["old_generation"].get("readable_files", []):
            path = item["path"]
            query_string = urllib.parse.urlencode(
                {"path": path, "snapshot_id": old_generation}
            )
            status, payload = http_json(old_port, "/api/v1/file?" + query_string)
            check_errors = []
            if status != 200:
                check_errors.append(f"status {status} != 200")
            if payload.get("snapshot_id") != old_generation:
                check_errors.append(f"snapshot_id {payload.get('snapshot_id')!r} mismatch")
            if payload.get("path") != path:
                check_errors.append(f"path {payload.get('path')!r} mismatch")
            content = "\n".join(payload.get("lines", [])) if isinstance(payload.get("lines"), list) else ""
            marker = item.get("contains")
            if marker is not None and marker not in content:
                check_errors.append(f"marker {marker!r} missing from old file content")
            results["golden_checks"]["old_files"].append(
                {
                    "path": path,
                    "expected": "readable",
                    "status": status,
                    "snapshot_id": payload.get("snapshot_id"),
                    "ok": not check_errors,
                    "errors": check_errors,
                }
            )
            golden_errors.extend(f"old file {path}: {e}" for e in check_errors)
        for path in golden["old_generation"].get("absent_files", []):
            query_string = urllib.parse.urlencode(
                {"path": path, "snapshot_id": old_generation}
            )
            status, payload = http_json(old_port, "/api/v1/file?" + query_string)
            check_errors = []
            if status != 404:
                check_errors.append(f"status {status} != 404")
            if payload.get("code") != "not_found":
                check_errors.append(f"code {payload.get('code')!r} != not_found")
            results["golden_checks"]["old_files"].append(
                {
                    "path": path,
                    "expected": "absent",
                    "status": status,
                    "code": payload.get("code"),
                    "ok": not check_errors,
                    "errors": check_errors,
                }
            )
            golden_errors.extend(f"old absent file {path}: {e}" for e in check_errors)
    except Exception as exc:
        golden_errors.append(
            f"old pinned generation checks failed: {type(exc).__name__}: {exc}"
        )
    finally:
        if old_server is not None:
            stop_process(old_server)
        old_payload_after_serve = (
            generation_payload_digest(old_generation_dir)
            if old_generation_dir.is_dir()
            else None
        )
        manifest_after = sha256_file(old_manifest) if old_manifest.is_file() else None
        current_file = index_inc / "CURRENT"
        current_after = (
            current_file.read_text(encoding="utf-8").strip()
            if current_file.is_file()
            else None
        )
        results["old_generation"] = {
            "generation": old_generation,
            "manifest_sha256_before": old_manifest_sha,
            "manifest_sha256_after": manifest_after,
            "manifest_unchanged": manifest_after == old_manifest_sha,
            "payload_sha256_before": old_payload_sha,
            "payload_sha256_after_mutation_build": old_payload_after_build,
            "payload_sha256_after": old_payload_after_serve,
            "payload_ignored_files": list(IGNORED_GENERATION_SIDECARS),
            "payload_unchanged": old_payload_after_build == old_payload_sha
            and old_payload_after_serve == old_payload_sha,
            "current_generation_after_incremental": incremental_generation,
            "current_generation_after_clean": clean_index["generation"],
            "current_after": current_after,
            "current_unchanged_by_retained_serve": current_after == incremental_generation,
            "transport": "retained_snapshot_http",
            "retained_serve_started": old_port is not None,
        }
        if not results["old_generation"]["manifest_unchanged"]:
            golden_errors.append("old generation manifest changed")
        if not results["old_generation"]["payload_unchanged"]:
            golden_errors.append("old pinned generation payload changed")
        if not results["old_generation"]["current_unchanged_by_retained_serve"]:
            golden_errors.append("retained server check modified CURRENT")

    results["golden_checks"]["failures"] = list(errors + golden_errors)
    errors.extend(golden_errors)

    inc_phase = results["phases"]["index_incremental_mutations"]
    clean_phase = results["phases"]["index_clean_rebuild"]
    full_phase = results["phases"]["index_full"]
    comparison = {
        "incremental_vs_clean_manifest_equal": manifest_equal,
        "incremental_vs_clean_logical_digest_equal": logical_equal,
        "incremental_logical_digest": incremental_digest,
        "clean_logical_digest": clean_digest,
        "query_mismatches": query_mismatches,
        "point_mismatches": point_mismatches,
        "query_payload_normalization": "snapshot_id and generation removed; all hit/count/evidence fields compared",
        "wall_s": {
            "full": full_phase.get("wall_s"),
            "incremental_mutations": inc_phase.get("wall_s"),
            "clean_rebuild": clean_phase.get("wall_s"),
            "clean_minus_incremental_s": round(
                (clean_phase.get("wall_s") or 0.0) - (inc_phase.get("wall_s") or 0.0), 4
            ),
        },
        "peak_rss_kb": {
            "full": full_phase.get("peak_rss_kb"),
            "incremental_mutations": inc_phase.get("peak_rss_kb"),
            "clean_rebuild": clean_phase.get("peak_rss_kb"),
            "clean_minus_incremental": (
                clean_phase["peak_rss_kb"] - inc_phase["peak_rss_kb"]
                if clean_phase.get("peak_rss_kb") is not None
                and inc_phase.get("peak_rss_kb") is not None
                else None
            ),
        },
        "disk_bytes": {
            "full_generation": full_index.get("bytes"),
            "incremental_generation": incremental_index.get("bytes"),
            "incremental_index_dir": incremental_index.get("index_dir_bytes"),
            "clean_generation": clean_index.get("bytes"),
            "clean_index_dir": clean_index.get("index_dir_bytes"),
            "clean_minus_incremental_generation_bytes": (
                (clean_index.get("bytes") or 0) - (incremental_index.get("bytes") or 0)
            ),
            "clean_minus_incremental_index_dir_bytes": (
                (clean_index.get("index_dir_bytes") or 0)
                - (incremental_index.get("index_dir_bytes") or 0)
            ),
        },
        "facts": {
            "full": full_phase.get("facts"),
            "incremental_mutations": inc_phase.get("facts"),
            "clean_rebuild": clean_phase.get("facts"),
        },
    }
    results["comparison"] = comparison
    if not manifest_equal:
        errors.append("incremental and clean normalized manifests differ")
    if not logical_equal:
        errors.append("incremental and clean logical SQLite digests differ")
    if query_mismatches:
        errors.append(f"new-snapshot search mismatches: {query_mismatches}")
    if point_mismatches:
        errors.append(f"new-snapshot point xref mismatches: {point_mismatches}")

    results["status"] = "success" if not errors else "failed"
    if errors:
        results["error"] = "; ".join(errors)
    results["golden_checks"]["failures"] = list(errors)
    write_outputs()
    print(results_path)
    if results["status"] != "success":
        return 1
    if args.smoke or not args.keep:
        if args.smoke:
            shutil.rmtree(corpus, ignore_errors=True)
            shutil.rmtree(index_inc, ignore_errors=True)
            shutil.rmtree(index_clean, ignore_errors=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
