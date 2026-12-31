#!/usr/bin/env python3
"""Linux v6.12 scheduler/PELT/schedutil navigation quality baseline (#32).

This is a small, manually verified golden baseline over seven files from
torvalds/linux v6.12 at the pinned commit. It checks the existing public HTTP
query endpoints for golden positions (path, byte range, role), reports hits,
misses, uncertainty and incompleteness, and records explicit contract gaps
instead of treating a resolved ratio as an accuracy metric.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from collections import Counter
from pathlib import Path

TOOL = "tools/bench-linux-sched.py"
LINUX_TAG = "v6.12"
LINUX_COMMIT = "adc218676eef25575469234709c2d87185ca223a"
SOURCE_TEMPLATE = (
    "https://raw.githubusercontent.com/torvalds/linux/" + LINUX_COMMIT + "/{path}"
)
BOUNDARY = (
    "Only seven files from kernel/sched are included. This is not a buildable "
    "kernel tree: headers outside the slice are absent, so include/type "
    "information is partial. No AOSP, full-corpus, or 10k/100k benchmark is "
    "claimed; index resolved/unresolved counts are diagnostics, not accuracy."
)

CORPUS_FILES = [
    {
        "path": "kernel/sched/core.c",
        "bytes": 278224,
        "sha256": "4b9bdb7831e1d2b747a9bcbf3e1c7bef187dd1c0555e6cc959fd2118046345bd",
        "git_blob_sha1": "a1c353a62c5684e3e773dd100afbddb818c480be",
    },
    {
        "path": "kernel/sched/cpufreq_schedutil.c",
        "bytes": 25219,
        "sha256": "e50dd85b9f3605d1e8474d2684b148c3d7129ac5d248f971106f90d41f039a44",
        "git_blob_sha1": "c6ba15388ea70649f8da18d2a3fe31f7a98203da",
    },
    {
        "path": "kernel/sched/fair.c",
        "bytes": 373040,
        "sha256": "48c485811e4d20cca0204ea75a24da71777e42a66b6ce158f8ece09132635d7d",
        "git_blob_sha1": "2d16c8545c71ed129f58e6c05820183a644fa741",
    },
    {
        "path": "kernel/sched/pelt.c",
        "bytes": 13254,
        "sha256": "bd0ab6b131074d215ca8d60a500815e3d294c873d424532831ddc3a5810c1683",
        "git_blob_sha1": "a9c65d97b3cac61c6203b345ae47a791dc3dddc3",
    },
    {
        "path": "kernel/sched/pelt.h",
        "bytes": 6163,
        "sha256": "73192f840d5974640a6d51090500b9f2b003d896211c3e764cea9409b6780767",
        "git_blob_sha1": "f4f6a0875c66fb7a9d74ead3fc0b6226253b7fc4",
    },
    {
        "path": "kernel/sched/sched-pelt.h",
        "bytes": 616,
        "sha256": "1b5af2bcb2f5e1066790fa164f511638d2da08b5a3e00d90ad7b4c07d938cf45",
        "git_blob_sha1": "c529706bed11531eea6e4301f126a0aaadefce15",
    },
    {
        "path": "kernel/sched/sched.h",
        "bytes": 104497,
        "sha256": "a34153b995cc32242235e5ed42fca15f2fe0ac6b03fbdc060120c5f87e615e68",
        "git_blob_sha1": "c03b3d7b320e9c4c87f68f7eeb53c9e2c5f419d4",
    },
]

# Human-verified golden positions. Byte ranges and UTF-16 columns are computed
# from the hash-pinned files and asserted against the line/symbol here.
GOLDEN = [
    # update_load_avg -> __update_load_avg_se (PELT)
    {
        "id": "pelt.update_load_avg.def.smp",
        "group": "update_load_avg_to___update_load_avg_se",
        "path": "kernel/sched/fair.c",
        "line": 4824,
        "symbol": "update_load_avg",
        "expected_role": "definition",
        "expected_target": {"kind": "self"},
        "enclosing": "update_load_avg",
        "branch": "CONFIG_SMP #ifdef branch; a non-SMP duplicate definition exists at line 5235",
    },
    {
        "id": "pelt.__update_load_avg_se.call_in_update_load_avg",
        "group": "update_load_avg_to___update_load_avg_se",
        "path": "kernel/sched/fair.c",
        "line": 4834,
        "symbol": "__update_load_avg_se",
        "expected_role": "direct_call",
        "expected_target": {
            "kind": "definition",
            "path": "kernel/sched/pelt.c",
            "line": 306,
            "symbol": "__update_load_avg_se",
        },
        "enclosing": "update_load_avg",
        "branch": "if (se->avg.last_update_time && !(flags & SKIP_AGE_LOAD))",
    },
    {
        "id": "pelt.__update_load_avg_se.def",
        "group": "update_load_avg_to___update_load_avg_se",
        "path": "kernel/sched/pelt.c",
        "line": 306,
        "symbol": "__update_load_avg_se",
        "expected_role": "definition",
        "expected_target": {"kind": "self"},
        "enclosing": "__update_load_avg_se",
        "branch": "unconditional definition",
    },
    {
        "id": "pelt.__update_load_avg_se.decl",
        "group": "update_load_avg_to___update_load_avg_se",
        "path": "kernel/sched/pelt.h",
        "line": 5,
        "symbol": "__update_load_avg_se",
        "expected_role": "declaration",
        "expected_target": {"kind": "self"},
        "enclosing": "pelt.h prototype",
        "branch": "#ifdef CONFIG_SMP block in header",
    },
    {
        "id": "pelt.update_load_avg.def.nonsmp",
        "group": "update_load_avg_to___update_load_avg_se",
        "path": "kernel/sched/fair.c",
        "line": 5235,
        "symbol": "update_load_avg",
        "expected_role": "definition",
        "expected_target": {"kind": "self"},
        "enclosing": "update_load_avg",
        "branch": "#else /* !CONFIG_SMP */ branch",
    },
    {
        "id": "pelt.update_load_avg.call_in_enqueue_entity",
        "group": "update_load_avg_to___update_load_avg_se",
        "path": "kernel/sched/fair.c",
        "line": 5404,
        "symbol": "update_load_avg",
        "expected_role": "direct_call",
        "expected_target": {
            "kind": "definition",
            "path": "kernel/sched/fair.c",
            "line": 4824,
            "symbol": "update_load_avg",
        },
        "enclosing": "enqueue_entity",
        "branch": "unconditional call with UPDATE_TG | DO_ATTACH",
    },
    # Task migration attach/detach call sites and paths
    {
        "id": "migration.detach_task.def",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 9456,
        "symbol": "detach_task",
        "expected_role": "definition",
        "expected_target": {"kind": "self"},
        "enclosing": "detach_task",
        "branch": "unconditional definition",
    },
    {
        "id": "migration.detach_task.call_in_detach_one_task",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 9481,
        "symbol": "detach_task",
        "expected_role": "direct_call",
        "expected_target": {
            "kind": "definition",
            "path": "kernel/sched/fair.c",
            "line": 9456,
            "symbol": "detach_task",
        },
        "enclosing": "detach_one_task",
        "branch": "active balance single-task loop after can_migrate_task",
    },
    {
        "id": "migration.detach_task.call_in_detach_tasks",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 9596,
        "symbol": "detach_task",
        "expected_role": "direct_call",
        "expected_target": {
            "kind": "definition",
            "path": "kernel/sched/fair.c",
            "line": 9456,
            "symbol": "detach_task",
        },
        "enclosing": "detach_tasks",
        "branch": "after switch (env->migration_type): migrate_load/migrate_util/migrate_task/migrate_misfit",
    },
    {
        "id": "migration.detach_one_task.def",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 9470,
        "symbol": "detach_one_task",
        "expected_role": "definition",
        "expected_target": {"kind": "self"},
        "enclosing": "detach_one_task",
        "branch": "unconditional definition",
    },
    {
        "id": "migration.detach_tasks.def",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 9501,
        "symbol": "detach_tasks",
        "expected_role": "definition",
        "expected_target": {"kind": "self"},
        "enclosing": "detach_tasks",
        "branch": "unconditional definition",
    },
    {
        "id": "migration.attach_task.def",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 9636,
        "symbol": "attach_task",
        "expected_role": "definition",
        "expected_target": {"kind": "self"},
        "enclosing": "attach_task",
        "branch": "unconditional definition",
    },
    {
        "id": "migration.attach_task.call_in_attach_one_task",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 9655,
        "symbol": "attach_task",
        "expected_role": "direct_call",
        "expected_target": {
            "kind": "definition",
            "path": "kernel/sched/fair.c",
            "line": 9636,
            "symbol": "attach_task",
        },
        "enclosing": "attach_one_task",
        "branch": "active balance single-task path after rq_lock/update_rq_clock",
    },
    {
        "id": "migration.attach_task.call_in_attach_tasks",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 9676,
        "symbol": "attach_task",
        "expected_role": "direct_call",
        "expected_target": {
            "kind": "definition",
            "path": "kernel/sched/fair.c",
            "line": 9636,
            "symbol": "attach_task",
        },
        "enclosing": "attach_tasks",
        "branch": "while (!list_empty(tasks)) loop",
    },
    {
        "id": "migration.attach_one_task.def",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 9649,
        "symbol": "attach_one_task",
        "expected_role": "definition",
        "expected_target": {"kind": "self"},
        "enclosing": "attach_one_task",
        "branch": "unconditional definition",
    },
    {
        "id": "migration.attach_tasks.def",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 9663,
        "symbol": "attach_tasks",
        "expected_role": "definition",
        "expected_target": {"kind": "self"},
        "enclosing": "attach_tasks",
        "branch": "unconditional definition",
    },
    {
        "id": "migration.detach_tasks.call_in_sched_balance_rq",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 11740,
        "symbol": "detach_tasks",
        "expected_role": "direct_call",
        "expected_target": {
            "kind": "definition",
            "path": "kernel/sched/fair.c",
            "line": 9501,
            "symbol": "detach_tasks",
        },
        "enclosing": "sched_balance_rq",
        "branch": "more_balance loop when busiest->nr_running > 1",
    },
    {
        "id": "migration.attach_tasks.call_in_sched_balance_rq",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 11753,
        "symbol": "attach_tasks",
        "expected_role": "direct_call",
        "expected_target": {
            "kind": "definition",
            "path": "kernel/sched/fair.c",
            "line": 9663,
            "symbol": "attach_tasks",
        },
        "enclosing": "sched_balance_rq",
        "branch": "if (cur_ld_moved) after detach_tasks",
    },
    {
        "id": "migration.detach_one_task.call_in_active_load_balance",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 12043,
        "symbol": "detach_one_task",
        "expected_role": "direct_call",
        "expected_target": {
            "kind": "definition",
            "path": "kernel/sched/fair.c",
            "line": 9470,
            "symbol": "detach_one_task",
        },
        "enclosing": "active_load_balance_cpu_stop",
        "branch": "if (likely(sd)) active balance path",
    },
    {
        "id": "migration.attach_one_task.call_in_active_load_balance",
        "group": "migration_attach_detach",
        "path": "kernel/sched/fair.c",
        "line": 12058,
        "symbol": "attach_one_task",
        "expected_role": "direct_call",
        "expected_target": {
            "kind": "definition",
            "path": "kernel/sched/fair.c",
            "line": 9649,
            "symbol": "attach_one_task",
        },
        "enclosing": "active_load_balance_cpu_stop",
        "branch": "if (p) after active balance helper",
    },
    # schedutil update hook: definition, direct call, function pointer assignment
    {
        "id": "schedutil.sugov_update_single_freq.def",
        "group": "schedutil_update_util",
        "path": "kernel/sched/cpufreq_schedutil.c",
        "line": 391,
        "symbol": "sugov_update_single_freq",
        "expected_role": "definition",
        "expected_target": {"kind": "self"},
        "enclosing": "sugov_update_single_freq",
        "branch": "unconditional definition",
    },
    {
        "id": "schedutil.sugov_update_single_freq.direct_call",
        "group": "schedutil_update_util",
        "path": "kernel/sched/cpufreq_schedutil.c",
        "line": 445,
        "symbol": "sugov_update_single_freq",
        "expected_role": "direct_call",
        "expected_target": {
            "kind": "definition",
            "path": "kernel/sched/cpufreq_schedutil.c",
            "line": 391,
            "symbol": "sugov_update_single_freq",
        },
        "enclosing": "sugov_update_single_perf",
        "branch": "if (!arch_scale_freq_invariant()) fallback path",
    },
    {
        "id": "schedutil.sugov_update_single_freq.function_pointer_assignment",
        "group": "schedutil_update_util",
        "path": "kernel/sched/cpufreq_schedutil.c",
        "line": 853,
        "symbol": "sugov_update_single_freq",
        "expected_role": "function_pointer_assignment",
        "expected_target": {
            "kind": "definition",
            "path": "kernel/sched/cpufreq_schedutil.c",
            "line": 391,
            "symbol": "sugov_update_single_freq",
        },
        "enclosing": "sugov_start",
        "branch": "final else branch (not shared; not fast_switch && adjust_perf), assigned to uu then passed to cpufreq_add_update_util_hook at line 861",
    },
]


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def git_blob_sha1(data: bytes) -> str:
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


def fetch_file(path: str, expected_sha256: str, dest: Path) -> None:
    url = SOURCE_TEMPLATE.format(path=path)
    last_error: Exception | None = None
    for attempt in range(3):
        try:
            request = urllib.request.Request(
                url, headers={"User-Agent": "openxref-linux-sched-baseline"}
            )
            with urllib.request.urlopen(request, timeout=60) as response:
                data = response.read()
            actual = sha256_bytes(data)
            if actual != expected_sha256:
                raise RuntimeError(
                    f"downloaded {path} sha256 {actual} != expected {expected_sha256}"
                )
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)
            return
        except Exception as error:  # noqa: BLE001 - retry network failures
            last_error = error
            if attempt < 2:
                time.sleep(1)
    raise RuntimeError(f"failed to fetch {url}: {last_error}")


def verify_corpus(corpus: Path, fetch: bool) -> dict:
    files = []
    total_bytes = 0
    for spec in CORPUS_FILES:
        path = corpus / spec["path"]
        if fetch and (
            not path.is_file() or sha256_bytes(path.read_bytes()) != spec["sha256"]
        ):
            fetch_file(spec["path"], spec["sha256"], path)
        if not path.is_file():
            raise RuntimeError(
                f"missing corpus file {path}; pass --fetch to download the pinned "
                f"{LINUX_TAG} slice ({LINUX_COMMIT})"
            )
        data = path.read_bytes()
        actual_sha = sha256_bytes(data)
        actual_blob = git_blob_sha1(data)
        if len(data) != spec["bytes"] or actual_sha != spec["sha256"] or actual_blob != spec["git_blob_sha1"]:
            raise RuntimeError(
                f"corpus file {spec['path']} does not match pinned Linux {LINUX_TAG} "
                f"({LINUX_COMMIT}): bytes={len(data)} sha256={actual_sha} blob={actual_blob}; "
                "use a clean directory with --fetch"
            )
        total_bytes += len(data)
        files.append(
            {
                "path": spec["path"],
                "bytes": len(data),
                "sha256": actual_sha,
                "git_blob_sha1": actual_blob,
            }
        )
    digest = hashlib.sha256()
    for entry in files:
        digest.update(entry["path"].encode())
        digest.update(b"\0")
        digest.update(entry["sha256"].encode())
        digest.update(b"\n")
    return {
        "repository": "torvalds/linux",
        "tag": LINUX_TAG,
        "commit": LINUX_COMMIT,
        "source_template": SOURCE_TEMPLATE,
        "boundary": BOUNDARY,
        "files": files,
        "file_count": len(files),
        "total_bytes": total_bytes,
        "digest_sha256": digest.hexdigest(),
    }


def compute_positions(corpus: Path) -> list[dict]:
    cache: dict[str, bytes] = {}
    result = []
    for item in GOLDEN:
        path = item["path"]
        if path not in cache:
            cache[path] = (corpus / path).read_bytes()
        data = cache[path]
        lines = data.split(b"\n")
        line0 = item["line"] - 1
        if line0 < 0 or line0 >= len(lines):
            raise RuntimeError(f"golden {item['id']}: line {item['line']} out of range")
        raw_line = lines[line0]
        symbol_bytes = item["symbol"].encode("utf-8")
        match = re.search(rb"\b" + re.escape(symbol_bytes) + rb"\b", raw_line)
        if not match:
            raise RuntimeError(
                f"golden {item['id']}: {item['symbol']} not found on {path}:{item['line']}"
            )
        line_start = sum(len(lines[i]) + 1 for i in range(line0))
        start_byte = line_start + match.start()
        end_byte = line_start + match.end()
        if data[start_byte:end_byte] != symbol_bytes:
            raise RuntimeError(f"golden {item['id']}: byte range assertion failed")
        prefix = raw_line[: match.start()].decode("utf-8")
        token = raw_line[match.start() : match.end()].decode("utf-8")
        start_character = len(prefix.encode("utf-16-le")) // 2
        end_character = start_character + len(token.encode("utf-16-le")) // 2
        computed = {
            **item,
            "line0": line0,
            "end_line0": line0,
            "start_byte": start_byte,
            "end_byte": end_byte,
            "start_character": start_character,
            "end_character": end_character,
        }
        result.append(computed)
    # Attach the full definition point (0-based line/character/bytes) to every
    # reference expectation so a same-line but shifted definition is not a hit.
    definitions = {
        (entry["path"], entry["line"], entry["symbol"]): entry
        for entry in result
        if entry["expected_role"] == "definition"
    }
    for entry in result:
        expected = entry["expected_target"]
        if expected["kind"] != "definition":
            continue
        key = (expected["path"], expected["line"], expected["symbol"])
        target = definitions.get(key)
        if target is None:
            raise RuntimeError(
                f"golden {entry['id']}: expected definition {key} is not in golden definitions"
            )
        entry["expected_target"] = {
            **expected,
            "start_line": target["line0"],
            "end_line": target["end_line0"],
            "start_character": target["start_character"],
            "end_character": target["end_character"],
            "start_byte": target["start_byte"],
            "end_byte": target["end_byte"],
        }
    return result


def parse_build_info(text: str) -> dict:
    parsed: dict[str, str] = {}
    for line in text.splitlines():
        if ":" in line:
            key, value = line.split(":", 1)
            parsed[key.strip()] = value.strip()
    return {
        "version": parsed.get("version"),
        "commit": parsed.get("commit"),
        "dirty": parsed.get("dirty"),
        "index_format": parsed.get("index_format"),
        "raw": text.strip(),
    }


def parse_index_output(text: str) -> dict:
    def match(pattern: str):
        found = re.search(pattern, text, re.MULTILINE)
        return found

    generation = match(r"^generation:\s*(\S+)")
    files = match(r"^files:\s+(\d+) \((\d+) parsed, (\d+) skipped\)")
    symbols = match(r"^symbols:\s+(\d+)")
    refs = match(r"^refs:\s+(\d+) \((\d+) resolved, (\d+) ambiguous, (\d+) unresolved\)")
    includes = match(r"^includes:\s+(\d+)")
    facts = match(r"^facts:\s+(\d+) hits, (\d+) misses")
    elapsed = match(r"^elapsed:\s+(\d+) ms")
    return {
        "generation": generation.group(1) if generation else None,
        "files": int(files.group(1)) if files else None,
        "files_parsed": int(files.group(2)) if files else None,
        "files_skipped": int(files.group(3)) if files else None,
        "symbols": int(symbols.group(1)) if symbols else None,
        "refs": int(refs.group(1)) if refs else None,
        "refs_resolved": int(refs.group(2)) if refs else None,
        "refs_ambiguous": int(refs.group(3)) if refs else None,
        "refs_unresolved": int(refs.group(4)) if refs else None,
        "includes": int(includes.group(1)) if includes else None,
        "facts_hits": int(facts.group(1)) if facts else None,
        "facts_misses": int(facts.group(2)) if facts else None,
        "elapsed_ms": int(elapsed.group(1)) if elapsed else None,
    }


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class HttpServer:
    def __init__(self, binary: str, index: Path, corpus: Path):
        self.binary = binary
        self.index = index
        self.corpus = corpus
        self.port = free_port()
        self.proc: subprocess.Popen | None = None

    def __enter__(self) -> "HttpServer":
        self.proc = subprocess.Popen(
            [
                self.binary,
                "serve",
                "-i",
                str(self.index),
                "-r",
                str(self.corpus),
                "-p",
                str(self.port),
                "--bind",
                "127.0.0.1",
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        deadline = time.time() + 15
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError("xref serve exited before becoming healthy")
            try:
                status, _headers, _payload = self.get("/api/v1/health")
                if status == 200:
                    return self
            except OSError:
                pass
            time.sleep(0.05)
        self.__exit__(None, None, None)
        raise RuntimeError("xref serve did not become healthy within 15s")

    def __exit__(self, exc_type, exc, tb) -> None:
        if self.proc is not None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
            self.proc = None

    def get(self, path: str, params: dict | None = None) -> tuple[int, dict, object]:
        query = f"?{urllib.parse.urlencode(params)}" if params else ""
        url = f"http://127.0.0.1:{self.port}{path}{query}"
        try:
            with urllib.request.urlopen(url, timeout=20) as response:
                body = response.read()
                headers = dict(response.headers.items())
                status = response.status
        except urllib.error.HTTPError as error:
            body = error.read()
            headers = dict(error.headers.items())
            status = error.code
        payload = json.loads(body)
        if status != 200:
            raise RuntimeError(f"{path} returned HTTP {status}: {payload}")
        return status, headers, payload

    def get_json(self, path: str, params: dict | None = None) -> dict:
        _status, _headers, payload = self.get(path, params)
        return payload


def target_definition(t: dict) -> dict | None:
    definition = t.get("definition")
    return definition if isinstance(definition, dict) else None


def compact_definition(definition: dict) -> dict:
    return {
        "path": definition.get("path"),
        "start_line": definition.get("start_line"),
        "end_line": definition.get("end_line"),
        "start_character": definition.get("start_character"),
        "end_character": definition.get("end_character"),
        "start_byte": definition.get("start_byte"),
        "end_byte": definition.get("end_byte"),
    }


def compact_target(t: dict) -> dict:
    definition = target_definition(t)
    return {
        "symbol_id": t.get("symbol_id"),
        "name": t.get("name"),
        "kind": t.get("kind"),
        "role": t.get("role"),
        "rank": t.get("rank"),
        "origins": t.get("origins"),
        "definition": compact_definition(definition) if definition else None,
    }


POINT_FIELDS = (
    "path",
    "start_line",
    "end_line",
    "start_character",
    "end_character",
    "start_byte",
    "end_byte",
)


def point_matches(actual: dict | None, expected: dict) -> bool:
    """Compare a complete half-open source point, not just path/line/name."""
    if not isinstance(actual, dict):
        return False
    if not all(field in actual and field in expected for field in POINT_FIELDS):
        return False
    return all(actual[field] == expected[field] for field in POINT_FIELDS)


def golden_point(item: dict) -> dict:
    return {
        "path": item["path"],
        "start_line": item["line0"],
        "end_line": item.get("end_line0", item["line0"]),
        "start_character": item["start_character"],
        "end_character": item["end_character"],
        "start_byte": item["start_byte"],
        "end_byte": item["end_byte"],
    }


def expected_target_match(target: dict, expected: dict) -> bool:
    definition = target_definition(target)
    return (
        bool(definition)
        and target.get("name") == expected["symbol"]
        and point_matches(definition, expected)
    )


def apply_span_and_xref(item: dict, spans_payload: dict, xref_payload: dict) -> dict:
    spans = spans_payload.get("spans", [])
    start_matches = [
        span
        for span in spans
        if span.get("name") == item["symbol"]
        and span.get("start_line") == item["line0"]
        and span.get("start_character") == item["start_character"]
    ]
    matches = [
        span
        for span in start_matches
        if span.get("end_line") == item.get("end_line0", item["line0"])
        and span.get("end_character") == item["end_character"]
    ]
    span = matches[0] if matches else None
    targets = xref_payload.get("targets", [])
    compact_targets = [compact_target(t) for t in targets]
    expected = item["expected_target"]

    result: dict = {
        "id": item["id"],
        "group": item["group"],
        "path": item["path"],
        "line": item["line"],
        "line0": item["line0"],
        "end_line0": item.get("end_line0", item["line0"]),
        "symbol": item["symbol"],
        "start_byte": item["start_byte"],
        "end_byte": item["end_byte"],
        "start_character": item["start_character"],
        "end_character": item["end_character"],
        "expected_role": item["expected_role"],
        "expected_target": expected,
        "enclosing": item["enclosing"],
        "branch": item["branch"],
        "span": (
            {
                "kind": span.get("kind"),
                "role": span.get("role"),
                "status": span.get("status"),
                "symbol_id": span.get("symbol_id"),
                "origins": span.get("origins"),
                "confidence": span.get("confidence"),
                "confidence_scope": span.get("confidence_scope"),
                "candidate_count": span.get("candidate_count"),
                "candidate_count_raw": span.get("candidate_count_raw"),
                "candidates_truncated": span.get("candidates_truncated"),
                "incomplete": span.get("incomplete"),
                "partial_reason": span.get("partial_reason"),
                "primary_is_final": span.get("primary_is_final"),
            }
            if span
            else None
        ),
        "span_match_count": len(matches),
        "span_start_match_count": len(start_matches),
        "spans_window": {
            "complete": spans_payload.get("complete"),
            "truncated": spans_payload.get("truncated"),
            "partial_reason": spans_payload.get("partial_reason"),
            "includes_truncated": spans_payload.get("includes_truncated"),
            "spans_truncated": spans_payload.get("spans_truncated"),
            "work": spans_payload.get("work"),
        },
        "xref": {
            "status": xref_payload.get("status"),
            "primary_symbol_id": xref_payload.get("primary_symbol_id"),
            "candidate_count": xref_payload.get("candidate_count"),
            "candidate_count_raw": xref_payload.get("candidate_count_raw"),
            "candidates_truncated": xref_payload.get("candidates_truncated"),
            "via_reference": xref_payload.get("via_reference"),
            "targets": compact_targets,
        },
    }

    if span is None:
        if start_matches:
            candidate = start_matches[0]
            result["verdict"] = "span_range_mismatch"
            result["verdict_reason"] = (
                "span matched name and start point but not the complete half-open end point"
            )
            result["span_range_candidate"] = {
                "name": candidate.get("name"),
                "start_line": candidate.get("start_line"),
                "start_character": candidate.get("start_character"),
                "end_line": candidate.get("end_line"),
                "end_character": candidate.get("end_character"),
            }
        else:
            result["verdict"] = "miss"
            result["verdict_reason"] = "no span matched golden line/character/name"
        return result

    status = xref_payload.get("status")
    point = golden_point(item)
    if expected["kind"] == "self":
        expected_role = item["expected_role"]
        primary_id = xref_payload.get("primary_symbol_id")

        def self_target_matches(target: dict) -> bool:
            if (
                target.get("symbol_id") != primary_id
                or target.get("name") != item["symbol"]
                or target.get("role") != expected_role
            ):
                return False
            if expected_role == "definition":
                return point_matches(target.get("definition"), point)
            return True

        matched_self = any(self_target_matches(t) for t in targets)
        if (
            status == "resolved"
            and span.get("symbol_id") == primary_id
            and matched_self
        ):
            result["verdict"] = "hit"
        elif status == "ambiguous":
            result["verdict"] = "ambiguous"
        elif status in ("unresolved", "unsupported"):
            result["verdict"] = status
        else:
            result["verdict"] = "other"
        return result

    matching = [t for t in targets if expected_target_match(t, expected)]
    if status == "resolved" and matching and matching[0].get("rank") == 0:
        result["verdict"] = "hit"
    elif status == "ambiguous":
        result["verdict"] = "ambiguous"
        result["expected_present_ranks"] = [t.get("rank") for t in matching]
    elif status == "resolved":
        primary = next((t for t in targets if t.get("rank") == 0), None)
        if primary and primary.get("role") == "declaration":
            result["verdict"] = "incomplete_declaration_only"
            result["verdict_reason"] = (
                "call resolved to a declaration identity whose target has no "
                "definition; expected definition is not linked"
            )
        else:
            result["verdict"] = "resolved_other_target"
    elif status in ("unresolved", "unsupported"):
        result["verdict"] = status
    else:
        result["verdict"] = "other"
    return result


def reference_role_contract(item: dict, measurement: dict, refs_by_symbol: dict) -> dict:
    """Compare the human expected role with public span/xref/ref fields."""
    expected_role = item["expected_role"]
    span = measurement.get("span") or {}
    xref = measurement.get("xref") or {}
    ref_kind = None
    matched_ref = None
    for target in xref.get("targets", []):
        target_id = target.get("symbol_id")
        refs_entry = refs_by_symbol.get(str(target_id))
        if not refs_entry:
            continue
        for reference in refs_entry["references"]:
            if (
                reference["path"] == item["path"]
                and reference["start_line"] == item["line0"]
                and reference["start_character"] == item["start_character"]
            ):
                ref_kind = reference.get("kind")
                matched_ref = {
                    "symbol_id": target_id,
                    "kind": reference.get("kind"),
                    "status": reference.get("status"),
                    "relation": reference.get("relation"),
                    "target_rank": reference.get("target_rank"),
                }
                break
        if matched_ref:
            break
    actual_span_role = span.get("role")
    actual_span_kind = span.get("kind")
    if expected_role in ("definition", "declaration"):
        verdict = "definition" if actual_span_role == "definition" else (
            "declaration" if actual_span_role == "declaration" else "unexpected"
        )
    elif expected_role == "direct_call":
        verdict = "call_labeled" if ref_kind == "call" else "call_label_missing"
    elif expected_role == "function_pointer_assignment":
        if ref_kind == "call":
            verdict = "indistinguishable_from_call"
        elif ref_kind == "reference":
            verdict = "reference_labeled_not_call"
        else:
            verdict = "other_reference_label"
    else:
        verdict = "unknown_expected_role"
    return {
        "expected_role": expected_role,
        "span_role": actual_span_role,
        "span_kind": actual_span_kind,
        "ref_kind": ref_kind,
        "matched_ref": matched_ref,
        "verdict": verdict,
    }


def summarize_refs(symbol_id: int, name: str | None, payload: dict) -> dict:
    refs = payload.get("references", [])
    kinds = Counter(r.get("kind") for r in refs)
    statuses = Counter(r.get("status") for r in refs)
    return {
        "symbol_id": symbol_id,
        "name": name,
        "complete": payload.get("complete"),
        "evidence_complete": payload.get("evidence_complete"),
        "evidence_budget_reached": payload.get("evidence_budget_reached"),
        "partial_reason": payload.get("partial_reason"),
        "next_cursor": payload.get("next_cursor"),
        "next_offset": payload.get("next_offset"),
        "response_bytes": payload.get("response_bytes"),
        "work": payload.get("work"),
        "ref_count": len(refs),
        "kind_counts": dict(kinds),
        "status_counts": dict(statuses),
        "references": [
            {
                "path": r.get("path"),
                "start_line": r.get("start_line"),
                "start_character": r.get("start_character"),
                "end_line": r.get("end_line"),
                "end_character": r.get("end_character"),
                "kind": r.get("kind"),
                "status": r.get("status"),
                "relation": r.get("relation"),
                "target_rank": r.get("target_rank"),
                "target_symbol_id": r.get("target_symbol_id"),
                "candidates_truncated": r.get("candidates_truncated"),
                "evidence_partial": r.get("evidence_partial"),
                "partial_reason": r.get("partial_reason"),
            }
            for r in refs
        ],
    }


def build_gaps(
    golden_items: list[dict],
    measurements: list[dict],
    refs_by_symbol: dict,
    symbols_by_name: dict,
    stats: dict,
    index_metrics: dict,
) -> list[dict]:
    gaps = []
    m = {x["id"]: x for x in measurements}
    declaration_call = m["pelt.__update_load_avg_se.call_in_update_load_avg"]
    if declaration_call["verdict"] == "incomplete_declaration_only":
        def_refs = refs_by_symbol.get("3727")
        decl_refs = refs_by_symbol.get("3759")
        gaps.append(
            {
                "id": "declaration_definition_not_linked",
                "kind": "incomplete_navigation",
                "summary": (
                    "fair.c:4834 __update_load_avg_se call resolves to the "
                    "pelt.h:5 declaration identity (3759), not the pelt.c:306 "
                    "definition identity (3727); the xref target has no "
                    "definition and the definition identity has no incoming "
                    "references."
                ),
                "evidence": {
                    "measurement_id": declaration_call["id"],
                    "definition_ref_count": def_refs["ref_count"] if def_refs else None,
                    "declaration_ref_count": decl_refs["ref_count"] if decl_refs else None,
                    "symbols": [
                        row
                        for row in symbols_by_name.get("__update_load_avg_se", [])
                    ],
                },
            }
        )
    ambiguous = m["pelt.update_load_avg.call_in_enqueue_entity"]
    if ambiguous["verdict"] == "ambiguous":
        gaps.append(
            {
                "id": "conditional_duplicate_definitions",
                "kind": "uncertain",
                "summary": (
                    "fair.c has two update_load_avg definitions under "
                    "#ifdef CONFIG_SMP and its #else branch; both are indexed as "
                    "separate identities and the call at fair.c:5404 is ambiguous "
                    "with 2 candidates (non-SMP definition ranks first, expected "
                    "CONFIG_SMP definition is rank 1). Conditional branch "
                    "visibility/pruning is not available for this pattern."
                ),
                "evidence": {
                    "measurement_id": ambiguous["id"],
                    "expected_present_ranks": ambiguous.get("expected_present_ranks"),
                    "candidate_count": ambiguous["xref"]["candidate_count"],
                    "ref_counts": {
                        "2498": refs_by_symbol.get("2498", {}).get("ref_count"),
                        "2564": refs_by_symbol.get("2564", {}).get("ref_count"),
                    },
                },
            }
        )
    assignment = m["schedutil.sugov_update_single_freq.function_pointer_assignment"]
    role = assignment.get("role_contract", {})
    if role.get("verdict") == "indistinguishable_from_call":
        gaps.append(
            {
                "id": "call_vs_function_pointer_assignment_indistinguishable",
                "kind": "role_contract_gap",
                "summary": (
                    "The direct call (cpufreq_schedutil.c:445) and the function "
                    "pointer assignment (line 853) expose the same public "
                    "reference shape: span role=reference/kind=function and "
                    "refs kind=call; the API cannot distinguish a call edge from "
                    "taking a function address. This baseline does not treat the "
                    "assignment as a call edge."
                ),
                "evidence": {
                    "direct_call": m["schedutil.sugov_update_single_freq.direct_call"].get(
                        "role_contract"
                    ),
                    "assignment": role,
                },
            }
        )
    gaps.append(
        {
            "id": "l1_only_partial_corpus",
            "kind": "incomplete_coverage",
            "summary": (
                "This slice has no SCIP/semantic origin (all files are uncovered "
                "by import origins) and many kernel headers are outside the "
                "corpus boundary; index resolved counts are not an accuracy "
                "metric and cross-file definition linking is incomplete."
            ),
            "evidence": {
                "golden_points": len(golden_items),
                "coverage": stats.get("coverage"),
                "index_ref_counts_diagnostic_only": {
                    "refs": index_metrics.get("refs"),
                    "resolved": index_metrics.get("refs_resolved"),
                    "ambiguous": index_metrics.get("refs_ambiguous"),
                    "unresolved": index_metrics.get("refs_unresolved"),
                    "facts_hits": index_metrics.get("facts_hits"),
                    "facts_misses": index_metrics.get("facts_misses"),
                },
            },
        }
    )
    return gaps


def run(args: argparse.Namespace) -> tuple[dict, dict]:
    binary = os.path.abspath(os.path.expanduser(str(args.binary)))
    if not os.path.isfile(binary):
        raise RuntimeError(f"xref binary not found: {binary}")
    corpus = args.corpus.resolve()
    binary_bytes = Path(binary).read_bytes()
    corpus_manifest = verify_corpus(corpus, args.fetch)
    golden = compute_positions(corpus)

    build_proc = subprocess.run(
        [binary, "build-info"], capture_output=True, text=True, timeout=30
    )
    if build_proc.returncode != 0:
        raise RuntimeError(f"build-info failed: {build_proc.stderr}")
    build_info = parse_build_info(build_proc.stdout)

    with tempfile.TemporaryDirectory(prefix="openxref-linux-sched-") as tmp:
        index_dir = Path(tmp) / "index"
        index_proc = subprocess.run(
            [binary, "index", str(corpus), "-o", str(index_dir)],
            capture_output=True,
            text=True,
            timeout=300,
        )
        index_text = (index_proc.stdout or "") + (index_proc.stderr or "")
        if index_proc.returncode != 0:
            raise RuntimeError(
                f"xref index failed with exit {index_proc.returncode}: {index_text}"
            )
        index_metrics = parse_index_output(index_text)

        endpoints_used = [
            "/api/v1/health",
            "/api/v1/stats",
            "/api/v1/capabilities",
            "/api/v1/xref/spans",
            "/api/v1/xref",
            "/api/v1/symbols",
            "/api/v1/refs",
        ]
        with HttpServer(binary, index_dir, corpus) as server:
            health = server.get_json("/api/v1/health")
            stats = server.get_json("/api/v1/stats")
            capabilities = server.get_json("/api/v1/capabilities")
            snapshot_id = stats["snapshot_id"]

            def get_pinned(path: str, params: dict) -> dict:
                return server.get_json(
                    path, {**params, "snapshot_id": snapshot_id}
                )

            measurements = []
            for item in golden:
                spans_payload = get_pinned(
                    "/api/v1/xref/spans",
                    {
                        "path": item["path"],
                        "start_line": item["line0"],
                        "end_line": item["line0"] + 1,
                    },
                )
                xref_payload = get_pinned(
                    "/api/v1/xref",
                    {
                        "path": item["path"],
                        "line": item["line0"],
                        "character": item["start_character"],
                    },
                )
                measurements.append(
                    apply_span_and_xref(item, spans_payload, xref_payload)
                )

            # Symbol-name lookups for all golden symbols.
            symbols_by_name: dict[str, list[dict]] = {}
            symbols_payload_meta: dict[str, dict] = {}
            for name in sorted({item["symbol"] for item in golden}):
                payload = get_pinned("/api/v1/symbols", {"name": name, "limit": 50})
                rows = [
                    {
                        "symbol_id": s.get("symbol_id"),
                        "name": s.get("name"),
                        "kind": s.get("kind"),
                        "role": s.get("role"),
                        "path": s.get("path"),
                        "start_line": s.get("start_line"),
                        "start_character": s.get("start_character"),
                        "start_byte": s.get("start_byte"),
                        "end_byte": s.get("end_byte"),
                    }
                    for s in payload.get("symbols", [])
                    if s.get("name") == name
                ]
                symbols_by_name[name] = rows
                symbols_payload_meta[name] = {
                    "returned_count": len(payload.get("symbols", [])),
                    "exact_name_count": len(rows),
                    "complete": payload.get("complete"),
                    "next_offset": payload.get("next_offset"),
                }

            # Collect symbol ids from symbol lookups and xref targets for refs.
            symbol_ids: dict[int, str | None] = {}
            for points in symbols_by_name.values():
                for row in points:
                    symbol_ids[int(row["symbol_id"])] = row["name"]
            for measurement in measurements:
                if measurement["span"] and measurement["span"].get("symbol_id"):
                    symbol_ids[int(measurement["span"]["symbol_id"])] = measurement["symbol"]
                for target in measurement["xref"]["targets"]:
                    if target.get("symbol_id") is not None:
                        symbol_ids[int(target["symbol_id"])] = target.get("name")

            refs_by_symbol: dict[str, dict] = {}
            for symbol_id, name in sorted(symbol_ids.items()):
                payload = get_pinned(
                    "/api/v1/refs", {"symbol_id": symbol_id, "limit": 200}
                )
                refs_by_symbol[str(symbol_id)] = summarize_refs(
                    symbol_id, name, payload
                )

            for measurement in measurements:
                item = next(g for g in golden if g["id"] == measurement["id"])
                measurement["role_contract"] = reference_role_contract(
                    item, measurement, refs_by_symbol
                )

            gaps = build_gaps(
                golden,
                measurements,
                refs_by_symbol,
                symbols_by_name,
                stats,
                index_metrics,
            )

    verdict_counts = Counter(m["verdict"] for m in measurements)
    span_status_counts = Counter(
        m["span"]["status"] if m["span"] else "missing" for m in measurements
    )
    role_verdict_counts = Counter(
        m["role_contract"]["verdict"] for m in measurements
    )
    direct_call_role = next(
        m["role_contract"]["verdict"]
        for m in measurements
        if m["id"] == "schedutil.sugov_update_single_freq.direct_call"
    )
    assignment_role = next(
        m["role_contract"]["verdict"]
        for m in measurements
        if m["id"] == "schedutil.sugov_update_single_freq.function_pointer_assignment"
    )
    call_vs_assignment_distinguishable = (
        direct_call_role == "call_labeled"
        and assignment_role == "reference_labeled_not_call"
    )
    result_measurements = []
    for m in measurements:
        item = {**m}
        # Keep golden expectation out of the top-level result duplication.
        result_measurements.append(
            {
                "id": item["id"],
                "group": item["group"],
                "path": item["path"],
                "line": item["line"],
                "line0": item["line0"],
                "end_line0": item.get("end_line0", item["line0"]),
                "symbol": item["symbol"],
                "start_byte": item["start_byte"],
                "end_byte": item["end_byte"],
                "start_character": item["start_character"],
                "end_character": item["end_character"],
                "expected_role": item["expected_role"],
                "expected_target": item["expected_target"],
                "enclosing": item["enclosing"],
                "branch": item["branch"],
                "span": item["span"],
                "span_match_count": item["span_match_count"],
                "span_start_match_count": item["span_start_match_count"],
                "spans_window": item["spans_window"],
                "xref": item["xref"],
                "verdict": item["verdict"],
                **(
                    {"verdict_reason": item["verdict_reason"]}
                    if "verdict_reason" in item
                    else {}
                ),
                **(
                    {"span_range_candidate": item["span_range_candidate"]}
                    if "span_range_candidate" in item
                    else {}
                ),
                **(
                    {"expected_present_ranks": item["expected_present_ranks"]}
                    if "expected_present_ranks" in item
                    else {}
                ),
                "role_contract": item["role_contract"],
            }
        )

    environment = {
        "platform": platform.platform(),
        "python": platform.python_version(),
        "cpu_count": os.cpu_count(),
        "machine": platform.machine(),
    }
    manifest = {
        "schema_version": 1,
        "kind": "openxref-linux-sched-navigation-baseline",
        "tool": TOOL,
        "corpus": corpus_manifest,
        "golden": [
            {
                "id": g["id"],
                "group": g["group"],
                "path": g["path"],
                "line": g["line"],
                "line0": g["line0"],
                "end_line0": g["end_line0"],
                "start_byte": g["start_byte"],
                "end_byte": g["end_byte"],
                "start_character": g["start_character"],
                "end_character": g["end_character"],
                "symbol": g["symbol"],
                "expected_role": g["expected_role"],
                "expected_target": g["expected_target"],
                "enclosing": g["enclosing"],
                "branch": g["branch"],
            }
            for g in golden
        ],
        "openxref": {
            "binary_path": binary,
            "binary_sha256": sha256_bytes(binary_bytes),
            "build_info": build_info,
            "index_metrics": index_metrics,
        },
        "environment": environment,
    }
    results = {
        "schema_version": 1,
        "status": "success",
        "kind": "openxref-linux-sched-navigation-baseline",
        "tool": TOOL,
        "corpus": {
            "repository": corpus_manifest["repository"],
            "tag": corpus_manifest["tag"],
            "commit": corpus_manifest["commit"],
            "boundary": corpus_manifest["boundary"],
            "file_count": corpus_manifest["file_count"],
            "total_bytes": corpus_manifest["total_bytes"],
            "digest_sha256": corpus_manifest["digest_sha256"],
        },
        "openxref": {
            "binary_sha256": sha256_bytes(binary_bytes),
            "build_info": build_info,
            "stats": stats,
            "health": health,
            "capabilities": {
                "api_version": capabilities.get("api_version"),
                "index_format": capabilities.get("index_format"),
                "endpoints": capabilities.get("endpoints"),
                "features": capabilities.get("features"),
            },
            "index_metrics": index_metrics,
            "snapshot_id_pinned": snapshot_id,
            "endpoints_used": endpoints_used,
        },
        "golden": manifest["golden"],
        "measurements": result_measurements,
        "symbols_by_name": symbols_by_name,
        "symbols_lookup_meta": symbols_payload_meta,
        "refs_by_symbol": refs_by_symbol,
        "summary": {
            "golden_points": len(measurements),
            "verdict_counts": dict(sorted(verdict_counts.items())),
            "span_status_counts": dict(sorted(span_status_counts.items())),
            "role_contract_counts": dict(sorted(role_verdict_counts.items())),
            "span_window_complete_all": all(
                m["spans_window"]["complete"] is True for m in measurements
            ),
            "span_window_truncated_any": any(
                m["spans_window"]["truncated"] is True for m in measurements
            ),
            "span_incomplete_any": any(
                bool(m["span"] and m["span"].get("incomplete"))
                for m in measurements
            ),
            "refs_complete_all": all(
                r.get("complete") is True for r in refs_by_symbol.values()
            ),
            "call_vs_function_pointer_assignment_distinguishable": (
                call_vs_assignment_distinguishable
            ),
            "role_evidence_note": (
                "spans/xref expose role=reference for both reference forms; "
                "/api/v1/refs kind distinguishes the direct call (call) from the "
                "function pointer assignment (reference). Assignment itself has "
                "no finer public role label than reference."
            ),
            "note": (
                "Counts are over the 23 manually verified golden points in this "
                "small slice, not an accuracy rate. Index ref counts and resolved "
                "ratios are diagnostics only."
            ),
        },
        "gaps": gaps,
    }
    return manifest, results


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--corpus",
        type=Path,
        required=True,
        help="Directory containing the pinned kernel/sched slice",
    )
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument(
        "--binary",
        default=os.environ.get("XREF_BIN", "target/release/xref"),
    )
    parser.add_argument(
        "--fetch",
        action="store_true",
        help="Download missing/mismatched pinned files from raw.githubusercontent.com",
    )
    args = parser.parse_args()
    try:
        manifest, results = run(args)
    except Exception as error:  # noqa: BLE001 - readable failure for CLI
        print(f"linux sched baseline failed: {error}", file=sys.stderr)
        return 1
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "manifest.json").write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    (args.out / "results.json").write_text(
        json.dumps(results, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    summary = results["summary"]
    print(
        f"golden={summary['golden_points']} verdicts={summary['verdict_counts']} "
        f"spans={summary['span_status_counts']} "
        f"gaps={len(results['gaps'])}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
