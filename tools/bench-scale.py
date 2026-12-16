#!/usr/bin/env python3
"""Reproducible synthetic scale benchmark for OpenXref (#32).

Generates a deterministic corpus with fixed seed, builds an index, measures a
no-op and a deterministic 1% change, then compares the incremental result with
an empty-directory rebuild using normalized queries and manifest counts.
Writes machine-readable manifest.json and results.json. This is a synthetic
benchmark, not an AOSP/OpenGrok equivalence claim.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import sqlite3
import subprocess
import sys
import time
from pathlib import Path

GENERATOR_VERSION = 2


def content_for(index: int, seed: int, files: int) -> str:
    """Deterministic per-file C source using hash-derived values only."""
    h = hashlib.sha256(f"{seed}:{index}".encode()).digest()
    value = int.from_bytes(h[:4], "little") % 97
    hot_hits = 2 + (h[4] % 4)
    lines = [
        "/* synthetic benchmark file */",
        f"int impl_{index}(int x) {{ return x + {value}; }}",
        f"int hot_ref_{index % 64}(int x) {{ return x + {hot_hits}; }}",
    ]
    # Duplicate definition name across many files: exercises duplicate symbols
    # and ambiguous-name handling without changing file shape.
    if index % 10 == 0:
        lines.append("int shared_handler(void) { return 7; }")
    lines.append(f"int caller_{index}(void) {{ return impl_{index}({value}) + shared_handler(); }}")
    # High-frequency text/reference token in every file.
    lines.append("/* hotspot_token hotspot_token */")
    # Unicode content (UTF-8) on a deterministic subset.
    if index % 37 == 0:
        lines.append("/* 中文标记 café 😀 */")
        lines.append(f"int unicode_函数_{index}(void) {{ return {value}; }}")
    # Large files on a deterministic subset.
    if index % 500 == 0:
        lines.append("/* large_marker */")
        for n in range(120):
            lines.append(f"int large_{index}_{n}(int x) {{ return x + {n}; }}")
    # One changed line for 1% incremental mutation.
    lines.append(f"/* seed {seed} index {index} */")
    return "\n".join(lines) + "\n"


def path_for(index: int) -> str:
    return f"d{index // 500:05d}/f{index:06d}.c"


def generate(root: Path, files: int, seed: int) -> dict:
    root.mkdir(parents=True, exist_ok=True)
    digest = hashlib.sha256()
    total_bytes = 0
    made_dirs: set[Path] = set()
    for i in range(files):
        rel = path_for(i)
        path = root / rel
        if path.parent not in made_dirs:
            path.parent.mkdir(parents=True, exist_ok=True)
            made_dirs.add(path.parent)
        data = content_for(i, seed, files).encode("utf-8")
        path.write_bytes(data)
        total_bytes += len(data)
        digest.update(rel.encode())
        digest.update(b"\0")
        digest.update(hashlib.sha256(data).digest())
    return {
        "files": files,
        "bytes": total_bytes,
        "digest_sha256": digest.hexdigest(),
        "large_files": len(range(0, files, 500)),
        "duplicate_definitions": len(range(0, files, 10)),
        "unicode_files": len(range(0, files, 37)),
        "hotspot_files": files,
    }


def changed_indices(files: int) -> list[int]:
    count = max(1, files // 100)
    step = max(1, files // count)
    return list(range(0, files, step))[:count]


def apply_one_percent_change(root: Path, files: int, seed: int) -> dict:
    chosen = changed_indices(files)
    chosen_set = set(chosen)
    digest_after = hashlib.sha256()
    for i in range(files):
        data = (root / path_for(i)).read_bytes()
        if i in chosen_set:
            marker = f"\n/* bench_change seed={seed} index={i} */\nint changed_{i} = {i % 13};\n"
            data += marker.encode("utf-8")
            (root / path_for(i)).write_bytes(data)
        digest_after.update(path_for(i).encode())
        digest_after.update(b"\0")
        digest_after.update(hashlib.sha256(data).digest())
    return {
        "fraction": 0.01,
        "changed_files": len(chosen),
        "digest_sha256": digest_after.hexdigest(),
    }


def read_cpu_model() -> str | None:
    try:
        for line in Path("/proc/cpuinfo").read_text(encoding="utf-8", errors="replace").splitlines():
            if line.lower().startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return None


def environment(out: Path, threads: int) -> dict:
    ram_kb = None
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemTotal:"):
                ram_kb = int(line.split()[1])
                break
    except OSError:
        pass
    disk = shutil.disk_usage(out)
    return {
        "platform": platform.platform(),
        "kernel": platform.release(),
        "cpu_model": read_cpu_model(),
        "cpu_count": os.cpu_count(),
        "ram_total_kb": ram_kb,
        "disk_free_bytes": disk.free,
        "disk_total_bytes": disk.total,
        "python": sys.version.split()[0],
        "threads_requested_rayon": threads,
    }


def tool_info(binary: str) -> dict:
    result = subprocess.run([binary, "build-info"], capture_output=True, text=True, check=False)
    info = {}
    for line in result.stdout.splitlines():
        if ": " in line:
            key, value = line.split(": ", 1)
            info[key] = value
    info["binary_sha256"] = hashlib.sha256(Path(binary).read_bytes()).hexdigest()
    return info


def run_measured(cmd: list[str], time_bin: str | None, env: dict | None = None) -> dict:
    started = time.perf_counter()
    if time_bin:
        proc = subprocess.run(
            [time_bin, "-v", *cmd],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )
    else:
        proc = subprocess.run(cmd, capture_output=True, text=True, env=env, check=False)
    elapsed = time.perf_counter() - started
    peak_kb = None
    match = re.search(r"Maximum resident set size \(kbytes\):\s*(\d+)", proc.stderr)
    if match:
        peak_kb = int(match.group(1))
    return {
        "cmd": cmd,
        "exit": proc.returncode,
        "wall_s": round(elapsed, 4),
        "peak_rss_kb": peak_kb,
        "stdout": proc.stdout,
        "stderr": proc.stderr,
    }


def manifest_fields(index: Path) -> dict:
    return load_index_fields(index)


def dir_bytes(path: Path) -> int:
    total = 0
    for entry in path.rglob("*"):
        if entry.is_file():
            total += entry.stat().st_size
    return total


def logical_digest(index: Path) -> dict:
    """Hash stable logical rows, ignoring snapshot-local ids/timings."""
    generation = (index / "CURRENT").read_text(encoding="utf-8").strip()
    db = index / "generations" / generation / "index.sqlite"
    conn = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
    queries = {
        "files": "SELECT path, repo, lang, size, hash FROM files ORDER BY path",
        "symbols": (
            "SELECT scheme, key, raw_symbol, lang, name, kind, container, signature, "
            "params, scope, origin, confidence, is_local, internal_linkage "
            "FROM symbols ORDER BY scheme, key"
        ),
        "symbol_locations": (
            "SELECT s.scheme, s.key, f.path, l.start_byte, l.end_byte, l.line, l.col, "
            "l.end_line, l.end_col, l.role, l.origin, l.confidence "
            "FROM symbol_locations l JOIN symbols s ON s.id=l.symbol_id "
            "JOIN files f ON f.id=l.file_id "
            "ORDER BY s.scheme, s.key, f.path, l.start_byte, l.end_byte, l.role, l.origin"
        ),
        "refs": (
            "SELECT f.path, r.start_byte, r.end_byte, r.line, r.col, r.end_line, "
            "r.end_col, r.name, r.kind, COALESCE(r.enclosing_key,''), "
            "r.resolution_status, COALESCE(r.candidate_count,-1), "
            "r.candidates_truncated, r.origin FROM refs r JOIN files f ON f.id=r.file_id "
            "ORDER BY f.path, r.start_byte, r.end_byte, r.name, r.kind, r.origin"
        ),
        "ref_targets": (
            "SELECT f.path, r.start_byte, r.end_byte, r.name, r.kind, s.scheme, s.key, "
            "t.rank, t.origin, t.confidence FROM ref_targets t "
            "JOIN refs r ON r.id=t.ref_id JOIN symbols s ON s.id=t.symbol_id "
            "JOIN files f ON f.id=r.file_id "
            "ORDER BY f.path, r.start_byte, r.end_byte, r.name, r.kind, t.origin, t.rank, s.scheme, s.key"
        ),
    }
    digests = {}
    counts = {}
    for name, sql in queries.items():
        h = hashlib.sha256()
        count = 0
        for row in conn.execute(sql):
            h.update(json.dumps(row, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))
            h.update(b"\n")
            count += 1
        digests[name] = h.hexdigest()
        counts[name] = count
    conn.close()
    combined = hashlib.sha256(
        "\n".join(f"{name}:{digests[name]}" for name in sorted(digests)).encode("utf-8")
    ).hexdigest()
    return {"combined": combined, "tables": digests, "rows": counts}


class ArtifactError(RuntimeError):
    pass


def parse_facts(line: str | None) -> dict | None:
    if not line:
        return None
    match = re.search(r"facts:\s+(\d+) hits, (\d+) misses", line)
    if not match:
        return None
    return {"hits": int(match.group(1)), "misses": int(match.group(2))}


def load_index_fields(index: Path) -> dict:
    current = index / "CURRENT"
    if not current.is_file():
        raise ArtifactError(f"missing CURRENT under {index}")
    try:
        generation = current.read_text(encoding="utf-8").strip()
    except (OSError, UnicodeDecodeError) as exc:
        raise ArtifactError(f"unreadable CURRENT under {index}: {exc}") from exc
    if not generation:
        raise ArtifactError(f"empty CURRENT under {index}")
    path = index / "generations" / generation / "manifest.json"
    if not path.is_file():
        raise ArtifactError(f"missing manifest for {generation} under {index}")
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ArtifactError(f"invalid manifest for {generation}: {exc}") from exc
    if not isinstance(data, dict):
        raise ArtifactError(
            f"invalid manifest for {generation}: expected JSON object, got {type(data).__name__}"
        )
    for key in ("files", "symbols", "refs"):
        if not isinstance(data.get(key), int):
            raise ArtifactError(f"manifest for {generation} missing integer {key}")
    wanted = ("format", "extractor_version", "files", "symbols", "refs", "languages", "builder")
    out = {key: data.get(key) for key in wanted}
    out["generation"] = generation
    generation_dir = index / "generations" / generation
    out["bytes"] = dir_bytes(generation_dir)
    out["index_dir_bytes"] = dir_bytes(index)
    return out


def queries_for(files: int) -> list[dict]:
    return [
        {"name": "rare_symbol", "query": f"impl_{files - 1}", "expect": "min_hits", "value": 1},
        {"name": "duplicate_symbol", "query": "shared_handler", "expect": "min_hits", "value": 1},
        {"name": "high_frequency", "query": "hotspot_token", "expect": "min_hits", "value": 1},
        {"name": "unicode", "query": "中文标记", "expect": "min_hits", "value": 1},
        {"name": "path_filter", "query": "shared_handler file:d0000", "expect": "min_hits", "value": 1},
        {"name": "no_hit", "query": "definitely_absent_token_xyz", "expect": "max_hits", "value": 0},
    ]


def run_query(binary: str, index: Path, generation: str, query: str, limit: int) -> tuple[dict, dict | None]:
    result = run_measured(
        [binary, "search", query, "-i", str(index), "--json", "-l", str(limit), "--snapshot", generation],
        None,
    )
    payload = None
    if result["exit"] == 0:
        try:
            payload = json.loads(result["stdout"])
        except json.JSONDecodeError:
            payload = None
    return result, payload


def normalize_query_payload(payload: dict) -> dict:
    # Snapshot/generation identity differs between incremental and clean build;
    # all search evidence and counts must match.
    out = dict(payload)
    for key in ("snapshot_id", "generation"):
        out.pop(key, None)
    return out


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--files", type=int, default=10_000)
    parser.add_argument("--seed", type=int, default=20261216)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--binary", default="target/release/xref")
    parser.add_argument("--threads", type=int, default=8)
    parser.add_argument("--limit", type=int, default=100)
    parser.add_argument("--force", action="store_true")
    parser.add_argument("--keep", action="store_true")
    parser.add_argument("--allow-1m", action="store_true")
    parser.add_argument("--smoke", action="store_true")
    args = parser.parse_args()

    if args.files >= 1_000_000 and not args.allow_1m:
        raise SystemExit("1M run requires --allow-1m (disk/RAM intensive, opt-in)")
    if args.files < 1:
        raise SystemExit("--files must be positive")
    binary = str(Path(args.binary).resolve())
    if not Path(binary).exists():
        raise SystemExit(f"binary not found: {binary}")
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

    manifest = {
        "schema_version": 1,
        "kind": "openxref-scale-benchmark",
        "generator": {
            "name": "tools/bench-scale.py",
            "version": GENERATOR_VERSION,
            "seed": args.seed,
            "files_requested": args.files,
            "features": [
                "ordinary files",
                "duplicate function name shared_handler (every 10th file)",
                "hotspot_token in every file",
                "large files with 120 functions (every 500th file)",
                "UTF-8 Unicode identifiers/comments (every 37th file)",
                "deterministic 1% changed files for incremental run",
            ],
        },
        "tool": tool_info(binary),
        "environment": environment(args.out, args.threads),
        "cache_clause": (
            "full builds use a fresh output directory; no-op and 1% change reuse "
            "index/facts content-addressed parse facts; clean rebuild uses an "
            "empty output directory on the same changed corpus"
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

    def write_files(results: dict) -> None:
        manifest_path.write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        results_path.write_text(json.dumps(results, indent=2, sort_keys=True) + "\n", encoding="utf-8")

    results = {
        "schema_version": 1,
        "status": "failed",
        "corpus": {},
        "phases": {},
        "queries": [],
        "comparison": {},
        "limitations": [
            "synthetic corpus, not AOSP/OpenGrok equivalence evidence",
            "CLI process startup is included in query timings; this is not a warm-server SLO",
            "1M run is opt-in and not executed by default",
        ],
    }

    print("generating corpus...", flush=True)
    corpus_info = generate(corpus, args.files, args.seed)
    manifest["corpus"] = corpus_info
    results["corpus"] = corpus_info

    print("full index...", flush=True)
    full = run_measured(
        [binary, "index", str(corpus), "-o", str(index_inc)], time_bin, env
    )
    results["phases"]["index_full"] = {k: v for k, v in full.items() if k not in ("stdout", "stderr")}
    full_facts_line = next(
        (line.strip() for line in full["stdout"].splitlines() if line.strip().startswith("facts:")), None
    )
    results["phases"]["index_full"]["facts_line"] = full_facts_line
    results["phases"]["index_full"]["facts"] = parse_facts(full_facts_line)
    if full["exit"] != 0:
        results["error"] = f"full index failed with exit code {full['exit']}"
        write_files(results)
        return 1
    try:
        full_index = load_index_fields(index_inc)
    except ArtifactError as exc:
        results["error"] = f"full index did not publish usable artifacts: {exc}"
        write_files(results)
        return 1
    manifest["extractor_version"] = full_index.get("extractor_version")
    results["index_after_full"] = full_index
    generation_full = full_index["generation"]

    print("no-op index...", flush=True)
    noop = run_measured(
        [binary, "index", str(corpus), "-o", str(index_inc)], time_bin, env
    )
    results["phases"]["index_noop"] = {k: v for k, v in noop.items() if k not in ("stdout", "stderr")}
    noop_facts_line = next(
        (line.strip() for line in noop["stdout"].splitlines() if line.strip().startswith("facts:")), None
    )
    results["phases"]["index_noop"]["facts_line"] = noop_facts_line
    results["phases"]["index_noop"]["facts"] = parse_facts(noop_facts_line)
    if noop["exit"] != 0:
        results["error"] = f"no-op index failed with exit code {noop['exit']}"
        write_files(results)
        return 1
    try:
        noop_index = load_index_fields(index_inc)
    except ArtifactError as exc:
        results["error"] = f"no-op index produced unusable artifacts: {exc}"
        write_files(results)
        return 1
    results["index_after_noop"] = noop_index
    results["index_after_noop"]["generation_unchanged"] = noop_index["generation"] == generation_full
    if not results["index_after_noop"]["generation_unchanged"]:
        results["error"] = (
            f"no-op index published a new generation {noop_index['generation']} "
            f"(expected unchanged {generation_full})"
        )
        write_files(results)
        return 1

    print("applying deterministic 1% change...", flush=True)
    change_info = apply_one_percent_change(corpus, args.files, args.seed)
    manifest["corpus_after_change"] = change_info
    results["corpus_after_change"] = change_info

    print("incremental 1% change index...", flush=True)
    changed = run_measured(
        [binary, "index", str(corpus), "-o", str(index_inc)], time_bin, env
    )
    results["phases"]["index_change_1pct"] = {
        k: v for k, v in changed.items() if k not in ("stdout", "stderr")
    }
    change_facts_line = next(
        (line.strip() for line in changed["stdout"].splitlines() if line.strip().startswith("facts:")), None
    )
    results["phases"]["index_change_1pct"]["facts_line"] = change_facts_line
    results["phases"]["index_change_1pct"]["facts"] = parse_facts(change_facts_line)
    if changed["exit"] != 0:
        results["error"] = f"incremental index failed with exit code {changed['exit']}"
        write_files(results)
        return 1
    try:
        incremental_index = load_index_fields(index_inc)
    except ArtifactError as exc:
        results["error"] = f"incremental index produced unusable artifacts: {exc}"
        write_files(results)
        return 1
    results["index_after_change_1pct"] = incremental_index
    results["index_after_change_1pct"]["generation_changed"] = (
        incremental_index["generation"] != generation_full
    )
    if not results["index_after_change_1pct"]["generation_changed"]:
        results["error"] = (
            f"1% change index kept generation {generation_full} instead of publishing a new one"
        )
        write_files(results)
        return 1
    if incremental_index["files"] != args.files:
        results["error"] = (
            f"1% change index manifest files={incremental_index['files']} "
            f"expected {args.files}"
        )
        write_files(results)
        return 1

    print("clean rebuild on changed corpus...", flush=True)
    clean = run_measured(
        [binary, "index", str(corpus), "-o", str(index_clean)], time_bin, env
    )
    results["phases"]["index_clean_rebuild"] = {
        k: v for k, v in clean.items() if k not in ("stdout", "stderr")
    }
    clean_facts_line = next(
        (line.strip() for line in clean["stdout"].splitlines() if line.strip().startswith("facts:")), None
    )
    results["phases"]["index_clean_rebuild"]["facts_line"] = clean_facts_line
    results["phases"]["index_clean_rebuild"]["facts"] = parse_facts(clean_facts_line)
    if clean["exit"] != 0:
        results["error"] = f"clean rebuild failed with exit code {clean['exit']}"
        write_files(results)
        return 1
    try:
        clean_index = load_index_fields(index_clean)
    except ArtifactError as exc:
        results["error"] = f"clean rebuild produced unusable artifacts: {exc}"
        write_files(results)
        return 1
    results["index_after_clean_rebuild"] = clean_index
    if clean_index["files"] != args.files:
        results["error"] = (
            f"clean rebuild manifest files={clean_index['files']} expected {args.files}"
        )
        write_files(results)
        return 1

    normalized = lambda m: {k: m.get(k) for k in ("format", "extractor_version", "files", "symbols", "refs", "languages")}
    manifest_equal = normalized(incremental_index) == normalized(clean_index)
    incremental_digest = logical_digest(index_inc)
    clean_digest = logical_digest(index_clean)
    logical_equal = incremental_digest["combined"] == clean_digest["combined"]

    print("running representative queries...", flush=True)
    query_mismatches = []
    query_failed = False
    for spec in queries_for(args.files):
        result, payload = run_query(
            binary, index_inc, incremental_index["generation"], spec["query"], args.limit
        )
        item = {
            "name": spec["name"],
            "query": spec["query"],
            "exit": result["exit"],
            "wall_s": result["wall_s"],
        }
        if result["exit"] != 0 or payload is None:
            query_failed = True
            item["error"] = "query failed"
            results["queries"].append(item)
            continue
        hits = len(payload.get("hits", []))
        item.update(
            {
                "hits": hits,
                "candidate_files": payload.get("candidate_files"),
                "scanned_files": payload.get("scanned_files"),
                "truncated": payload.get("truncated"),
                "complete": payload.get("complete"),
            }
        )
        if spec["expect"] == "min_hits" and hits < spec["value"]:
            query_failed = True
            item["golden_error"] = f"expected at least {spec['value']} hits"
        if spec["expect"] == "max_hits" and hits > spec["value"]:
            query_failed = True
            item["golden_error"] = f"expected at most {spec['value']} hits"
        results["queries"].append(item)

        clean_result, clean_payload = run_query(
            binary, index_clean, clean_index["generation"], spec["query"], args.limit
        )
        if (
            clean_result["exit"] != 0
            or clean_payload is None
            or normalize_query_payload(payload) != normalize_query_payload(clean_payload)
        ):
            query_mismatches.append(spec["name"])

    results["comparison"] = {
        "incremental_vs_clean_manifest_equal": manifest_equal,
        "incremental_vs_clean_logical_digest_equal": logical_equal,
        "incremental_logical_digest": incremental_digest,
        "clean_logical_digest": clean_digest,
        "representative_queries_compared": len(queries_for(args.files)),
        "query_mismatches": query_mismatches,
        "query_payload_normalization": "snapshot_id and generation removed; all hit/count/evidence fields compared",
    }
    results["status"] = (
        "success"
        if manifest_equal and logical_equal and not query_mismatches and not query_failed
        else "failed"
    )
    if query_failed:
        results["error"] = "one or more representative queries failed golden checks"
    elif query_mismatches or not manifest_equal or not logical_equal:
        results["error"] = "incremental vs clean rebuild comparison failed"
    write_files(results)
    print(results_path)
    if results["status"] != "success":
        return 1
    if not args.keep:
        # Keep manifest/results and indexes by default only with --keep omitted:
        # remove the generated source tree to limit disk usage; indexes remain
        # for inspection unless --smoke removes them below.
        shutil.rmtree(corpus, ignore_errors=True)
    if args.smoke:
        shutil.rmtree(corpus, ignore_errors=True)
        shutil.rmtree(index_inc, ignore_errors=True)
        shutil.rmtree(index_clean, ignore_errors=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
