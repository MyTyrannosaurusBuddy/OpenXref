#!/usr/bin/env python3
"""Reproducible synthetic scale benchmark for OpenXref.

Generates a deterministic source tree, builds an index, runs a small query
set and writes a JSON report. This is a baseline harness, not an AOSP-scale
claim: adjust --files and keep the JSON with the build/index identity.
"""
import argparse
import json
import os
import platform
import shutil
import subprocess
import sys
import time
from pathlib import Path

try:
    import resource
except ImportError:  # Windows
    resource = None


def run(cmd, cwd=None):
    started = time.perf_counter()
    before = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss if resource else 0
    proc = subprocess.run(
        cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True
    )
    elapsed = time.perf_counter() - started
    after = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss if resource else 0
    return {
        "cmd": [str(c) for c in cmd],
        "exit": proc.returncode,
        "wall_s": round(elapsed, 4),
        "max_rss_kb_delta": max(0, after - before) if resource else None,
        "stdout": proc.stdout,
        "stderr": proc.stderr,
    }, proc.returncode


def dir_bytes(path):
    total = 0
    for entry in Path(path).rglob("*"):
        if entry.is_file():
            total += entry.stat().st_size
    return total


def build_info(binary):
    result, code = run([binary, "build-info"])
    if code != 0:
        raise SystemExit(result["stderr"] or "xref build-info failed")
    info = {}
    for line in result["stdout"].splitlines():
        if ": " in line:
            key, value = line.split(": ", 1)
            info[key] = value
    return info


def generate(root, files):
    root.mkdir(parents=True, exist_ok=True)
    for i in range(files):
        directory = root / f"d{i // 100:04d}"
        directory.mkdir(exist_ok=True)
        needle = "/* needle */\n" if i % 10 == 0 else ""
        (directory / f"f{i:06d}.c").write_text(
            f"int sym_{i}(int x) {{ return x + {i % 7}; }}\n"
            f"{needle}"
            f"int use_{i}(void) {{ return sym_{i}(1); }}\n",
            encoding="utf-8",
        )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--files", type=int, default=10000)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--binary", default="target/release/xref")
    parser.add_argument("--limit", type=int, default=100)
    parser.add_argument("--force", action="store_true")
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()

    binary = str(Path(args.binary).resolve())
    if not Path(binary).exists():
        raise SystemExit(f"binary not found: {binary}")
    if args.out.exists():
        if not args.force:
            raise SystemExit(f"output exists (use --force): {args.out}")
        shutil.rmtree(args.out)
    args.out.mkdir(parents=True)
    corpus = args.out / "corpus"
    index = args.out / "index"

    generate(corpus, args.files)
    report = {
        "schema_version": 1,
        "kind": "synthetic-benchmark",
        "tool": build_info(binary),
        "environment": {
            "platform": platform.platform(),
            "python": sys.version.split()[0],
            "cpu_count": os.cpu_count(),
        },
        "corpus": {
            "files": args.files,
            "bytes": dir_bytes(corpus),
            "generator": "deterministic C files, needle every 10th file",
        },
        "phases": {},
        "queries": [],
        "limitations": [
            "synthetic files are not AOSP/OpenGrok equivalence evidence",
            "index timing is wall-clock on this host, not a latency SLO",
        ],
    }

    index_result, code = run([binary, "index", str(corpus), "-o", str(index)])
    report["phases"]["index_full"] = index_result
    if code != 0:
        args.out.joinpath("report.json").write_text(
            json.dumps(report, indent=2) + "\n", encoding="utf-8"
        )
        raise SystemExit("index failed; see report.json")
    report["index"] = {
        "bytes": dir_bytes(index),
        "generation": (index / "CURRENT").read_text().strip(),
    }
    manifest = index / "generations" / report["index"]["generation"] / "manifest.json"
    if manifest.exists():
        data = json.loads(manifest.read_text())
        report["index"]["manifest"] = {
            key: data.get(key)
            for key in (
                "format",
                "extractor_version",
                "files",
                "symbols",
                "refs",
                "builder",
            )
        }

    # A repeated build measures the incremental/no-op path.
    noop_result, _ = run([binary, "index", str(corpus), "-o", str(index)])
    report["phases"]["index_noop"] = noop_result
    report["index"]["noop_bytes"] = dir_bytes(index)

    queries = [
        ("rare_symbol", f"sym_{args.files - 1}"),
        ("common_text", "needle"),
        ("regex", "/needle|sym_1/"),
        ("path_filter", "needle file:d0000"),
        ("no_hit", "definitely_absent_token_xyz"),
    ]
    for name, query in queries:
        result, code = run(
            [binary, "search", query, "-i", str(index), "--json", "-l", str(args.limit)]
        )
        item = {"name": name, "query": query, "exit": code, "wall_s": result["wall_s"]}
        if code == 0:
            payload = json.loads(result["stdout"])
            item.update(
                {
                    "hits": len(payload.get("hits", [])),
                    "candidate_files": payload.get("candidate_files"),
                    "scanned_files": payload.get("scanned_files"),
                    "truncated": payload.get("truncated"),
                    "complete": payload.get("complete"),
                }
            )
        report["queries"].append(item)

    report_path = args.out / "report.json"
    report_path.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(report_path)
    if not args.keep:
        shutil.rmtree(corpus, ignore_errors=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
