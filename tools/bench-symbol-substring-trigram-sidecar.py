#!/usr/bin/env python3
"""Offline Rust trigram sidecar prototype harness and measurement (#114).

Runs fresh probe processes in `build` mode (build in-memory index + write one
fresh sidecar outside the read-only index tree) and `open` mode (fresh process
opens the same snapshot + existing sidecar with bounded identity/format/
checksum validation), validates all frozen 36+16 query results against an
independent full-scan oracle and the archived #113 memory baseline, verifies
bit-identical build/open roundtrip state/identities/work, and archives file
size + fresh-process build vs open cost measurements under normal cache
conditions. No persistent sidecar is written inside the formal index tree and
no production schema/index format/service/API/Web/short-query behavior changes.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import sqlite3
import struct
import subprocess
import time
from pathlib import Path

TOOL = "tools/bench-symbol-substring-trigram-sidecar.py"
PROBE_KIND = "openxref-symbol-substring-trigram-sidecar-probe"
SIDECAR_MAGIC = b"OXTRSIDE"
SIDECAR_FORMAT_VERSION = 1
FIXED_K = 20
MAX_POSTINGS_ENTRIES_ACCESSED = 4096
MAX_TOTAL_POSTINGS_READS = 4096
MAX_CANDIDATE_ROWS_ACCESSED = 4096
EXPECTED_BASELINE_QUERY_SHA256 = (
    "97900604147c24f26aa1c9ffb346602695626350cd4a90988499bff0d7a3c0a0"
)
EXPECTED_BASELINE_QUERY_COUNT = 36
EXPECTED_COMBINED_QUERY_COUNT = 52
EXPECTED_COMBINED_ORDER_SHA256 = (
    "239d17ad6a75996ddb2f27f203bcd3019c750887bcfe06f64bc465089d24fe3e"
)
BOUNDARY = (
    "Offline Rust explicit sidecar file prototype over one fixed public XNU "
    "snapshot (commit f6217f891ac0bb64f3d375211650a4c1ff8ca1ea, L1 heuristic "
    "index). Sidecar files are explicit offline artifacts written only outside "
    "the formal index tree; this ticket does not modify production schema, "
    "INDEX_FORMAT, generation/release/GC, service/API/Web, default search or "
    "the #108 short-query policy, does not implement incremental updates or "
    "production persistence lifecycle, and the measurements are not an AOSP "
    "extrapolation or production SLO. No spliced baseline+prototype routing "
    "is implemented or tested."
)
LIMITATIONS = [
    "Single fixed public XNU snapshot, fixed 36 baseline + 16 holdout frozen queries; no AOSP/private corpus extrapolation.",
    "Explicit offline sidecar format version 1 is prototype-only, not the production index format; sidecar files live only outside the index tree under the harness output directory.",
    "Only offline roundtrip and fresh-process cost are accepted here; production sidecar persistence lifecycle, incremental updates, GC/release integration and service wiring are out of scope.",
    "Short (<3 UTF-8 bytes) queries remain explicitly unsupported in the trigram prototype; existing #108 behavior is unchanged and no spliced route is implemented.",
    "Process RSS includes binary/runtime/allocator/open history and is kept separate from structural logical-memory estimates; latency/memory are observations under normal (not dropped) page cache, no pass/fail SLO threshold.",
]


def load_module(name, filename):
    path = Path(__file__).with_name(filename)
    spec = importlib.util.spec_from_file_location(name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError("cannot load {}".format(path))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


RUST113 = load_module(
    "bench_symbol_substring_trigram_rust", "bench-symbol-substring-trigram-rust.py"
)
TRIGRAM = RUST113.TRIGRAM
RECALL = RUST113.RECALL


def validate_sidecar_probe_top_level(
    report,
    expected_mode,
    expected_snapshot_id,
    expected_database_path,
    expected_symbol_count,
    expected_repeats,
    expected_query_count,
):
    if not isinstance(report, dict):
        raise ValueError("probe report is not an object")
    if report.get("kind") != PROBE_KIND:
        raise ValueError("probe report kind mismatch: {!r}".format(report.get("kind")))
    if report.get("schema_version") != 1:
        raise ValueError("probe report schema_version mismatch")
    if report.get("mode") != expected_mode:
        raise ValueError(
            "probe report mode {!r} != expected {!r}".format(
                report.get("mode"), expected_mode
            )
        )
    if report.get("snapshot_id") != expected_snapshot_id:
        raise ValueError("probe report top-level snapshot_id mismatch")
    binding = report.get("binding")
    if not isinstance(binding, dict):
        raise ValueError("probe report binding is not an object")
    if binding.get("snapshot_id") != expected_snapshot_id:
        raise ValueError("probe binding snapshot_id mismatch")
    if binding.get("read_only") is not True:
        raise ValueError("probe binding read_only must be true")
    if binding.get("symbol_count") != expected_symbol_count:
        raise ValueError("probe binding symbol_count mismatch")
    if os.path.realpath(binding.get("database_path", "")) != os.path.realpath(
        expected_database_path
    ):
        raise ValueError(
            "probe binding database_path {!r} != {!r}".format(
                binding.get("database_path"), expected_database_path
            )
        )
    if not binding.get("symbol_table_fingerprint"):
        raise ValueError("probe binding missing symbol_table_fingerprint")
    expected_budgets = {
        "k": FIXED_K,
        "max_postings_entries_accessed": MAX_POSTINGS_ENTRIES_ACCESSED,
        "max_total_postings_reads": MAX_TOTAL_POSTINGS_READS,
        "max_candidate_rows_accessed": MAX_CANDIDATE_ROWS_ACCESSED,
    }
    if report.get("budgets") != expected_budgets:
        raise ValueError(
            "probe budgets mismatch: {!r}".format(report.get("budgets"))
        )
    if report.get("repeats") != expected_repeats:
        raise ValueError("probe repeats mismatch")
    if report.get("query_count") != expected_query_count:
        raise ValueError("probe query_count mismatch")
    queries = report.get("queries")
    if not isinstance(queries, list) or len(queries) != expected_query_count:
        raise ValueError("probe queries list count mismatch")
    if expected_mode == "build":
        sidecar_write = report.get("sidecar_write")
        if not isinstance(sidecar_write, dict):
            raise ValueError("build report missing sidecar_write")
        if not isinstance(sidecar_write.get("bytes_written"), int) or sidecar_write[
            "bytes_written"
        ] <= 0:
            raise ValueError("build sidecar_write bytes_written invalid")
        if not isinstance(sidecar_write.get("blake3"), str) or len(
            sidecar_write["blake3"]
        ) != 64:
            raise ValueError("build sidecar_write blake3 invalid")
        if not isinstance(report.get("build"), dict):
            raise ValueError("build report missing build measurements")
        if report.get("sidecar_load") is not None:
            raise ValueError("build report must not carry sidecar_load")
    else:
        sidecar_load = report.get("sidecar_load")
        if not isinstance(sidecar_load, dict):
            raise ValueError("open report missing sidecar_load")
        if report.get("sidecar_write") is not None:
            raise ValueError("open report must not carry sidecar_write")
        if report.get("build") is not None:
            raise ValueError("open report must not carry in-memory build measurements")
        if not isinstance(sidecar_load.get("sidecar_file_bytes"), int) or sidecar_load[
            "sidecar_file_bytes"
        ] <= 0:
            raise ValueError("open sidecar_file_bytes invalid")
        if not isinstance(sidecar_load.get("sidecar_checksum_blake3"), str) or len(
            sidecar_load["sidecar_checksum_blake3"]
        ) != 64:
            raise ValueError("open sidecar_checksum_blake3 invalid")
    if not isinstance(report.get("index_open_wall_ns"), int):
        raise ValueError("probe index_open_wall_ns missing")
    if not isinstance(report.get("index_ready_plus_first_query_ns"), int):
        raise ValueError("probe index_ready_plus_first_query_ns missing")


def compare_query_payload_work(actual, expected, label):
    issues = []
    if not isinstance(actual, dict) or not isinstance(expected, dict):
        return ["{}: query result missing/not object".format(label)]
    if actual.get("outcome") != expected.get("outcome"):
        issues.append(
            "{}: outcome {!r} != {!r}".format(
                label, actual.get("outcome"), expected.get("outcome")
            )
        )
    if actual.get("partial_reason") != expected.get("partial_reason"):
        issues.append(
            "{}: partial_reason {!r} != {!r}".format(
                label, actual.get("partial_reason"), expected.get("partial_reason")
            )
        )
    actual_entries = RUST113.normalize_entries(actual.get("entries"))
    expected_entries = RUST113.normalize_entries(expected.get("entries"))
    if actual_entries != expected_entries:
        issues.append("{}: entries/identity/order mismatch".format(label))
    actual_work = dict(actual.get("work") or {})
    expected_work = dict(expected.get("work") or {})
    actual_work.pop("algorithm", None)
    expected_work.pop("algorithm", None)
    if actual_work != expected_work:
        keys = sorted(set(actual_work) | set(expected_work))
        diff = [key for key in keys if actual_work.get(key) != expected_work.get(key)]
        issues.append("{}: work counters mismatch keys={}".format(label, diff))
    return issues


def open_sqlite_immutable(db_path):
    uri = Path(db_path).resolve().as_uri() + "?mode=ro&immutable=1"
    conn = sqlite3.connect(uri, uri=True)
    conn.execute("PRAGMA query_only=ON")
    return conn


def read_snapshot_identity_immutable(index_dir):
    index_dir = Path(index_dir).resolve()
    current_path = index_dir / "CURRENT"
    if not current_path.is_file():
        raise RuntimeError("index CURRENT missing: {}".format(current_path))
    generation = current_path.read_text(encoding="utf-8").strip()
    if not generation:
        raise RuntimeError("index CURRENT is empty")
    generation_dir = index_dir / "generations" / generation
    manifest_path = generation_dir / "manifest.json"
    db_path = generation_dir / "index.sqlite"
    if not manifest_path.is_file() or not db_path.is_file():
        raise RuntimeError(
            "index generation artifacts missing for {}".format(generation)
        )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    conn = open_sqlite_immutable(db_path)
    try:
        symbols = conn.execute("SELECT COUNT(*) FROM symbols").fetchone()[0]
        files = conn.execute("SELECT COUNT(*) FROM files").fetchone()[0]
        refs = conn.execute("SELECT COUNT(*) FROM refs").fetchone()[0]
    finally:
        conn.close()
    if symbols < 100000:
        raise RuntimeError("actual symbols {} < required 100000".format(symbols))
    if manifest.get("symbols") is not None and manifest.get("symbols") != symbols:
        raise RuntimeError(
            "manifest symbols {} != SQLite symbols {}".format(manifest.get("symbols"), symbols)
        )
    return {
        "index_dir": str(index_dir),
        "generation": generation,
        "format": manifest.get("format"),
        "extractor_version": manifest.get("extractor_version"),
        "builder": manifest.get("builder") or {},
        "manifest_sha256": RECALL.file_sha256(manifest_path),
        "sqlite_sha256": RECALL.file_sha256(db_path),
        "sqlite_bytes": db_path.stat().st_size,
        "sqlite_counts": {"files": files, "symbols": symbols, "refs": refs},
        "actual_symbols": symbols,
        "db_path": str(db_path),
        "manifest_path": str(manifest_path),
        "current_path": str(current_path),
    }


def read_symbols_immutable(db_path):
    """Independent oracle read using SQLite immutable=1 so even oracle reading
    never creates/touches index.sqlite-shm/-wal in the read-only index tree."""
    conn = open_sqlite_immutable(db_path)
    try:
        rows = conn.execute(
            "SELECT id, name, scheme, kind, lang, container FROM symbols"
        ).fetchall()
    finally:
        conn.close()
    symbols = []
    for symbol_id, name, scheme, kind, lang, container in rows:
        symbols.append(
            {
                "symbol_id": int(symbol_id),
                "name": name,
                "scheme": scheme,
                "kind": kind,
                "lang": lang,
                "container": container,
            }
        )
    symbols.sort(key=lambda entry: (entry["name"].encode("utf-8"), entry["symbol_id"]))
    return symbols


def index_tree_entries(root):
    entries = []
    root = Path(root)
    for dirpath, dirnames, filenames in os.walk(str(root)):
        dirnames.sort()
        filenames.sort()
        for filename in filenames:
            path = Path(dirpath) / filename
            stat = path.stat()
            entries.append(
                (
                    str(path.relative_to(root)).replace(os.sep, "/"),
                    stat.st_size,
                    stat.st_mtime_ns,
                )
            )
    return entries


def parse_args():
    parser = argparse.ArgumentParser(
        description="Offline Rust trigram sidecar roundtrip/cost harness (#114)"
    )
    parser.add_argument("--corpus", type=Path, required=True)
    parser.add_argument("--index", type=Path, required=True)
    parser.add_argument("--snapshot", required=True)
    parser.add_argument("--sidecar-probe", type=Path, required=True)
    parser.add_argument("--memory-results", type=Path, required=True)
    parser.add_argument(
        "--baseline-queries",
        type=Path,
        default=Path(__file__).with_name("symbol-substring-recall-queries.json"),
    )
    parser.add_argument(
        "--holdout-queries",
        type=Path,
        default=Path(__file__).with_name("symbol-substring-trigram-holdout-queries.json"),
    )
    parser.add_argument("--repeats", type=int, default=100)
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--out", type=Path, required=True)
    return parser.parse_args()


def main():
    args = parse_args()
    try:
        out = RUST113.validate_harness_output_dir(args.index, args.out)
    except ValueError as error:
        raise SystemExit(str(error))
    out.mkdir(parents=True, exist_ok=True)
    if not (1 <= args.repeats <= 10000):
        raise SystemExit("--repeats must be in 1..=10000")
    if not (1 <= args.runs <= 10):
        raise SystemExit("--runs must be in 1..=10")
    probe = args.sidecar_probe.resolve()
    if not probe.is_file():
        raise SystemExit("sidecar probe binary not found: {}".format(probe))

    started_at = time.time()
    result = {
        "schema_version": 1,
        "kind": "openxref-symbol-substring-trigram-sidecar-results",
        "status": "running",
        "failed_reasons": [],
        "boundary": BOUNDARY,
    }
    manifest = {
        "schema_version": 1,
        "kind": "openxref-symbol-substring-trigram-sidecar-manifest",
        "tool": TOOL,
        "boundary": BOUNDARY,
        "limitations": LIMITATIONS,
    }
    try:
        corpus_info = RECALL.validate_corpus(args.corpus)
        baseline_info = RECALL.load_query_file(args.baseline_queries)
        if len(baseline_info["queries"]) != EXPECTED_BASELINE_QUERY_COUNT:
            raise RuntimeError("baseline query count changed from #111 36")
        if baseline_info["sha256"] != EXPECTED_BASELINE_QUERY_SHA256:
            raise RuntimeError(
                "baseline query file sha256 changed from #111 ({})".format(
                    baseline_info["sha256"]
                )
            )
        holdout_info = TRIGRAM.load_holdout_file(
            args.holdout_queries, baseline_info["queries"]
        )
        combined_queries = []
        for item in baseline_info["queries"]:
            combined_queries.append(
                {
                    "id": item["id"],
                    "query": item["query"],
                    "tags": item["tags"],
                    "source": item.get("source"),
                    "subset": "baseline_111_36",
                }
            )
        for item in holdout_info["queries"]:
            combined_queries.append(
                {
                    "id": item["id"],
                    "query": item["query"],
                    "tags": item["tags"],
                    "source": item.get("source"),
                    "subset": "holdout_16",
                }
            )
        query_order = [item["id"] for item in combined_queries]
        combined_order_sha256 = hashlib.sha256(
            json.dumps(query_order, ensure_ascii=False).encode("utf-8")
        ).hexdigest()
        if len(combined_queries) != EXPECTED_COMBINED_QUERY_COUNT:
            raise RuntimeError("combined query count changed from 52")
        if combined_order_sha256 != EXPECTED_COMBINED_ORDER_SHA256:
            raise RuntimeError("combined query order sha256 changed")

        identity = read_snapshot_identity_immutable(args.index)
        if identity["generation"] != args.snapshot:
            raise RuntimeError(
                "requested snapshot {!r} != fixed index CURRENT generation {!r}".format(
                    args.snapshot, identity["generation"]
                )
            )
        snapshot_before = TRIGRAM.snapshot_fingerprint(identity)
        index_tree_before = index_tree_entries(identity["index_dir"])
        public_identity = {
            key: value
            for key, value in identity.items()
            if key not in ("db_path", "manifest_path", "current_path")
        }
        env = TRIGRAM.environ(out)
        manifest["environment"] = env
        manifest["corpus"] = corpus_info
        manifest["index"] = {
            "artifact": public_identity,
            "snapshot_read_only_mode": "read-only SQLite URI + read-only snapshot inspection; sidecar files and probe reports are created only outside the formal index tree",
        }
        manifest["query_sets"] = {
            "baseline_111": {
                "path": baseline_info["path"],
                "sha256": baseline_info["sha256"],
                "query_count": len(baseline_info["queries"]),
                "selection_rule": baseline_info["selection_rule"],
                "tag_counts": baseline_info["tag_counts"],
            },
            "holdout": {
                "path": holdout_info["path"],
                "sha256": holdout_info["sha256"],
                "query_count": len(holdout_info["queries"]),
                "selection_rule": holdout_info["selection_rule"],
                "tag_counts": holdout_info["tag_counts"],
            },
            "combined_order": {
                "query_count": len(query_order),
                "order_sha256": combined_order_sha256,
                "ids": query_order,
            },
        }
        result["identity"] = {
            "corpus": corpus_info,
            "index": {
                "generation": identity["generation"],
                "format": identity["format"],
                "extractor_version": identity["extractor_version"],
                "builder": identity["builder"],
                "manifest_sha256": identity["manifest_sha256"],
                "sqlite_sha256": identity["sqlite_sha256"],
                "sqlite_bytes": identity["sqlite_bytes"],
                "actual_symbols": identity["actual_symbols"],
            },
            "query_sets": manifest["query_sets"],
        }

        combined_probe_queries_path = out / "probe-queries.json"
        RUST113.write_json(
            combined_probe_queries_path,
            {
                "schema_version": 1,
                "kind": "openxref-symbol-substring-trigram-sidecar-combined-probe-queries",
                "queries": [
                    {"id": item["id"], "query": item["query"]}
                    for item in combined_queries
                ],
            },
        )

        symbols = read_symbols_immutable(identity["db_path"])
        oracles = {}
        for item in combined_queries:
            oracles[item["id"]] = RECALL.oracle_for_query(symbols, item["query"], FIXED_K)

        memory_results_path = args.memory_results.resolve()
        memory_archive = json.loads(memory_results_path.read_text(encoding="utf-8"))
        if memory_archive.get("kind") != "openxref-symbol-substring-trigram-rust-results":
            raise RuntimeError("archived #113 memory results kind mismatch")
        archived_identity_index = (memory_archive.get("identity") or {}).get("index") or {}
        for field in (
            "generation",
            "format",
            "extractor_version",
            "builder",
            "manifest_sha256",
            "sqlite_sha256",
            "sqlite_bytes",
            "actual_symbols",
        ):
            if archived_identity_index.get(field) != result["identity"]["index"].get(field):
                raise RuntimeError(
                    "archived #113 identity field {} mismatch".format(field)
                )
        archived_queries = memory_archive.get("queries") or []
        if len(archived_queries) != len(combined_queries):
            raise RuntimeError("archived #113 query count mismatch")
        archived_by_id = {item["id"]: item for item in archived_queries}
        memory_by_id = {}
        memory_validation_failures = []
        for item in combined_queries:
            archived_item = archived_by_id.get(item["id"])
            if archived_item is None or archived_item.get("query") != item["query"]:
                raise RuntimeError(
                    "archived #113 query missing/text mismatch for {}".format(item["id"])
                )
            rust_archived = dict(archived_item.get("rust_113") or {})
            # Archived #113 results store the per-query payload/work without
            # probe echo fields; restore the bound generation/query for the
            # strict validator.
            rust_archived.setdefault("snapshot_id", identity["generation"])
            rust_archived.setdefault("query", item["query"])
            validation = RUST113.validate_rust_result(
                rust_archived,
                oracles[item["id"]],
                item["query"],
                identity["generation"],
            )
            if not validation["consistent"]:
                memory_validation_failures.append(
                    {"id": item["id"], "issues": validation["issues"]}
                )
            rust_archived = dict(rust_archived)
            rust_archived["validation"] = validation
            memory_by_id[item["id"]] = rust_archived
        manifest["memory_113_archive"] = {
            "path": str(memory_results_path),
            "sha256": RECALL.file_sha256(memory_results_path),
            "query_count": len(archived_queries),
            "validation_failures": memory_validation_failures,
        }

        build_runs = []
        open_runs = []
        all_build_queries = []
        all_open_queries = []
        sidecar_reference = None
        expected_fingerprint = (
            memory_archive.get("probe", {})
            .get("binding", {})
            .get("symbol_table_fingerprint")
        )
        run_records = []
        for run_index in range(1, args.runs + 1):
            run_dir = out / "runs" / "run-{}".format(run_index)
            build_sidecar_path = run_dir / "build-sidecar.bin"
            build_report_path = run_dir / "build-report.json"
            build_cmd = [
                str(probe),
                "--mode",
                "build",
                "--index",
                str(identity["index_dir"]),
                "--snapshot",
                identity["generation"],
                "--queries",
                str(combined_probe_queries_path),
                "--repeats",
                str(args.repeats),
                "--sidecar-out",
                str(build_sidecar_path),
                "--out",
                str(build_report_path),
            ]
            build_started = time.perf_counter()
            build_proc = subprocess.run(
                build_cmd,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=1200,
                check=False,
            )
            build_wall = time.perf_counter() - build_started
            if build_proc.returncode != 0 or not build_report_path.is_file() or not build_sidecar_path.is_file():
                raise RuntimeError(
                    "sidecar build probe failed ({}): {}\n{}".format(
                        build_proc.returncode,
                        " ".join(build_cmd),
                        build_proc.stderr[-3000:],
                    )
                )
            build_report = json.loads(build_report_path.read_text(encoding="utf-8"))
            validate_sidecar_probe_top_level(
                build_report,
                "build",
                identity["generation"],
                identity["db_path"],
                identity["actual_symbols"],
                args.repeats,
                len(combined_queries),
            )
            if expected_fingerprint and build_report["binding"].get(
                "symbol_table_fingerprint"
            ) != expected_fingerprint:
                raise RuntimeError("build probe symbol-table fingerprint differs from #113 archive")
            if os.path.realpath(build_sidecar_path).startswith(
                os.path.realpath(identity["index_dir"]) + os.sep
            ):
                raise RuntimeError("sidecar output must be outside index tree")
            sidecar_bytes = build_sidecar_path.read_bytes()
            if len(sidecar_bytes) < 44 or not sidecar_bytes.startswith(SIDECAR_MAGIC):
                raise RuntimeError("sidecar magic/size invalid")
            version = struct.unpack("<I", sidecar_bytes[8:12])[0]
            if version != SIDECAR_FORMAT_VERSION:
                raise RuntimeError("sidecar version {!r} mismatch".format(version))
            sidecar_sha256 = hashlib.sha256(sidecar_bytes).hexdigest()
            sidecar_write = build_report["sidecar_write"]
            if sidecar_write["bytes_written"] != len(sidecar_bytes):
                raise RuntimeError("sidecar file size differs from build report")
            if sidecar_sha256 != RECALL.file_sha256(build_sidecar_path):
                raise RuntimeError("sidecar sha256 computation mismatch")
            if sidecar_reference is None:
                sidecar_reference = {
                    "path": str(build_sidecar_path),
                    "relative_path": str(build_sidecar_path.relative_to(out)).replace(
                        os.sep, "/"
                    ),
                    "bytes": len(sidecar_bytes),
                    "sha256": sidecar_sha256,
                    "blake3": sidecar_write["blake3"],
                    "format_version": version,
                }
            elif (
                sidecar_reference["bytes"] != len(sidecar_bytes)
                or sidecar_reference["sha256"] != sidecar_sha256
                or sidecar_reference["blake3"] != sidecar_write["blake3"]
            ):
                raise RuntimeError(
                    "sidecar output is not deterministic across fresh build runs"
                )

            build_queries = build_report.get("queries")
            for position, combined in enumerate(combined_queries):
                probe_item = build_queries[position]
                if probe_item.get("id") != combined["id"] or probe_item.get(
                    "query"
                ) != combined["query"]:
                    raise RuntimeError(
                        "build probe query order/id/query mismatch at {}".format(
                            combined["id"]
                        )
                    )
                validation = RUST113.validate_rust_result(
                    probe_item,
                    oracles[combined["id"]],
                    combined["query"],
                    identity["generation"],
                )
                if not validation["consistent"]:
                    raise RuntimeError(
                        "build probe validation failed for {}: {}".format(
                            combined["id"], validation["issues"]
                        )
                    )
                parity = compare_query_payload_work(
                    probe_item, memory_by_id[combined["id"]], "build-vs-memory-113"
                )
                if parity:
                    raise RuntimeError(
                        "build vs #113 memory mismatch for {}: {}".format(
                            combined["id"], parity
                        )
                    )
            all_build_queries.append(build_queries)
            build_peak = (build_report.get("memory_process") or {}).get("peak_rss_kb")
            build_runs.append(
                {
                    "run": run_index,
                    "command": build_cmd,
                    "process_wall_s": round(build_wall, 4),
                    "report_sha256": RECALL.file_sha256(build_report_path),
                    "sidecar_relative_path": str(
                        build_sidecar_path.relative_to(out)
                    ).replace(os.sep, "/"),
                    "sidecar_bytes": len(sidecar_bytes),
                    "sidecar_sha256": sidecar_sha256,
                    "index_open_wall_ns": build_report["index_open_wall_ns"],
                    "index_ready_plus_first_query_ns": build_report[
                        "index_ready_plus_first_query_ns"
                    ],
                    "first_query_elapsed_ns": build_report.get("first_query_elapsed_ns"),
                    "sidecar_write": sidecar_write,
                    "build": build_report.get("build"),
                    "memory_process": build_report.get("memory_process"),
                    "environment": build_report.get("environment") or {},
                    "peak_rss_kb": build_peak,
                }
            )

            open_report_path = run_dir / "open-report.json"
            open_cmd = [
                str(probe),
                "--mode",
                "open",
                "--index",
                str(identity["index_dir"]),
                "--snapshot",
                identity["generation"],
                "--queries",
                str(combined_probe_queries_path),
                "--repeats",
                str(args.repeats),
                "--sidecar-in",
                sidecar_reference["path"],
                "--out",
                str(open_report_path),
            ]
            open_started = time.perf_counter()
            open_proc = subprocess.run(
                open_cmd,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=1200,
                check=False,
            )
            open_wall = time.perf_counter() - open_started
            if open_proc.returncode != 0 or not open_report_path.is_file():
                raise RuntimeError(
                    "sidecar open probe failed ({}): {}\n{}".format(
                        open_proc.returncode,
                        " ".join(open_cmd),
                        open_proc.stderr[-3000:],
                    )
                )
            open_report = json.loads(open_report_path.read_text(encoding="utf-8"))
            validate_sidecar_probe_top_level(
                open_report,
                "open",
                identity["generation"],
                identity["db_path"],
                identity["actual_symbols"],
                args.repeats,
                len(combined_queries),
            )
            if open_report["binding"].get("symbol_table_fingerprint") != build_report[
                "binding"
            ].get("symbol_table_fingerprint"):
                raise RuntimeError("open/build symbol-table fingerprint mismatch")
            open_load = open_report["sidecar_load"]
            if open_load["sidecar_file_bytes"] != sidecar_reference["bytes"]:
                raise RuntimeError("open report sidecar bytes mismatch")
            if open_load["sidecar_checksum_blake3"] != sidecar_reference["blake3"]:
                raise RuntimeError("open report sidecar checksum mismatch")
            open_queries = open_report.get("queries")
            for position, combined in enumerate(combined_queries):
                probe_item = open_queries[position]
                if probe_item.get("id") != combined["id"] or probe_item.get(
                    "query"
                ) != combined["query"]:
                    raise RuntimeError(
                        "open probe query order/id/query mismatch at {}".format(
                            combined["id"]
                        )
                    )
                validation = RUST113.validate_rust_result(
                    probe_item,
                    oracles[combined["id"]],
                    combined["query"],
                    identity["generation"],
                )
                if not validation["consistent"]:
                    raise RuntimeError(
                        "open probe validation failed for {}: {}".format(
                            combined["id"], validation["issues"]
                        )
                    )
                for label, expected in (
                    ("open-vs-build", build_queries[position]),
                    ("open-vs-memory-113", memory_by_id[combined["id"]]),
                ):
                    parity = compare_query_payload_work(probe_item, expected, label)
                    if parity:
                        raise RuntimeError(
                            "{} mismatch for {}: {}".format(
                                label, combined["id"], parity
                            )
                        )
            all_open_queries.append(open_queries)
            open_peak = (open_report.get("memory_process") or {}).get("peak_rss_kb")
            open_runs.append(
                {
                    "run": run_index,
                    "command": open_cmd,
                    "process_wall_s": round(open_wall, 4),
                    "report_sha256": RECALL.file_sha256(open_report_path),
                    "index_open_wall_ns": open_report["index_open_wall_ns"],
                    "index_ready_plus_first_query_ns": open_report[
                        "index_ready_plus_first_query_ns"
                    ],
                    "first_query_elapsed_ns": open_report.get("first_query_elapsed_ns"),
                    "sidecar_load": open_load,
                    "memory_process": open_report.get("memory_process"),
                    "environment": open_report.get("environment") or {},
                    "peak_rss_kb": open_peak,
                }
            )
            run_records.append(
                {
                    "order": [
                        "build-{}".format(run_index),
                        "open-{}".format(run_index),
                    ],
                    "normal_page_cache": True,
                }
            )
            if RECALL.file_sha256(Path(sidecar_reference["path"])) != sidecar_reference[
                "sha256"
            ]:
                raise RuntimeError("sidecar input changed during open run {}".format(run_index))

        # Cross-run parity: every fresh build/open process must carry identical
        # query payload/work for all frozen 52 queries.
        canonical_build_queries = all_build_queries[0]
        canonical_open_queries = all_open_queries[0]
        cross_run_issues = []
        for run_index in range(1, args.runs):
            for position, combined in enumerate(combined_queries):
                for label, actual in (
                    ("build-run-{}".format(run_index + 1), all_build_queries[run_index][position]),
                    ("open-run-{}".format(run_index + 1), all_open_queries[run_index][position]),
                ):
                    expected = (
                        canonical_build_queries[position]
                        if label.startswith("build")
                        else canonical_open_queries[position]
                    )
                    cross_run_issues.extend(
                        compare_query_payload_work(actual, expected, label)
                    )
        if cross_run_issues:
            raise RuntimeError(
                "cross-run query parity mismatch: {}".format(cross_run_issues[:5])
            )

        snapshot_after = TRIGRAM.snapshot_fingerprint(identity)
        index_tree_after = index_tree_entries(identity["index_dir"])
        snapshot_unchanged = snapshot_before == snapshot_after
        index_tree_unchanged = index_tree_before == index_tree_after
        sidecar_unchanged = (
            RECALL.file_sha256(Path(sidecar_reference["path"]))
            == sidecar_reference["sha256"]
        )
        manifest["index"]["snapshot_read_only_verified"] = snapshot_unchanged
        manifest["index"]["index_tree_paths_and_sizes_unchanged"] = index_tree_unchanged
        manifest["index"]["index_tree_entry_count"] = len(index_tree_before)
        result["identity"]["index"]["snapshot_read_only_verified"] = snapshot_unchanged
        result["identity"]["index"]["index_tree_paths_and_sizes_unchanged"] = index_tree_unchanged
        manifest["sidecar"] = {
            "path": sidecar_reference["path"],
            "relative_path": sidecar_reference["relative_path"],
            "format": "explicit offline prototype OXTRSIDE v1 (not production index format)",
            "magic": SIDECAR_MAGIC.decode("ascii"),
            "format_version": sidecar_reference["format_version"],
            "bytes": sidecar_reference["bytes"],
            "sha256": sidecar_reference["sha256"],
            "blake3": sidecar_reference["blake3"],
            "written_outside_index_tree": True,
            "deterministic_across_build_runs": True,
            "input_unchanged_after_all_opens": sidecar_unchanged,
            "persistent_sidecar_written_inside_index": False,
        }
        first_build_report = json.loads(
            (out / "runs" / "run-1" / "build-report.json").read_text(encoding="utf-8")
        )
        manifest["sidecar_probe"] = {
            "binary_path": str(probe),
            "binary_sha256": RECALL.file_sha256(probe),
            "tool": first_build_report.get("tool") or {},
            "environment": first_build_report.get("environment") or {},
        }
        manifest["sidecar_probe"]["repeats"] = args.repeats
        manifest["sidecar_probe"]["runs_per_mode"] = args.runs
        manifest["sidecar_probe"]["run_order"] = [
            entry["order"] for entry in run_records
        ]
        manifest["measurement_conditions"] = {
            "fresh_process_per_run": True,
            "runs_per_mode": args.runs,
            "repeats_per_query": args.repeats,
            "os_page_cache_dropped": False,
            "normal_cache": True,
            "run_order": "build-N then open-N for N=1..runs; all open runs read the fresh deterministic sidecar created by build run 1; no sleeps/cache drop",
            "measurement_note": "latency/memory observations only; no SLO or must-be-faster threshold",
        }

        def summarize_runs(runs, ns_fields):
            summary = {}
            for field in ns_fields:
                summary[field] = RUST113.numeric_summary(
                    [run[field] for run in runs if isinstance(run.get(field), int)]
                )
            summary["process_wall_s"] = RUST113.numeric_summary(
                [run["process_wall_s"] for run in runs]
            )
            summary["peak_rss_kb"] = RUST113.numeric_summary(
                [run["peak_rss_kb"] for run in runs if isinstance(run.get("peak_rss_kb"), int)]
            )
            return summary

        build_summary = summarize_runs(
            build_runs,
            ["index_open_wall_ns", "index_ready_plus_first_query_ns"],
        )
        build_summary["sidecar_write_ns"] = RUST113.numeric_summary(
            [run["sidecar_write"]["write_ns"] for run in build_runs]
        )
        build_summary["build_phases_ns"] = {
            field: RUST113.numeric_summary(
                [run["build"][field] for run in build_runs]
            )
            for field in (
                "open_searcher_ns",
                "load_symbols_ns",
                "sort_symbols_ns",
                "symbol_table_fingerprint_ns",
                "build_postings_ns",
                "total_build_ns",
            )
        }
        open_summary = summarize_runs(
            open_runs,
            ["index_open_wall_ns", "index_ready_plus_first_query_ns"],
        )
        open_summary["sidecar_load_phases_ns"] = {
            field: RUST113.numeric_summary(
                [run["sidecar_load"][field] for run in open_runs]
            )
            for field in (
                "open_searcher_ns",
                "load_symbols_ns",
                "sort_symbols_ns",
                "symbol_table_fingerprint_ns",
                "sidecar_decode_ns",
                "total_open_ns",
            )
        }
        build_first_query_ms = RUST113.numeric_summary(
            [
                q.get("first_elapsed_ns", 0) / 1_000_000.0
                for q in canonical_build_queries
            ]
        )
        open_first_query_ms = RUST113.numeric_summary(
            [
                q.get("first_elapsed_ns", 0) / 1_000_000.0
                for q in canonical_open_queries
            ]
        )
        build_repeat_ms = RUST113.numeric_summary(
            [
                (q.get("repeat_elapsed_ns") or {}).get("mean_ns", 0) / 1_000_000.0
                for q in canonical_build_queries
            ]
        )
        open_repeat_ms = RUST113.numeric_summary(
            [
                (q.get("repeat_elapsed_ns") or {}).get("mean_ns", 0) / 1_000_000.0
                for q in canonical_open_queries
            ]
        )

        queries_out = []
        validation_failures = []
        for position, combined in enumerate(combined_queries):
            build_item = canonical_build_queries[position]
            open_item = canonical_open_queries[position]
            memory_item = memory_by_id[combined["id"]]
            validation = {
                "memory_113": memory_item.get("validation"),
                "build_114": RUST113.validate_rust_result(
                    build_item,
                    oracles[combined["id"]],
                    combined["query"],
                    identity["generation"],
                ),
                "open_114": RUST113.validate_rust_result(
                    open_item,
                    oracles[combined["id"]],
                    combined["query"],
                    identity["generation"],
                ),
            }
            if not all(
                entry and entry.get("consistent") for entry in validation.values()
            ):
                validation_failures.append({"id": combined["id"], "validation": validation})
            for label, actual, expected_source in (
                ("build-vs-memory", build_item, memory_item),
                ("open-vs-memory", open_item, memory_item),
                ("open-vs-build", open_item, build_item),
            ):
                issues = compare_query_payload_work(actual, expected_source, label)
                if issues:
                    validation_failures.append({"id": combined["id"], "issues": issues})
            queries_out.append(
                {
                    "id": combined["id"],
                    "query": combined["query"],
                    "tags": combined["tags"],
                    "source": combined.get("source"),
                    "subset": combined["subset"],
                    "oracle": oracles[combined["id"]],
                    "memory_113": {
                        "outcome": memory_item.get("outcome"),
                        "partial_reason": memory_item.get("partial_reason"),
                        "entries": memory_item.get("entries") or [],
                        "work": memory_item.get("work") or {},
                        "validation": validation["memory_113"],
                    },
                    "build_114": {
                        "outcome": build_item.get("outcome"),
                        "partial_reason": build_item.get("partial_reason"),
                        "entries": build_item.get("entries") or [],
                        "work": build_item.get("work") or {},
                        "first_elapsed_ns": build_item.get("first_elapsed_ns"),
                        "repeat_count": build_item.get("repeat_count"),
                        "repeat_elapsed_ns": build_item.get("repeat_elapsed_ns"),
                        "validation": validation["build_114"],
                    },
                    "open_114": {
                        "outcome": open_item.get("outcome"),
                        "partial_reason": open_item.get("partial_reason"),
                        "entries": open_item.get("entries") or [],
                        "work": open_item.get("work") or {},
                        "first_elapsed_ns": open_item.get("first_elapsed_ns"),
                        "repeat_count": open_item.get("repeat_count"),
                        "repeat_elapsed_ns": open_item.get("repeat_elapsed_ns"),
                        "validation": validation["open_114"],
                    },
                }
            )

        summary = {
            "query_count": len(combined_queries),
            "short_unsupported_query_ids": [
                item["id"]
                for item in combined_queries
                if len(item["query"].encode("utf-8")) < 3
            ],
            "partial_query_ids": [
                item["id"]
                for item in combined_queries
                if (memory_by_id[item["id"]].get("outcome") == "partial")
            ],
            "roundtrip_all_queries_equal": not validation_failures,
            "roundtrip_validation": {
                "memory_113_failures": memory_validation_failures,
                "roundtrip_failures": validation_failures,
                "all_consistent": not memory_validation_failures
                and not validation_failures,
            },
            "cross_run_query_parity_all_match": not cross_run_issues,
            "sidecar_roundtrip_state_and_work_parity": True,
            "spliced_baseline_prototype_route_implemented": False,
            "spliced_route_note": "No baseline+prototype spliced routing is implemented or tested; short-query #108 behavior is unchanged and reported separately in #113 archive.",
            "measurements": {
                "sidecar_file": {
                    "bytes": sidecar_reference["bytes"],
                    "sha256": sidecar_reference["sha256"],
                    "blake3": sidecar_reference["blake3"],
                    "format_version": sidecar_reference["format_version"],
                },
                "fresh_process_build": build_runs,
                "fresh_process_open": open_runs,
                "summary": {
                    "build": build_summary,
                    "open": open_summary,
                    "query_latency_ms": {
                        "build_first_elapsed_by_query": build_first_query_ms,
                        "open_first_elapsed_by_query": open_first_query_ms,
                        "build_repeat_mean_by_query": build_repeat_ms,
                        "open_repeat_mean_by_query": open_repeat_ms,
                        "repeats_per_query": args.repeats,
                    },
                    "run_order": [entry["order"] for entry in run_records],
                    "normal_cache_conditions": {
                        "fresh_process_per_run": True,
                        "os_page_cache_dropped": False,
                        "runs_per_mode": args.runs,
                        "repeats_per_query": args.repeats,
                    },
                },
            },
            "sidecar_input_unchanged_after_opens": sidecar_unchanged,
            "index_tree_paths_and_sizes_unchanged": index_tree_unchanged,
        }
        if not (
            snapshot_unchanged
            and index_tree_unchanged
            and sidecar_unchanged
            and not memory_validation_failures
            and not validation_failures
        ):
            result["status"] = "failed"
            result["failed_reasons"].append(
                "invariant failure: snapshot_unchanged={} index_tree_unchanged={} sidecar_unchanged={} memory_failures={} roundtrip_failures={}".format(
                    snapshot_unchanged,
                    index_tree_unchanged,
                    sidecar_unchanged,
                    len(memory_validation_failures),
                    len(validation_failures),
                )
            )
        else:
            result["status"] = "success"

        result["summary"] = summary
        result["queries"] = queries_out
        result["sidecar_probe"] = manifest["sidecar_probe"]
        result["sidecar"] = manifest["sidecar"]
        result["measurements"] = summary["measurements"]
        result["elapsed_total_s"] = round(time.time() - started_at, 4)
        manifest["status"] = result["status"]
        manifest["failed_reasons"] = result["failed_reasons"]
        manifest["created_unix"] = int(started_at)
        manifest["elapsed_wall_s"] = result["elapsed_total_s"]
        manifest["metric_definitions"] = {
            "sidecar_format": "Explicit offline OXTRSIDE format v1 magic + version/flags + full binding identity (snapshot_id, canonical database_path, symbol_count, blake3 symbol_table_fingerprint) + index stats + sorted grams + delta-varint sorted postings + blake3 checksum trailer; not production INDEX_FORMAT.",
            "identity_binding": "Sidecar is bound to full pinned snapshot identity (canonical database path + generation) and symbol-table blake3 fingerprint/count; same generation name in another root is rejected; no fallback/rebuild/CURRENT switch.",
            "corruption_rejection": "Wrong magic/version, truncated/missing file, checksum mismatch, inconsistent counts/order/out-of-range ordinals or wrong snapshot/symbol table are typed rejected; read-only inputs are not modified or locked.",
            "bounded_decode": "Sidecar is read via 64 KiB buffered streaming with bounded string/count allocations and checksum verification; never fs::read whole file then parse.",
            "fresh_process_measurement": "Each build and open run is a separate fresh probe process; build measures in-memory index build phases; open measures loading snapshot symbol table + bounded sidecar decode/identity validation/checksum; index_ready_plus_first_query_ns adds the first query elapsed; sidecar write time reported separately; normal page cache, no cache drop, runs/repeats recorded; observations only, no speed pass/fail threshold.",
            "process_rss_vs_logical": "Process RSS from /proc/self/status includes binary/runtime/allocator/open history; structural logical-memory estimate is separate structural bytes.",
            "roundtrip": "Build (in-memory), open (sidecar), and archived #113 memory baseline must have item-identical outcome/partial_reason/entries identity/order/work counters for all frozen 52 queries; independent oracle validates all.",
        }
        output_files = sorted(
            set(
                [str(path.relative_to(out)) for path in out.rglob("*") if path.is_file()]
                + ["manifest.json", "results.json"]
            )
        )
        manifest["output_files"] = output_files
        if any(path.endswith("trigram-index.bin") for path in output_files):
            raise RuntimeError("unexpected persistent production sidecar name in output")
        RUST113.write_json(out / "manifest.json", manifest)
        RUST113.write_json(out / "results.json", result)
        print("manifest: {}".format(out / "manifest.json"))
        print("results: {}".format(out / "results.json"))
        if result["status"] != "success":
            raise SystemExit(1)
    except Exception as error:
        result["status"] = "failed"
        result["failed_reasons"].append(str(error))
        result["elapsed_total_s"] = round(time.time() - started_at, 4)
        manifest["status"] = "failed"
        manifest["failed_reasons"] = result["failed_reasons"]
        try:
            if not (out / "manifest.json").exists():
                RUST113.write_json(out / "manifest.json", manifest)
                RUST113.write_json(out / "results.json", result)
        except OSError:
            pass
        raise SystemExit("sidecar harness failed: {}".format(error))


if __name__ == "__main__":
    main()
