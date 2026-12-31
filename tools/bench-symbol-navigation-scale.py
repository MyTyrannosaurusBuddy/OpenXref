#!/usr/bin/env python3
"""Fixed-snapshot symbol navigation scale and recall benchmark (#257).

Benchmark/validator-only: no production Rust/SQL/index/schema/deployment
changes.  It reuses the validated #256 safety/HTTP/deadline/archive patterns
(tools/bench-navigation-scale.py) and the #111 symbol-substring oracle model
(tools/bench-symbol-substring-recall.py) without modifying either file.

Corpus ladder:
  - deterministic synthetic 10k/100k *indexed symbols* ladder (never a file
    count masquerading as symbols); file counts are derived to hit the exact
    symbol target and actual SQLite/manifest symbols are verified;
  - public Linux v6.12 sched 7-file Git slice (explicit upstream revision);
  - small real Git A/B fixture for rename, same-name moved locations, fixed pin
    and cross-generation symbol-id ownership;
  - 1M is resource-preflight-only unless explicit --allow-1m opt-in (never run
    in this delivery; no fabricated 1M measurements).

Routes (real loopback HTTP, fixed pin):
  GET /api/v1/symbols                       legacy LIKE substring + role/limit/offset
  GET /api/v1/symbols/name-prefix           literal prefix Top-K
  GET /api/v1/symbols/name-substring        --symbol-name-substring opt-in
  GET /api/v1/symbols/name-qualified        --symbol-name-qualified opt-in
  GET /api/v1/symbols/location              single-identity located/404

Oracle facts come from generated/Git source content and read-only SQLite
symbols/symbol_locations/files rows, never from HTTP answers.  The offline
verifier independently re-derives expected responses/outcomes/work/recall from
those raw oracle facts + reconstructed source text, freezes the complete query
matrix and canonical controls, checks event body/deadline/summary/identity/
scale/allowlist, and rejects coordinated tampering.
"""

from __future__ import annotations

import argparse
import base64
import bisect
import copy
import gzip
import hashlib
import importlib.util
import io
import json
import math
import os
import re
import shutil
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

SCRIPT_PATH = Path(__file__).resolve()
REPO_ROOT = SCRIPT_PATH.parent.parent


def _load_tool(module_name: str, filename: str):
    path = SCRIPT_PATH.with_name(filename)
    spec = importlib.util.spec_from_file_location(module_name, path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load {filename}")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


NAV = _load_tool("xref_symbol_nav_nav", "bench-navigation-scale.py")
RECALL = _load_tool("xref_symbol_nav_recall", "bench-symbol-substring-recall.py")

SCHEMA_VERSION = 1
KIND = "openxref-symbol-navigation-scale-benchmark"
HARNESS_NAME = "tools/bench-symbol-navigation-scale.py"
SYNTHETIC_GENERATOR_VERSION = 2
DEFAULT_SEED = 20261230
MIN_WARM_SAMPLES = 20
DEFAULT_WARMUP = 1
DEFAULT_WARM = 20
DEFAULT_REOPENED = 1
DEFAULT_HTTP_TIMEOUT_S = 30.0
SCAN_BUDGET = RECALL.SCAN_BUDGET  # 4096
WRONG_PIN = "wrong-pin-000000"
UNKNOWN_LOCATION_ID = "9000000000000000000"

OUTPUT_MARKER_NAME = ".openxref-symbol-navigation-scale-output.json"
OUTPUT_MARKER_KIND = "openxref-symbol-navigation-scale-output"
OUTPUT_MARKER_SCHEMA_VERSION = 1

ROUTE_SYMBOLS = "/api/v1/symbols"
ROUTE_PREFIX = "/api/v1/symbols/name-prefix"
ROUTE_SUBSTRING = "/api/v1/symbols/name-substring"
ROUTE_QUALIFIED = "/api/v1/symbols/name-qualified"
ROUTE_LOCATION = "/api/v1/symbols/location"

REQUIRED_ROUTES = (
    ROUTE_SYMBOLS,
    ROUTE_PREFIX,
    ROUTE_SUBSTRING,
    ROUTE_QUALIFIED,
    ROUTE_LOCATION,
)

ALLOWED_PARAM_KEYS = {
    "snapshot_id",
    "name",
    "role",
    "limit",
    "offset",
    "prefix",
    "substring",
    "container",
    "symbol_id",
}

KIND_SYNTHETIC = "synthetic-symbols"
KIND_LINUX = "git-public-linux-v6.12-sched"
KIND_SMOKE = "git-smoke-symbol-ab"
KIND_NAMES = {
    KIND_SYNTHETIC: "synthetic",
    KIND_LINUX: "linux",
    KIND_SMOKE: "smoke",
}

LINUX_SLICE_FILES = NAV.LINUX_SLICE_FILES
LINUX_EMBED_TEXT_ALL = True

BenchError = NAV.BenchError
fail = NAV.fail


class VerificationError(ValueError):
    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


def _require(cond: bool, code: str, message: str) -> None:
    if not cond:
        raise VerificationError(code, message)


def _exact_keys(obj: Any, keys: set[str], code: str, context: str) -> None:
    _require(isinstance(obj, dict), code, f"{context} must be object")
    actual = set(obj.keys())
    _require(
        actual == keys,
        code,
        f"{context} keys mismatch: missing={sorted(keys - actual)} extra={sorted(actual - keys)}",
    )


# ---------------------------------------------------------------------------
# Deterministic synthetic symbol corpus
# ---------------------------------------------------------------------------

OVERLOAD_TYPES = [
    "int", "long", "short", "char", "float", "double",
    "unsigned int", "unsigned long", "long long", "unsigned char",
    "signed char", "bool", "int *", "const int *", "int &",
    "const int &", "long *", "char *", "void *", "const void *",
    "double *", "float *", "unsigned short", "long double", "volatile int",
]

SPECIAL_ORDER = [
    "00_special/a_budget.py",
    "00_special/unicode.py",
    "00_special/cases.py",
    "00_special/a_overloads.hpp",
    "00_special/a_overloads.cpp",
    "00_special/a_operator.hpp",
    "00_special/a_decl.hpp",
    "00_special/density.py",
    "00_special/free_a.py",
    "00_special/free_b.py",
]

_SPECIAL_CACHE: dict[str, str] | None = None


def synthetic_special_files() -> dict[str, str]:
    global _SPECIAL_CACHE
    if _SPECIAL_CACHE is not None:
        return _SPECIAL_CACHE
    files: dict[str, str] = {}
    budget_lines = []
    for n in range(20):
        budget_lines.extend(
            [
                f"class ZBudgetClass_{n:02d}:",
                "    def A_budget_exact(self):",
                f"        return {n}",
            ]
        )
    budget_lines.extend(
        [
            "def A_rare_unique():",
            "    return 1",
            "def A_long_substring_symbol_abcdefghijklmnopqrstuvwxyz_0123456789_ABCDEFGHIJKLMNOPQRSTUVWXYZ_long_name():",
            "    return 2",
            "def A_CaseName():",
            "    return 3",
            "def A_casename():",
            "    return 4",
            "def A_caf\u00e9_unique():",
            "    return 5",
            "def A_cafe\u0301_unique():",
            "    return 6",
            "def A_\u4e2d\u6587_unique():",
            "    return 7",
        ]
    )
    files["00_special/a_budget.py"] = "\n".join(budget_lines) + "\n"
    files["00_special/unicode.py"] = (
        "class A_Caf\u00e9Class:\n"
        "    def A_shared_unicode(self):\n"
        "        return 1\n"
        "class A_Cafe\u0301Class:\n"
        "    def A_shared_unicode(self):\n"
        "        return 2\n"
        "class A_\u4e2d\u6587\u7c7b:\n"
        "    def A_shared_unicode(self):\n"
        "        return 3\n"
        "def \u4e2d\u6587\u51fd\u6570():\n"
        "    return 4\n"
    )
    files["00_special/cases.py"] = (
        "class A_CaseBox:\n"
        "    def A_case_method(self):\n"
        "        return 1\n"
        "class A_casebox:\n"
        "    def A_case_method(self):\n"
        "        return 2\n"
        "def A_UpperUnique():\n"
        "    return 3\n"
        "def A_lowerunique():\n"
        "    return 4\n"
    )
    hpp = ["class A_OverloadBox {", "public:"]
    cpp = []
    for idx, ctype in enumerate(OVERLOAD_TYPES):
        hpp.append(f"    int A_shared_method({ctype} p{idx});")
        cpp.append(
            f"int A_OverloadBox::A_shared_method({ctype} p{idx}) {{ return {idx}; }}"
        )
    hpp.append("};")
    hpp.append("class A_OtherBox {")
    hpp.append("public:")
    cpp.append("")
    for idx, ctype in enumerate(["int", "long", "double"]):
        hpp.append(f"    int A_shared_method({ctype} p{idx});")
        cpp.append(
            f"int A_OtherBox::A_shared_method({ctype} p{idx}) {{ return {idx}; }}"
        )
    hpp.append("};")
    files["00_special/a_overloads.hpp"] = "\n".join(hpp) + "\n"
    files["00_special/a_overloads.cpp"] = "\n".join(cpp) + "\n"
    files["00_special/a_operator.hpp"] = (
        "class A_OperatorBox {\n"
        "public:\n"
        "    int operator+(int x) { return x; }\n"
        "    int operator%(int x) { return x; }\n"
        "    int operator new(int x) { return x; }\n"
        "    int operator==(int x) { return x; }\n"
        "};\n"
    )
    files["00_special/a_decl.hpp"] = (
        "class A_DeclBox {\n"
        "public:\n"
        "    int A_decl_only(int z);\n"
        "};\n"
    )
    density = []
    for n in range(4200):
        density.extend(
            [
                f"class HotClass{n:04d}:",
                "    def hot_density_name():",
                f"        return {n % 97}",
            ]
        )
    files["00_special/density.py"] = "\n".join(density) + "\n"
    files["00_special/free_a.py"] = (
        "def free_unqualified():\n"
        "    return 1\n"
        "def zzz_late_needle():\n"
        "    return 9\n"
    )
    files["00_special/free_b.py"] = (
        "def free_unqualified():\n"
        "    return 2\n"
    )
    _SPECIAL_CACHE = files
    return _SPECIAL_CACHE


def _seed_hash(seed: int, index: int) -> bytes:
    return hashlib.sha256(f"{seed}:{index}".encode("utf-8")).digest()


# Measured fixed contribution of the ten special source files above under the
# pinned clean release extractor.  The synthetic ladder target is indexed
# symbols, never a file count masquerading as symbols: the remaining symbols
# are filled deterministically with four-symbol bulk C files plus an optional
# 1..3-symbol fill file, and the report/verifier bind the exact target to the
# raw SQLite symbols count.
SPECIAL_INDEXED_SYMBOLS = 8614
BULK_SYMBOLS_PER_FILE = 4


def synthetic_bulk_content(bulk_index: int, seed: int) -> str:
    h = _seed_hash(seed, bulk_index)
    return (
        f"/* synthetic symbol navigation corpus bulk {bulk_index} seed {seed} */\n"
        f"int AaaHotCommon(int x) {{ return x + {h[0]}; }}\n"
        f"int rare_{bulk_index:06d}(int y) {{ return y + {h[1]}; }}\n"
    )


def synthetic_lang_for_path(path: str) -> str:
    if path.endswith(".py"):
        return "python"
    if path.endswith(".cpp"):
        return "c++"
    if path.endswith(".hpp"):
        return "c++"
    if path.endswith(".c"):
        return "c"
    return "other"


def synthetic_fill_content(fill_symbols: int, seed: int) -> str:
    lines = [f"# synthetic fill symbols {fill_symbols} seed {seed}"]
    for n in range(fill_symbols):
        lines.extend([f"def fill_symbol_{n}():", f"    return {n}"])
    return "\n".join(lines) + "\n"


MIN_SYNTHETIC_SYMBOLS = 10_000


def synthetic_layout(target_symbols: int) -> dict[str, int]:
    if isinstance(target_symbols, bool) or not isinstance(target_symbols, int):
        raise ValueError("target_symbols must be an integer")
    if target_symbols < MIN_SYNTHETIC_SYMBOLS:
        raise ValueError(
            f"synthetic target must be >= {MIN_SYNTHETIC_SYMBOLS} indexed symbols"
        )
    remaining = target_symbols - SPECIAL_INDEXED_SYMBOLS
    bulk_files, fill_symbols = divmod(remaining, BULK_SYMBOLS_PER_FILE)
    return {
        "target_symbols": target_symbols,
        "special_files": len(SPECIAL_ORDER),
        "special_symbols": SPECIAL_INDEXED_SYMBOLS,
        "bulk_files": bulk_files,
        "bulk_symbols_per_file": BULK_SYMBOLS_PER_FILE,
        "fill_symbols": fill_symbols,
        "files": len(SPECIAL_ORDER) + bulk_files + (1 if fill_symbols else 0),
    }


def synthetic_path_for(index: int, target_symbols: int) -> str:
    layout = synthetic_layout(target_symbols)
    if index < 0 or index >= layout["files"]:
        raise IndexError(index)
    if index < len(SPECIAL_ORDER):
        return SPECIAL_ORDER[index]
    bulk_index = index - len(SPECIAL_ORDER)
    if bulk_index < layout["bulk_files"]:
        return f"bulk/d{bulk_index // 1000:04d}/f{bulk_index:06d}.c"
    return f"bulk/fill/fill_{layout['fill_symbols']}.py"


def synthetic_text_for(index: int, target_symbols: int, seed: int) -> str:
    layout = synthetic_layout(target_symbols)
    if index < 0 or index >= layout["files"]:
        raise IndexError(index)
    if index < len(SPECIAL_ORDER):
        return synthetic_special_files()[SPECIAL_ORDER[index]]
    bulk_index = index - len(SPECIAL_ORDER)
    if bulk_index < layout["bulk_files"]:
        return synthetic_bulk_content(bulk_index, seed)
    return synthetic_fill_content(layout["fill_symbols"], seed)


def synthetic_mtime_for(index: int) -> int:
    return 1_700_100_000_000 + index * 1000


def synthetic_file_count(target_symbols: int) -> int:
    return synthetic_layout(target_symbols)["files"]


def synthetic_entry_at(index: int, target_symbols: int, seed: int) -> dict[str, Any]:
    path = synthetic_path_for(index, target_symbols)
    text = synthetic_text_for(index, target_symbols, seed)
    return {
        "path": path,
        "lang": synthetic_lang_for_path(path),
        "text": text,
        "size": len(text.encode("utf-8")),
        "mtime": synthetic_mtime_for(index),
        "sha256": hashlib.sha256(text.encode("utf-8")).hexdigest(),
    }


def synthetic_source_lookup(path: str, target_symbols: int, seed: int) -> str:
    layout = synthetic_layout(target_symbols)
    special = synthetic_special_files()
    if path in special:
        return special[path]
    m = re.fullmatch(r"bulk/d(\d{4})/f(\d{6})\.c", path)
    if m:
        bulk_index = int(m.group(2))
        if bulk_index >= layout["bulk_files"]:
            raise KeyError(path)
        if bulk_index // 1000 != int(m.group(1)):
            raise KeyError(path)
        return synthetic_bulk_content(bulk_index, seed)
    if layout["fill_symbols"] and path == (
        f"bulk/fill/fill_{layout['fill_symbols']}.py"
    ):
        return synthetic_fill_content(layout["fill_symbols"], seed)
    raise KeyError(path)


def synthetic_source_digest(target_symbols: int, seed: int) -> str:
    layout = synthetic_layout(target_symbols)
    h = hashlib.sha256()
    for index in range(layout["files"]):
        path = synthetic_path_for(index, target_symbols)
        text = synthetic_text_for(index, target_symbols, seed)
        h.update(path.encode("utf-8"))
        h.update(b"\0")
        h.update(hashlib.sha256(text.encode("utf-8")).hexdigest().encode("ascii"))
        h.update(b"\n")
    return h.hexdigest()


def synthetic_source_metadata(entries_like: list[dict[str, Any]] | None = None) -> dict[str, Any]:
    return {}


# ---------------------------------------------------------------------------
# Small real Git A/B smoke fixture
# ---------------------------------------------------------------------------


def smoke_files(generation: str) -> dict[str, str]:
    pad = "" if generation == "A" else "\n# generation B adds location shift lines\n\n"
    shared_py = (
        f"{pad}class SharedBox:\n"
        "    def run(self):\n"
        "        return 1\n"
        "class OtherBox:\n"
        "    def run(self):\n"
        "        return 2\n"
        "def shared_position():\n"
        "    return 3\n"
    )
    cpp_hpp = (
        "class LocBox {\n"
        "public:\n"
        "    int decl_method(int x);\n"
        "    int operator+(int x) { return x; }\n"
        "    int operator%(int x) { return x; }\n"
        "    int operator new(int x) { return x; }\n"
        "};\n"
    )
    cpp_src = (
        f"{pad}#include \"cpp_shared.hpp\"\n"
        "int LocBox::decl_method(int x) { return x; }\n"
        "int free_unqualified() { return 4; }\n"
    )
    unicode_py = (
        "class Caf\u00e9:\n"
        "    def m\u00e9thode(self):\n"
        "        return 1\n"
        "class Cafe\u0301:\n"
        "    def me\u0301thode(self):\n"
        "        return 2\n"
        "def \u4e2d\u6587\u51fd\u6570():\n"
        "    return 3\n"
    )
    files = {
        "lib/py_shared.py": shared_py,
        "lib/cpp_shared.hpp": cpp_hpp,
        "lib/cpp_shared.cpp": cpp_src,
        "lib/unicode.py": unicode_py,
        "lib/unqualified.py": "def free_unqualified():\n    return 5\n",
    }
    if generation == "A":
        files["lib/rename_old.py"] = "def renamed_alpha():\n    return 1\n"
    else:
        files["lib/rename_new.py"] = "def renamed_alpha():\n    return 2\n"
        files["lib/added_b.py"] = "def added_beta():\n    return 3\n"
    return files


def smoke_source_lookup(generation: str, path: str) -> str:
    files = smoke_files(generation)
    if path not in files:
        raise KeyError(path)
    return files[path]


def smoke_source_digest(generation: str) -> str:
    files = smoke_files(generation)
    h = hashlib.sha256()
    for path in sorted(files, key=lambda p: p.encode("utf-8")):
        h.update(path.encode("utf-8"))
        h.update(b"\0")
        h.update(hashlib.sha256(files[path].encode("utf-8")).hexdigest().encode("ascii"))
        h.update(b"\n")
    return h.hexdigest()


def smoke_mtimes(generation: str, paths: list[str]) -> dict[str, int]:
    base = 1_700_200_000_000 if generation == "A" else 1_700_300_000_000
    return {
        p: base + idx * 1000
        for idx, p in enumerate(sorted(paths, key=lambda x: x.encode("utf-8")))
    }


# ---------------------------------------------------------------------------
# Query specs (frozen per fixture/generation; location ids from raw targets)
# ---------------------------------------------------------------------------


def _spec(
    query_id: str,
    route: str,
    variant: str,
    category: str,
    tags: list[str],
    params: dict[str, Any],
    location_selector: str | None = None,
) -> dict[str, Any]:
    item = {
        "query_id": query_id,
        "route": route,
        "variant": variant,
        "category": category,
        "tags": tags,
        "params": params,
    }
    if location_selector is not None:
        item["_location_selector"] = location_selector
    return item


LONG_SYMBOL_NAME = (
    "A_long_substring_symbol_abcdefghijklmnopqrstuvwxyz_0123456789_"
    "ABCDEFGHIJKLMNOPQRSTUVWXYZ_long_name"
)


def target_selectors_for_fixture(fixture_kind: str, label: str) -> dict[str, dict[str, Any]]:
    if fixture_kind == KIND_SYNTHETIC:
        return {
            "overload_def": {
                "name": "A_shared_method",
                "container": "A_OverloadBox",
            },
            "decl_only": {"name": "A_decl_only", "container": "A_DeclBox"},
            "rare_unique": {"name": "A_rare_unique", "container": None},
            "unicode_cn": {"name": "A_\u4e2d\u6587_unique", "container": None},
            "operator_space": {"name": "operator new", "container": "A_OperatorBox"},
        }
    if fixture_kind == KIND_LINUX:
        return {
            "overload_def": {
                "name": "__update_load_avg_se",
                "container": None,
            },
            "decl_only": {
                "name": "uclamp_rq_inc_id",
                "container": "uclamp_rq_inc",
            },
            "rare_unique": {"name": "yield_task_fair", "container": None},
            "unicode_cn": {"name": "rq", "container": None},
            "operator_space": {"name": "rq", "container": None},
        }
    if fixture_kind == KIND_SMOKE:
        return {
            "overload_def": {
                "name": "decl_method",
                "container": "LocBox",
            },
            "decl_only": {
                "name": "decl_method",
                "container": "LocBox",
            },
            "rare_unique": {"name": "shared_position", "container": None},
            "unicode_cn": {"name": "\u4e2d\u6587\u51fd\u6570", "container": None},
            "operator_space": {"name": "operator new", "container": "LocBox"},
            "rename_target": {"name": "renamed_alpha", "container": None},
        }
    raise AssertionError(fixture_kind)


def synthetic_symbol_query_specs() -> list[dict[str, Any]]:
    return [
        # Legacy /api/v1/symbols
        _spec("s-symbols-hot", ROUTE_SYMBOLS, "legacy_substring", "high_frequency",
              ["symbols", "legacy", "high_frequency"], {"name": "AaaHotCommon", "limit": 50}),
        _spec("s-symbols-hot-offset", ROUTE_SYMBOLS, "legacy_substring_offset", "high_frequency",
              ["symbols", "legacy", "offset"], {"name": "AaaHotCommon", "limit": 20, "offset": 100}),
        _spec("s-symbols-overload-def", ROUTE_SYMBOLS, "legacy_role", "same_name",
              ["symbols", "legacy", "same_name", "role_definition"],
              {"name": "A_shared_method", "role": "definition", "limit": 20}),
        _spec("s-symbols-overload-decl", ROUTE_SYMBOLS, "legacy_role", "same_name",
              ["symbols", "legacy", "same_name", "role_declaration"],
              {"name": "A_shared_method", "role": "declaration", "limit": 100}),
        _spec("s-symbols-clamp500", ROUTE_SYMBOLS, "legacy_limit_clamp", "same_name",
              ["symbols", "legacy", "limit_clamp"],
              {"name": "A_shared_method", "limit": 600}),
        _spec("s-symbols-rare", ROUTE_SYMBOLS, "legacy_substring", "rare",
              ["symbols", "legacy", "rare"], {"name": "A_rare_unique", "limit": 20}),
        _spec("s-symbols-case", ROUTE_SYMBOLS, "legacy_substring", "case",
              ["symbols", "legacy", "case"], {"name": "A_CASENAME", "limit": 20}),
        _spec("s-symbols-space", ROUTE_SYMBOLS, "legacy_substring", "literal_space",
              ["symbols", "legacy", "literal_space"], {"name": "operator new", "limit": 20}),
        _spec("s-symbols-percent", ROUTE_SYMBOLS, "legacy_substring", "literal_percent",
              ["symbols", "legacy", "literal_percent"], {"name": "operator%", "limit": 20}),
        _spec("s-symbols-plus", ROUTE_SYMBOLS, "legacy_substring", "literal_plus",
              ["symbols", "legacy", "literal_plus"], {"name": "operator+", "limit": 20}),
        _spec("s-symbols-nfc", ROUTE_SYMBOLS, "legacy_substring", "nfc",
              ["symbols", "legacy", "nfc"], {"name": "A_caf\u00e9_unique", "limit": 20}),
        _spec("s-symbols-nfd", ROUTE_SYMBOLS, "legacy_substring", "nfd",
              ["symbols", "legacy", "nfd"], {"name": "A_cafe\u0301_unique", "limit": 20}),
        _spec("s-symbols-unicode", ROUTE_SYMBOLS, "legacy_substring", "unicode",
              ["symbols", "legacy", "unicode"], {"name": "A_\u4e2d\u6587_unique", "limit": 20}),
        _spec("s-symbols-nohit", ROUTE_SYMBOLS, "legacy_substring", "no_hit",
              ["symbols", "legacy", "no_hit"], {"name": "zzz_no_such_symbol_xyz", "limit": 50}),
        # name-prefix
        _spec("s-prefix-hot-k20", ROUTE_PREFIX, "prefix_top_k", "high_frequency",
              ["prefix", "high_frequency"], {"prefix": "AaaHot", "limit": 20}),
        _spec("s-prefix-hot-k100", ROUTE_PREFIX, "prefix_top_k", "high_frequency",
              ["prefix", "high_frequency", "max_k"], {"prefix": "AaaHot", "limit": 100}),
        _spec("s-prefix-overload", ROUTE_PREFIX, "prefix_top_k", "same_name",
              ["prefix", "same_name", "overloads"], {"prefix": "A_shared_method", "limit": 20}),
        _spec("s-prefix-rare", ROUTE_PREFIX, "prefix_top_k", "rare",
              ["prefix", "rare"], {"prefix": "A_rare_unique", "limit": 20}),
        _spec("s-prefix-case-upper", ROUTE_PREFIX, "prefix_top_k", "case",
              ["prefix", "case"], {"prefix": "A_CaseName", "limit": 20}),
        _spec("s-prefix-case-lower", ROUTE_PREFIX, "prefix_top_k", "case",
              ["prefix", "case"], {"prefix": "A_casename", "limit": 20}),
        _spec("s-prefix-nfc", ROUTE_PREFIX, "prefix_top_k", "nfc",
              ["prefix", "nfc"], {"prefix": "A_caf\u00e9", "limit": 20}),
        _spec("s-prefix-nfd", ROUTE_PREFIX, "prefix_top_k", "nfd",
              ["prefix", "nfd"], {"prefix": "A_cafe\u0301", "limit": 20}),
        _spec("s-prefix-unicode", ROUTE_PREFIX, "prefix_top_k", "unicode",
              ["prefix", "unicode"], {"prefix": "A_\u4e2d\u6587", "limit": 20}),
        _spec("s-prefix-space", ROUTE_PREFIX, "prefix_top_k", "literal_space",
              ["prefix", "literal_space"], {"prefix": "operator ", "limit": 20}),
        _spec("s-prefix-percent", ROUTE_PREFIX, "prefix_top_k", "literal_percent",
              ["prefix", "literal_percent"], {"prefix": "operator%", "limit": 20}),
        _spec("s-prefix-plus", ROUTE_PREFIX, "prefix_top_k", "literal_plus",
              ["prefix", "literal_plus"], {"prefix": "operator+", "limit": 20}),
        _spec("s-prefix-density-k100", ROUTE_PREFIX, "prefix_top_k", "high_density",
              ["prefix", "high_density", "max_k"], {"prefix": "hot_density_name", "limit": 100}),
        _spec("s-prefix-nohit", ROUTE_PREFIX, "prefix_top_k", "no_hit",
              ["prefix", "no_hit"], {"prefix": "zzz_no_such_prefix", "limit": 20}),
        # name-substring
        _spec("s-substr-hot-k20", ROUTE_SUBSTRING, "substring_top_k", "high_frequency",
              ["substring", "high_frequency", "truncated"], {"substring": "AaaHotCommon", "limit": 20}),
        _spec("s-substr-hot-k100", ROUTE_SUBSTRING, "substring_top_k", "high_frequency",
              ["substring", "high_frequency", "max_k"], {"substring": "AaaHotCommon", "limit": 100}),
        _spec("s-substr-overload-k20", ROUTE_SUBSTRING, "substring_top_k", "same_name",
              ["substring", "same_name", "truncated"], {"substring": "A_shared_method", "limit": 20}),
        _spec("s-substr-budget-full-k", ROUTE_SUBSTRING, "substring_top_k", "budget_partial_full_k",
              ["substring", "budget_partial_full_k", "budget_exhausted"],
              {"substring": "A_budget_exact", "limit": 20}),
        _spec("s-substr-budget-k1", ROUTE_SUBSTRING, "substring_top_k", "k_boundary",
              ["substring", "k1", "truncated"], {"substring": "A_budget_exact", "limit": 1}),
        _spec("s-substr-rare", ROUTE_SUBSTRING, "substring_top_k", "rare",
              ["substring", "rare", "budget_exhausted"], {"substring": "A_rare_unique", "limit": 20}),
        _spec("s-substr-long", ROUTE_SUBSTRING, "substring_top_k", "long_substring",
              ["substring", "long_substring"], {"substring": LONG_SYMBOL_NAME, "limit": 20}),
        _spec("s-substr-case-upper", ROUTE_SUBSTRING, "substring_top_k", "case",
              ["substring", "case"], {"substring": "A_CaseName", "limit": 20}),
        _spec("s-substr-case-lower", ROUTE_SUBSTRING, "substring_top_k", "case",
              ["substring", "case"], {"substring": "A_casename", "limit": 20}),
        _spec("s-substr-nfc", ROUTE_SUBSTRING, "substring_top_k", "nfc",
              ["substring", "nfc"], {"substring": "A_caf\u00e9_unique", "limit": 20}),
        _spec("s-substr-nfd", ROUTE_SUBSTRING, "substring_top_k", "nfd",
              ["substring", "nfd"], {"substring": "A_cafe\u0301_unique", "limit": 20}),
        _spec("s-substr-unicode", ROUTE_SUBSTRING, "substring_top_k", "unicode",
              ["substring", "unicode"], {"substring": "\u4e2d\u6587", "limit": 20}),
        _spec("s-substr-space", ROUTE_SUBSTRING, "substring_top_k", "literal_space",
              ["substring", "literal_space", "outside_budget", "partial_empty_with_oracle_matches"],
              {"substring": " ", "limit": 20}),
        _spec("s-substr-percent", ROUTE_SUBSTRING, "substring_top_k", "literal_percent",
              ["substring", "literal_percent", "outside_budget", "partial_empty_with_oracle_matches"],
              {"substring": "%", "limit": 20}),
        _spec("s-substr-plus", ROUTE_SUBSTRING, "substring_top_k", "literal_plus",
              ["substring", "literal_plus", "outside_budget", "partial_empty_with_oracle_matches"],
              {"substring": "+", "limit": 20}),
        _spec("s-substr-density", ROUTE_SUBSTRING, "substring_top_k", "high_density",
              ["substring", "high_density", "outside_budget", "partial_empty_with_oracle_matches"],
              {"substring": "hot_density_name", "limit": 20}),
        _spec("s-substr-late", ROUTE_SUBSTRING, "substring_top_k", "outside_budget",
              ["substring", "outside_budget", "partial_empty_with_oracle_matches"],
              {"substring": "zzz_late_needle", "limit": 20}),
        _spec("s-substr-nohit", ROUTE_SUBSTRING, "substring_top_k", "no_hit",
              ["substring", "no_hit", "budget_exhausted"], {"substring": "zzz_no_such_symbol_xyz", "limit": 20}),
        _spec("s-substr-unicode-nohit", ROUTE_SUBSTRING, "substring_top_k", "no_hit",
              ["substring", "no_hit", "unicode"], {"substring": "\u4e0d\u5b58\u5728\u7684\u7b26\u53f7\u67e5\u8be2_257", "limit": 20}),
        # name-qualified
        _spec("s-qual-overload-k20", ROUTE_QUALIFIED, "qualified_exact", "same_name",
              ["qualified", "same_name", "overloads", "truncated"],
              {"container": "A_OverloadBox", "name": "A_shared_method", "limit": 20}),
        _spec("s-qual-overload-k100", ROUTE_QUALIFIED, "qualified_exact", "same_name",
              ["qualified", "same_name", "overloads", "complete"],
              {"container": "A_OverloadBox", "name": "A_shared_method", "limit": 100}),
        _spec("s-qual-other-container", ROUTE_QUALIFIED, "qualified_exact", "same_name",
              ["qualified", "same_name", "different_container", "complete"],
              {"container": "A_OtherBox", "name": "A_shared_method", "limit": 20}),
        _spec("s-qual-density-first", ROUTE_QUALIFIED, "qualified_exact", "high_density",
              ["qualified", "high_density", "budget_exhausted"],
              {"container": "HotClass0000", "name": "hot_density_name", "limit": 20}),
        _spec("s-qual-density-boundary-4095", ROUTE_QUALIFIED, "qualified_exact", "budget_boundary",
              ["qualified", "high_density", "budget_boundary"],
              {"container": "HotClass4095", "name": "hot_density_name", "limit": 20}),
        _spec("s-qual-density-outside", ROUTE_QUALIFIED, "qualified_exact", "outside_budget",
              ["qualified", "high_density", "outside_budget", "partial_empty_with_oracle_matches"],
              {"container": "HotClass4096", "name": "hot_density_name", "limit": 20}),
        _spec("s-qual-density-late", ROUTE_QUALIFIED, "qualified_exact", "outside_budget",
              ["qualified", "high_density", "outside_budget", "partial_empty_with_oracle_matches"],
              {"container": "HotClass4199", "name": "hot_density_name", "limit": 20}),
        _spec("s-qual-missing-unqualified", ROUTE_QUALIFIED, "qualified_exact", "missing_qualification_metadata",
              ["qualified", "missing_qualification_metadata", "not_no_match"],
              {"container": "NoSuchContainer", "name": "free_unqualified", "limit": 20}),
        _spec("s-qual-nohit", ROUTE_QUALIFIED, "qualified_exact", "no_hit",
              ["qualified", "no_hit"], {"container": "A_OverloadBox", "name": "no_such_qualified_name", "limit": 20}),
        _spec("s-qual-case-upper", ROUTE_QUALIFIED, "qualified_exact", "case",
              ["qualified", "case"], {"container": "A_CaseBox", "name": "A_case_method", "limit": 20}),
        _spec("s-qual-case-lower", ROUTE_QUALIFIED, "qualified_exact", "case",
              ["qualified", "case"], {"container": "A_casebox", "name": "A_case_method", "limit": 20}),
        _spec("s-qual-unicode-nfc", ROUTE_QUALIFIED, "qualified_exact", "nfc",
              ["qualified", "nfc", "unicode"], {"container": "A_Caf\u00e9Class", "name": "A_shared_unicode", "limit": 20}),
        _spec("s-qual-unicode-nfd", ROUTE_QUALIFIED, "qualified_exact", "nfd",
              ["qualified", "nfd", "unicode"], {"container": "A_Cafe\u0301Class", "name": "A_shared_unicode", "limit": 20}),
        _spec("s-qual-unicode-cn", ROUTE_QUALIFIED, "qualified_exact", "unicode",
              ["qualified", "unicode"], {"container": "A_\u4e2d\u6587\u7c7b", "name": "A_shared_unicode", "limit": 20}),
        _spec("s-qual-operator-space", ROUTE_QUALIFIED, "qualified_exact", "literal_space",
              ["qualified", "literal_space"], {"container": "A_OperatorBox", "name": "operator new", "limit": 20}),
        _spec("s-qual-operator-percent", ROUTE_QUALIFIED, "qualified_exact", "literal_percent",
              ["qualified", "literal_percent"], {"container": "A_OperatorBox", "name": "operator%", "limit": 20}),
        _spec("s-qual-operator-plus", ROUTE_QUALIFIED, "qualified_exact", "literal_plus",
              ["qualified", "literal_plus"], {"container": "A_OperatorBox", "name": "operator+", "limit": 20}),
        _spec("s-qual-limit1", ROUTE_QUALIFIED, "qualified_exact", "k_boundary",
              ["qualified", "k1", "truncated"],
              {"container": "A_OverloadBox", "name": "A_shared_method", "limit": 1}),
        # location
        _spec("s-loc-overload", ROUTE_LOCATION, "location_lookup", "same_name",
              ["location", "same_name", "definition"],
              {"symbol_id": "__TARGET__"}, location_selector="overload_def"),
        _spec("s-loc-decl-only", ROUTE_LOCATION, "location_lookup", "declaration_role",
              ["location", "declaration"],
              {"symbol_id": "__TARGET__"}, location_selector="decl_only"),
        _spec("s-loc-rare", ROUTE_LOCATION, "location_lookup", "rare",
              ["location", "rare"], {"symbol_id": "__TARGET__"}, location_selector="rare_unique"),
        _spec("s-loc-unicode", ROUTE_LOCATION, "location_lookup", "unicode",
              ["location", "unicode"], {"symbol_id": "__TARGET__"}, location_selector="unicode_cn"),
        _spec("s-loc-operator-space", ROUTE_LOCATION, "location_lookup", "literal_space",
              ["location", "literal_space"], {"symbol_id": "__TARGET__"}, location_selector="operator_space"),
        _spec("s-loc-unknown", ROUTE_LOCATION, "location_unknown", "no_hit",
              ["location", "no_hit", "not_found"], {"symbol_id": UNKNOWN_LOCATION_ID}),
    ]


def linux_symbol_query_specs() -> list[dict[str, Any]]:
    return [
        _spec("l-symbols-hot-rq", ROUTE_SYMBOLS, "legacy_substring", "high_frequency",
              ["symbols", "legacy", "high_frequency"], {"name": "rq", "limit": 50}),
        _spec("l-symbols-hot-rq-offset", ROUTE_SYMBOLS, "legacy_substring_offset", "high_frequency",
              ["symbols", "legacy", "offset"], {"name": "rq", "limit": 20, "offset": 20}),
        _spec("l-symbols-rare", ROUTE_SYMBOLS, "legacy_substring", "rare",
              ["symbols", "legacy", "rare"], {"name": "__update_load_avg_se", "limit": 20}),
        _spec("l-symbols-decl", ROUTE_SYMBOLS, "legacy_role", "rare",
              ["symbols", "legacy", "role_declaration"],
              {"name": "uclamp_rq_inc_id", "role": "declaration", "limit": 20}),
        _spec("l-symbols-case", ROUTE_SYMBOLS, "legacy_substring", "case",
              ["symbols", "legacy", "case"], {"name": "TASK_STRUCT", "limit": 20}),
        _spec("l-symbols-space-nohit", ROUTE_SYMBOLS, "legacy_substring", "no_hit",
              ["symbols", "legacy", "literal_space", "no_hit"],
              {"name": "no such linux symbol", "limit": 20}),
        _spec("l-symbols-nohit", ROUTE_SYMBOLS, "legacy_substring", "no_hit",
              ["symbols", "legacy", "no_hit"], {"name": "zzz_no_such_linux_symbol", "limit": 20}),
        _spec("l-prefix-sched-k20", ROUTE_PREFIX, "prefix_top_k", "high_frequency",
              ["prefix", "high_frequency"], {"prefix": "sched", "limit": 20}),
        _spec("l-prefix-sched-k100", ROUTE_PREFIX, "prefix_top_k", "high_frequency",
              ["prefix", "high_frequency", "max_k"], {"prefix": "sched", "limit": 100}),
        _spec("l-prefix-rare", ROUTE_PREFIX, "prefix_top_k", "rare",
              ["prefix", "rare"], {"prefix": "__update_load_avg", "limit": 20}),
        _spec("l-prefix-case", ROUTE_PREFIX, "prefix_top_k", "case",
              ["prefix", "case"], {"prefix": "SCHED", "limit": 20}),
        _spec("l-prefix-space-nohit", ROUTE_PREFIX, "prefix_top_k", "no_hit",
              ["prefix", "literal_space", "no_hit"], {"prefix": "no such prefix", "limit": 20}),
        _spec("l-prefix-nohit", ROUTE_PREFIX, "prefix_top_k", "no_hit",
              ["prefix", "no_hit"], {"prefix": "zzz_no_such_prefix", "limit": 20}),
        _spec("l-substr-rq", ROUTE_SUBSTRING, "substring_top_k", "high_frequency",
              ["substring", "high_frequency", "truncated"], {"substring": "rq", "limit": 20}),
        _spec("l-substr-task", ROUTE_SUBSTRING, "substring_top_k", "high_frequency",
              ["substring", "high_frequency", "truncated"], {"substring": "task", "limit": 20}),
        _spec("l-substr-a", ROUTE_SUBSTRING, "substring_top_k", "short_substring",
              ["substring", "short_substring", "truncated"], {"substring": "a", "limit": 20}),
        _spec("l-substr-rare", ROUTE_SUBSTRING, "substring_top_k", "rare",
              ["substring", "rare", "budget_exhausted"], {"substring": "__update_load_avg_se", "limit": 20}),
        _spec("l-substr-pelt", ROUTE_SUBSTRING, "substring_top_k", "rare",
              ["substring", "rare", "budget_exhausted"], {"substring": "pelt", "limit": 20}),
        _spec("l-substr-outside", ROUTE_SUBSTRING, "substring_top_k", "outside_budget",
              ["substring", "outside_budget", "partial_empty_with_oracle_matches"],
              {"substring": "yield_task_fair", "limit": 20}),
        _spec("l-substr-outside-many", ROUTE_SUBSTRING, "substring_top_k", "outside_budget",
              ["substring", "outside_budget", "partial_empty_with_oracle_matches"],
              {"substring": "task_struct", "limit": 20}),
        _spec("l-substr-case-upper", ROUTE_SUBSTRING, "substring_top_k", "case",
              ["substring", "case", "budget_exhausted"], {"substring": "ACTIVE", "limit": 20}),
        _spec("l-substr-nohit", ROUTE_SUBSTRING, "substring_top_k", "no_hit",
              ["substring", "no_hit", "budget_exhausted"], {"substring": "zzz_no_such_linux_symbol", "limit": 20}),
        _spec("l-substr-unicode-nohit", ROUTE_SUBSTRING, "substring_top_k", "no_hit",
              ["substring", "no_hit", "unicode"], {"substring": "\u4e0d\u5b58\u5728\u7684\u7b26\u53f7", "limit": 20}),
        _spec("l-qual-rq-lock", ROUTE_QUALIFIED, "qualified_exact", "rare",
              ["qualified", "complete"], {"container": "rq", "name": "__lock", "limit": 20}),
        _spec("l-qual-clamp-id", ROUTE_QUALIFIED, "qualified_exact", "same_name",
              ["qualified", "same_name", "truncated"],
              {"container": "uclamp_eff_value", "name": "clamp_id", "limit": 1}),
        _spec("l-qual-other-container", ROUTE_QUALIFIED, "qualified_exact", "same_name",
              ["qualified", "different_container", "complete"],
              {"container": "uclamp_update_active", "name": "clamp_id", "limit": 20}),
        _spec("l-qual-missing-unqualified", ROUTE_QUALIFIED, "qualified_exact", "missing_qualification_metadata",
              ["qualified", "missing_qualification_metadata", "not_no_match"],
              {"container": "NoSuchContainer", "name": "rq", "limit": 20}),
        _spec("l-qual-nohit", ROUTE_QUALIFIED, "qualified_exact", "no_hit",
              ["qualified", "no_hit"], {"container": "rq", "name": "no_such_qualified_linux", "limit": 20}),
        _spec("l-loc-def", ROUTE_LOCATION, "location_lookup", "same_name",
              ["location", "definition"], {"symbol_id": "__TARGET__"}, location_selector="overload_def"),
        _spec("l-loc-decl", ROUTE_LOCATION, "location_lookup", "declaration_role",
              ["location", "declaration"], {"symbol_id": "__TARGET__"}, location_selector="decl_only"),
        _spec("l-loc-rare", ROUTE_LOCATION, "location_lookup", "rare",
              ["location", "rare"], {"symbol_id": "__TARGET__"}, location_selector="rare_unique"),
        _spec("l-loc-unknown", ROUTE_LOCATION, "location_unknown", "no_hit",
              ["location", "no_hit", "not_found"], {"symbol_id": UNKNOWN_LOCATION_ID}),
    ]


def smoke_symbol_query_specs() -> list[dict[str, Any]]:
    specs: list[dict[str, Any]] = []
    # Generation A queries.
    specs.extend([
        _spec("a-symbols-run", ROUTE_SYMBOLS, "legacy_substring", "same_name",
              ["symbols", "legacy", "same_name", "generation_a"], {"name": "run", "limit": 20}),
        _spec("a-symbols-shared-position", ROUTE_SYMBOLS, "legacy_substring", "same_path",
              ["symbols", "legacy", "same_path", "generation_a"], {"name": "shared_position", "limit": 20}),
        _spec("a-symbols-rename", ROUTE_SYMBOLS, "legacy_substring", "rename_before",
              ["symbols", "legacy", "rename_before", "generation_a"], {"name": "renamed_alpha", "limit": 20}),
        _spec("a-symbols-decl", ROUTE_SYMBOLS, "legacy_role", "declaration_role",
              ["symbols", "legacy", "role_declaration", "generation_a"],
              {"name": "decl_method", "role": "declaration", "limit": 20}),
        _spec("a-symbols-nohit", ROUTE_SYMBOLS, "legacy_substring", "no_hit",
              ["symbols", "legacy", "no_hit", "generation_a"], {"name": "zzz_no_such_smoke_symbol", "limit": 20}),
        _spec("a-prefix-run", ROUTE_PREFIX, "prefix_top_k", "rare",
              ["prefix", "generation_a"], {"prefix": "run", "limit": 20}),
        _spec("a-prefix-rename", ROUTE_PREFIX, "prefix_top_k", "rename_before",
              ["prefix", "rename_before", "generation_a"], {"prefix": "renamed_", "limit": 20}),
        _spec("a-prefix-unicode-nfc", ROUTE_PREFIX, "prefix_top_k", "nfc",
              ["prefix", "nfc", "generation_a"], {"prefix": "Caf\u00e9", "limit": 20}),
        _spec("a-prefix-unicode-nfd", ROUTE_PREFIX, "prefix_top_k", "nfd",
              ["prefix", "nfd", "generation_a"], {"prefix": "Cafe\u0301", "limit": 20}),
        _spec("a-prefix-space", ROUTE_PREFIX, "prefix_top_k", "literal_space",
              ["prefix", "literal_space", "generation_a"], {"prefix": "operator ", "limit": 20}),
        _spec("a-prefix-nohit", ROUTE_PREFIX, "prefix_top_k", "no_hit",
              ["prefix", "no_hit", "generation_a"], {"prefix": "zzz_no_such_prefix", "limit": 20}),
        _spec("a-substr-run", ROUTE_SUBSTRING, "substring_top_k", "same_name",
              ["substring", "same_name", "complete", "generation_a"], {"substring": "run", "limit": 20}),
        _spec("a-substr-rename", ROUTE_SUBSTRING, "substring_top_k", "rename_before",
              ["substring", "rename_before", "generation_a"], {"substring": "renamed_alpha", "limit": 20}),
        _spec("a-substr-nfc", ROUTE_SUBSTRING, "substring_top_k", "nfc",
              ["substring", "nfc", "generation_a"], {"substring": "m\u00e9thode", "limit": 20}),
        _spec("a-substr-nfd", ROUTE_SUBSTRING, "substring_top_k", "nfd",
              ["substring", "nfd", "generation_a"], {"substring": "me\u0301thode", "limit": 20}),
        _spec("a-substr-space", ROUTE_SUBSTRING, "substring_top_k", "literal_space",
              ["substring", "literal_space", "complete", "generation_a"], {"substring": " ", "limit": 20}),
        _spec("a-substr-unicode", ROUTE_SUBSTRING, "substring_top_k", "unicode",
              ["substring", "unicode", "generation_a"], {"substring": "\u4e2d\u6587", "limit": 20}),
        _spec("a-substr-nohit", ROUTE_SUBSTRING, "substring_top_k", "no_hit",
              ["substring", "no_hit", "complete", "generation_a"], {"substring": "zzz_no_such", "limit": 20}),
        _spec("a-qual-shared-run", ROUTE_QUALIFIED, "qualified_exact", "same_name",
              ["qualified", "same_name", "complete", "generation_a"],
              {"container": "SharedBox", "name": "run", "limit": 20}),
        _spec("a-qual-other-run", ROUTE_QUALIFIED, "qualified_exact", "same_name",
              ["qualified", "same_name", "different_container", "generation_a"],
              {"container": "OtherBox", "name": "run", "limit": 20}),
        _spec("a-qual-decl", ROUTE_QUALIFIED, "qualified_exact", "declaration_role",
              ["qualified", "generation_a"], {"container": "LocBox", "name": "decl_method", "limit": 20}),
        _spec("a-qual-nfc", ROUTE_QUALIFIED, "qualified_exact", "nfc",
              ["qualified", "nfc", "generation_a"], {"container": "Caf\u00e9", "name": "m\u00e9thode", "limit": 20}),
        _spec("a-qual-nfd", ROUTE_QUALIFIED, "qualified_exact", "nfd",
              ["qualified", "nfd", "generation_a"], {"container": "Cafe\u0301", "name": "me\u0301thode", "limit": 20}),
        _spec("a-qual-space", ROUTE_QUALIFIED, "qualified_exact", "literal_space",
              ["qualified", "literal_space", "generation_a"],
              {"container": "LocBox", "name": "operator new", "limit": 20}),
        _spec("a-qual-missing", ROUTE_QUALIFIED, "qualified_exact", "missing_qualification_metadata",
              ["qualified", "missing_qualification_metadata", "not_no_match", "generation_a"],
              {"container": "NoSuchContainer", "name": "free_unqualified", "limit": 20}),
        _spec("a-qual-nohit", ROUTE_QUALIFIED, "qualified_exact", "no_hit",
              ["qualified", "no_hit", "generation_a"],
              {"container": "SharedBox", "name": "no_such", "limit": 20}),
        _spec("a-loc-shared", ROUTE_LOCATION, "location_lookup", "same_name",
              ["location", "generation_a"], {"symbol_id": "__TARGET__"}, location_selector="overload_def"),
        _spec("a-loc-shared-position", ROUTE_LOCATION, "location_lookup", "same_path",
              ["location", "same_path", "generation_a"], {"symbol_id": "__TARGET__"}, location_selector="rare_unique"),
        _spec("a-loc-unicode", ROUTE_LOCATION, "location_lookup", "unicode",
              ["location", "unicode", "generation_a"], {"symbol_id": "__TARGET__"}, location_selector="unicode_cn"),
        _spec("a-loc-rename", ROUTE_LOCATION, "location_lookup", "rename_before",
              ["location", "rename_before", "generation_a"], {"symbol_id": "__TARGET__"}, location_selector="rename_target"),
        _spec("a-loc-unknown", ROUTE_LOCATION, "location_unknown", "no_hit",
              ["location", "no_hit", "not_found", "generation_a"], {"symbol_id": UNKNOWN_LOCATION_ID}),
    ])
    specs.extend([
        _spec("b-symbols-run", ROUTE_SYMBOLS, "legacy_substring", "same_name",
              ["symbols", "legacy", "same_name", "generation_b"], {"name": "run", "limit": 20}),
        _spec("b-symbols-shared-position", ROUTE_SYMBOLS, "legacy_substring", "same_path",
              ["symbols", "legacy", "same_path", "generation_b"], {"name": "shared_position", "limit": 20}),
        _spec("b-symbols-rename", ROUTE_SYMBOLS, "legacy_substring", "rename_after",
              ["symbols", "legacy", "rename_after", "generation_b"], {"name": "renamed_alpha", "limit": 20}),
        _spec("b-symbols-added", ROUTE_SYMBOLS, "legacy_substring", "rare",
              ["symbols", "legacy", "generation_b"], {"name": "added_beta", "limit": 20}),
        _spec("b-prefix-rename", ROUTE_PREFIX, "prefix_top_k", "rename_after",
              ["prefix", "rename_after", "generation_b"], {"prefix": "renamed_", "limit": 20}),
        _spec("b-prefix-added", ROUTE_PREFIX, "prefix_top_k", "rare",
              ["prefix", "generation_b"], {"prefix": "added_", "limit": 20}),
        _spec("b-substr-rename", ROUTE_SUBSTRING, "substring_top_k", "rename_after",
              ["substring", "rename_after", "generation_b"], {"substring": "renamed_alpha", "limit": 20}),
        _spec("b-substr-added", ROUTE_SUBSTRING, "substring_top_k", "rare",
              ["substring", "generation_b"], {"substring": "added_beta", "limit": 20}),
        _spec("b-qual-shared-run", ROUTE_QUALIFIED, "qualified_exact", "same_name",
              ["qualified", "same_name", "generation_b"], {"container": "SharedBox", "name": "run", "limit": 20}),
        _spec("b-loc-shared-position", ROUTE_LOCATION, "location_lookup", "same_path",
              ["location", "same_path", "generation_b"], {"symbol_id": "__TARGET__"}, location_selector="rare_unique"),
        _spec("b-loc-rename", ROUTE_LOCATION, "location_lookup", "rename_after",
              ["location", "rename_after", "generation_b"], {"symbol_id": "__TARGET__"}, location_selector="rename_target"),
        _spec("b-loc-cross-gen-a-id", ROUTE_LOCATION, "location_cross_generation_id", "cross_generation",
              ["location", "cross_generation", "generation_b"], {"symbol_id": "__A_TARGET__"},
              location_selector="cross_gen_a:overload_def"),
        _spec("b-loc-unknown", ROUTE_LOCATION, "location_unknown", "no_hit",
              ["location", "no_hit", "not_found", "generation_b"], {"symbol_id": UNKNOWN_LOCATION_ID}),
    ])
    return specs


def fixture_specs(
    fixture_kind: str,
    generation_label: str,
    raw_targets_by_label: dict[str, dict[str, dict[str, Any]]],
) -> list[dict[str, Any]]:
    if fixture_kind == KIND_SYNTHETIC:
        return synthetic_symbol_query_specs()
    if fixture_kind == KIND_LINUX:
        return linux_symbol_query_specs()
    if fixture_kind == KIND_SMOKE:
        raw_specs = smoke_symbol_query_specs()
        prefix = generation_label.lower() + "-"
        return [s for s in raw_specs if s["query_id"].startswith(prefix)]
    raise AssertionError(fixture_kind)


def raw_targets_to_map(raw_targets: Any) -> dict[str, dict[str, Any]]:
    if isinstance(raw_targets, dict):
        return raw_targets
    if isinstance(raw_targets, list):
        out = {}
        for item in raw_targets:
            if not isinstance(item, dict) or "target_key" not in item:
                raise AssertionError("raw target item invalid")
            out[item["target_key"]] = item
        return out
    raise AssertionError("raw targets invalid")


def resolve_location_selector(
    selector: str | None,
    generation_label: str,
    raw_targets_by_label: dict[str, dict[str, dict[str, Any]]],
) -> tuple[str, str]:
    """Return (symbol_id string, source generation label)."""
    if selector is None:
        raise AssertionError("location selector required")
    if selector.startswith("cross_gen_a:"):
        base = selector.split(":", 1)[1]
        target = raw_targets_to_map(raw_targets_by_label.get("A", {})).get(base)
        if target is None:
            raise AssertionError(f"missing A target {base}")
        return str(target["symbol_id"]), "A"
    target = raw_targets_to_map(raw_targets_by_label.get(generation_label, {})).get(selector)
    if target is None:
        raise AssertionError(f"missing target {selector} for {generation_label}")
    return str(target["symbol_id"]), generation_label


def expand_manifest_and_specs(
    fixture_kind: str,
    generation_label: str,
    pin: str,
    raw_targets_by_label: dict[str, dict[str, dict[str, Any]]],
) -> list[dict[str, Any]]:
    specs = fixture_specs(fixture_kind, generation_label, raw_targets_by_label)
    out: list[dict[str, Any]] = []
    for raw in specs:
        params = copy.deepcopy(raw["params"])
        if raw["route"] == ROUTE_LOCATION and raw.get("_location_selector"):
            symbol_id, _source_label = resolve_location_selector(
                raw["_location_selector"], generation_label, raw_targets_by_label
            )
            params["symbol_id"] = symbol_id
        params["snapshot_id"] = pin
        item = {
            "query_id": raw["query_id"],
            "route": raw["route"],
            "variant": raw["variant"],
            "category": raw["category"],
            "tags": list(raw["tags"]),
            "generation": generation_label,
            "params": params,
        }
        out.append(item)
    return out


# ---------------------------------------------------------------------------
# Raw SQLite model / oracle facts
# ---------------------------------------------------------------------------


def byte_to_utf16_position(text: str, byte: int) -> tuple[int, int]:
    raw = text.encode("utf-8")
    byte = max(0, min(int(byte), len(raw)))
    # Round down to a UTF-8 char boundary.
    b = byte
    while b > 0 and (raw[b] & 0xC0) == 0x80:
        b -= 1
    prefix = raw[:b].decode("utf-8", "replace")
    line = prefix.count("\n")
    line_start = prefix.rfind("\n") + 1
    character = len(prefix[line_start:].encode("utf-16-le")) // 2
    return line, character


def _safe_repo_relative_path(path: str) -> bool:
    if not path or len(path.encode("utf-8")) > 4096:
        return False
    if any(ord(c) < 32 or ord(c) == 127 for c in path):
        return False
    if path.startswith("/") or "\\" in path or ":" in path:
        return False
    return all(part not in ("", ".", "..") for part in path.split("/"))


def _line_col_at(raw: bytes, offset: int) -> tuple[int, int]:
    line_starts = [0]
    for idx, byte in enumerate(raw):
        if byte == 10:
            line_starts.append(idx + 1)
    lo, hi = 0, len(line_starts)
    while lo < hi:
        mid = (lo + hi) // 2
        if line_starts[mid] <= offset:
            lo = mid + 1
        else:
            hi = mid
    line_index = max(0, lo - 1)
    line = line_index + 1
    col = offset - line_starts[line_index] + 1
    return line, col


def _identity(row: dict[str, Any]) -> dict[str, Any]:
    return {
        "symbol_id": int(row["symbol_id"]),
        "name": row["name"],
        "scheme": row["scheme"],
        "kind": row["kind"],
        "lang": row["lang"],
        "container": row["container"],
    }


def _require_identity(ident: Any, context: str) -> None:
    _exact_keys(
        ident,
        {"symbol_id", "name", "scheme", "kind", "lang", "container"},
        "raw_oracle_mismatch",
        context,
    )
    _require(
        isinstance(ident["symbol_id"], int)
        and not isinstance(ident["symbol_id"], bool)
        and ident["symbol_id"] > 0
        and all(isinstance(ident[k], str) and ident[k] for k in ("name", "scheme", "kind", "lang"))
        and (ident["container"] is None or isinstance(ident["container"], str)),
        "raw_oracle_mismatch",
        f"{context} fields invalid",
    )


def _ascii_lower(text: str) -> str:
    return "".join(
        chr(ord(c) + 32) if "A" <= c <= "Z" else c for c in text
    )


def _safe_int(value: Any) -> int | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value
    if isinstance(value, str) and value.isdigit():
        try:
            return int(value)
        except ValueError:
            return None
    return None


class RawIndex:
    def __init__(self, db_path: Path):
        uri = db_path.resolve().as_uri() + "?mode=ro"
        conn = sqlite3.connect(uri, uri=True)
        conn.execute("PRAGMA query_only = ON")
        try:
            self.files: dict[int, dict[str, Any]] = {}
            for fid, path, lang, size, mtime, fhash in conn.execute(
                "SELECT id, path, lang, size, mtime, hash FROM files ORDER BY id"
            ):
                self.files[int(fid)] = {
                    "file_id": int(fid),
                    "path": path,
                    "lang": lang,
                    "size": int(size),
                    "mtime": int(mtime),
                    "hash": fhash,
                }
            self.symbols: list[dict[str, Any]] = []
            self.symbol_by_id: dict[int, dict[str, Any]] = {}
            for sid, name, scheme, kind, lang, container in conn.execute(
                "SELECT id, name, scheme, kind, lang, container FROM symbols ORDER BY id"
            ):
                row = {
                    "symbol_id": int(sid),
                    "name": name,
                    "scheme": scheme,
                    "kind": kind,
                    "lang": lang,
                    "container": container,
                }
                self.symbols.append(row)
                self.symbol_by_id[int(sid)] = row
            self.locations_by_symbol: dict[int, list[dict[str, Any]]] = {}
            self.locations: list[dict[str, Any]] = []
            for (
                lid, sid, fid, role, start_byte, end_byte, line, col, end_line, end_col
            ) in conn.execute(
                "SELECT id, symbol_id, file_id, role, start_byte, end_byte, "
                "line, col, end_line, end_col FROM symbol_locations ORDER BY id"
            ):
                loc = {
                    "location_id": int(lid),
                    "symbol_id": int(sid),
                    "file_id": int(fid),
                    "role": role,
                    "start_byte": int(start_byte),
                    "end_byte": int(end_byte),
                    "line": int(line),
                    "col": int(col),
                    "end_line": int(end_line),
                    "end_col": int(end_col),
                }
                self.locations.append(loc)
                self.locations_by_symbol.setdefault(int(sid), []).append(loc)
            # Deterministic sorted order used by prefix/substring/qualified.
            self.sorted_symbols = sorted(
                self.symbols,
                key=lambda r: (r["name"].encode("utf-8"), r["symbol_id"]),
            )
            self.name_bytes = [r["name"].encode("utf-8") for r in self.sorted_symbols]
            self.by_name: dict[str, list[dict[str, Any]]] = {}
            for row in sorted(self.symbols, key=lambda r: r["symbol_id"]):
                self.by_name.setdefault(row["name"], []).append(row)
            self.raw_symbols_digest = self._digest_rows(
                "symbols", [
                    [r["symbol_id"], r["name"], r["scheme"], r["kind"], r["lang"], r["container"]]
                    for r in self.symbols
                ]
            )
            self.raw_locations_digest = self._digest_rows(
                "locations", [
                    [
                        l["location_id"], l["symbol_id"], l["file_id"], l["role"],
                        l["start_byte"], l["end_byte"], l["line"], l["col"],
                        l["end_line"], l["end_col"],
                    ]
                    for l in self.locations
                ]
            )
        finally:
            conn.close()

    @staticmethod
    def _digest_rows(tag: str, rows: list[list[Any]]) -> str:
        h = hashlib.sha256()
        h.update(tag.encode("ascii"))
        h.update(b"\n")
        for row in rows:
            h.update(json.dumps(row, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))
            h.update(b"\n")
        return h.hexdigest()

    @classmethod
    def from_tables(
        cls,
        file_rows: list[list[Any]],
        symbol_rows: list[list[Any]],
        location_rows: list[list[Any]],
    ) -> "RawIndex":
        obj = cls.__new__(cls)
        obj.files = {}
        for row in file_rows:
            fid, path, lang, size, mtime, fhash = row
            obj.files[int(fid)] = {
                "file_id": int(fid),
                "path": path,
                "lang": lang,
                "size": int(size),
                "mtime": int(mtime),
                "hash": fhash,
            }
        obj.symbols = []
        obj.symbol_by_id = {}
        for row in symbol_rows:
            sid, name, scheme, kind, lang, container = row
            item = {
                "symbol_id": int(sid),
                "name": name,
                "scheme": scheme,
                "kind": kind,
                "lang": lang,
                "container": container,
            }
            obj.symbols.append(item)
            obj.symbol_by_id[int(sid)] = item
        obj.locations = []
        obj.locations_by_symbol = {}
        for row in location_rows:
            (
                lid, sid, fid, role, start_byte, end_byte, line, col, end_line, end_col
            ) = row
            loc = {
                "location_id": int(lid),
                "symbol_id": int(sid),
                "file_id": int(fid),
                "role": role,
                "start_byte": int(start_byte),
                "end_byte": int(end_byte),
                "line": int(line),
                "col": int(col),
                "end_line": int(end_line),
                "end_col": int(end_col),
            }
            obj.locations.append(loc)
            obj.locations_by_symbol.setdefault(int(sid), []).append(loc)
        obj.sorted_symbols = sorted(
            obj.symbols,
            key=lambda r: (r["name"].encode("utf-8"), r["symbol_id"]),
        )
        obj.name_bytes = [r["name"].encode("utf-8") for r in obj.sorted_symbols]
        obj.by_name = {}
        for row in sorted(obj.symbols, key=lambda r: r["symbol_id"]):
            obj.by_name.setdefault(row["name"], []).append(row)
        obj.raw_symbols_digest = cls._digest_rows(
            "symbols",
            [
                [r["symbol_id"], r["name"], r["scheme"], r["kind"], r["lang"], r["container"]]
                for r in obj.symbols
            ],
        )
        obj.raw_locations_digest = cls._digest_rows(
            "locations",
            [
                [
                    l["location_id"], l["symbol_id"], l["file_id"], l["role"],
                    l["start_byte"], l["end_byte"], l["line"], l["col"],
                    l["end_line"], l["end_col"],
                ]
                for l in obj.locations
            ],
        )
        return obj

    def resolve_target(self, selector: dict[str, Any]) -> dict[str, Any]:
        name = selector["name"]
        container = selector.get("container")
        rows = self.by_name.get(name, [])
        candidates = [
            r for r in rows
            if (container is None or r["container"] == container)
        ]
        if not candidates:
            raise AssertionError(f"no symbol target for selector {selector!r}")
        chosen = candidates[0]
        identity = _identity(chosen)
        return {
            "selector": copy.deepcopy(selector),
            "symbol_id": identity["symbol_id"],
            "identity": identity,
        }


ORACLE_FACTS_ENCODING = "gzip-base64-canonical-json-v1"
ORACLE_FACTS_MAX_COMPRESSED_BYTES = 32 * 1024 * 1024
ORACLE_FACTS_MAX_DECOMPRESSED_BYTES = 128 * 1024 * 1024


def raw_facts_tables(raw: RawIndex) -> dict[str, Any]:
    return {
        "files": [
            [
                row["file_id"], row["path"], row["lang"], row["size"],
                row["mtime"], row["hash"],
            ]
            for row in (raw.files[k] for k in sorted(raw.files))
        ],
        "symbols": [
            [
                row["symbol_id"], row["name"], row["scheme"], row["kind"],
                row["lang"], row["container"],
            ]
            for row in raw.symbols
        ],
        "locations": [
            [
                row["location_id"], row["symbol_id"], row["file_id"], row["role"],
                row["start_byte"], row["end_byte"], row["line"], row["col"],
                row["end_line"], row["end_col"],
            ]
            for row in raw.locations
        ],
    }


def raw_facts_public(raw: RawIndex) -> dict[str, Any]:
    tables = raw_facts_tables(raw)
    payload = json.dumps(
        tables, ensure_ascii=False, separators=(",", ":")
    ).encode("utf-8")
    compressed = gzip.compress(payload, compresslevel=9, mtime=0)
    return {
        "encoding": ORACLE_FACTS_ENCODING,
        "payload_gzip_base64": base64.b64encode(compressed).decode("ascii"),
        "payload_sha256": hashlib.sha256(payload).hexdigest(),
        "files_count": len(tables["files"]),
        "symbols_count": len(tables["symbols"]),
        "locations_count": len(tables["locations"]),
        "raw_symbols_digest": raw.raw_symbols_digest,
        "raw_locations_digest": raw.raw_locations_digest,
    }


def _decode_facts_public(facts: Any, label: str) -> tuple[RawIndex, dict[str, Any]]:
    if not isinstance(facts, dict) or set(facts.keys()) != {
        "encoding", "payload_gzip_base64", "payload_sha256",
        "files_count", "symbols_count", "locations_count",
        "raw_symbols_digest", "raw_locations_digest",
    }:
        raise VerificationError(
            "raw_oracle_mismatch", f"oracle_facts[{label}] schema invalid"
        )
    if facts["encoding"] != ORACLE_FACTS_ENCODING:
        raise VerificationError(
            "raw_oracle_mismatch", f"oracle_facts[{label}] encoding invalid"
        )
    encoded = facts["payload_gzip_base64"]
    max_compressed = int(ORACLE_FACTS_MAX_COMPRESSED_BYTES)
    if (
        not isinstance(encoded, str)
        or len(encoded) > ((max_compressed + 2) // 3) * 4 + 4
    ):
        raise VerificationError(
            "raw_oracle_mismatch", f"oracle_facts[{label}] payload invalid"
        )
    try:
        compressed = base64.b64decode(encoded.encode("ascii"), validate=True)
    except Exception as exc:
        raise VerificationError(
            "raw_oracle_mismatch", f"oracle_facts[{label}] decode failed"
        ) from exc
    if len(compressed) > max_compressed:
        raise VerificationError(
            "raw_oracle_mismatch", f"oracle_facts[{label}] compressed payload too large"
        )
    # Bounded streaming gunzip: never materialize beyond the configured cap.
    max_decoded = int(ORACLE_FACTS_MAX_DECOMPRESSED_BYTES)
    chunks: list[bytes] = []
    total = 0
    try:
        with gzip.GzipFile(fileobj=io.BytesIO(compressed), mode="rb") as gz:
            while True:
                want = min(1024 * 1024, max_decoded - total + 1)
                chunk = gz.read(want)
                if not chunk:
                    break
                total += len(chunk)
                if total > max_decoded:
                    raise VerificationError(
                        "raw_oracle_mismatch",
                        f"oracle_facts[{label}] payload too large",
                    )
                chunks.append(chunk)
        payload = b"".join(chunks)
    except VerificationError:
        raise
    except Exception as exc:
        raise VerificationError(
            "raw_oracle_mismatch", f"oracle_facts[{label}] decode failed"
        ) from exc
    if hashlib.sha256(payload).hexdigest() != facts["payload_sha256"]:
        raise VerificationError(
            "raw_oracle_mismatch", f"oracle_facts[{label}] payload sha256 mismatch"
        )
    try:
        tables = json.loads(payload.decode("utf-8"))
    except Exception as exc:
        raise VerificationError(
            "raw_oracle_mismatch", f"oracle_facts[{label}] payload not JSON"
        ) from exc
    if not isinstance(tables, dict) or set(tables.keys()) != {
        "files", "symbols", "locations",
    }:
        raise VerificationError(
            "raw_oracle_mismatch", f"oracle_facts[{label}] table keys invalid"
        )
    file_rows = tables["files"]
    symbol_rows = tables["symbols"]
    location_rows = tables["locations"]
    if not (
        isinstance(file_rows, list)
        and isinstance(symbol_rows, list)
        and isinstance(location_rows, list)
        and len(file_rows) == facts["files_count"]
        and len(symbol_rows) == facts["symbols_count"]
        and len(location_rows) == facts["locations_count"]
        and facts["files_count"] > 0
        and facts["symbols_count"] > 0
        and facts["locations_count"] > 0
    ):
        raise VerificationError(
            "raw_oracle_mismatch", f"oracle_facts[{label}] counts invalid"
        )
    if not (
        re.fullmatch(r"[0-9a-f]{64}", str(facts["payload_sha256"])) is not None
        and re.fullmatch(r"[0-9a-f]{64}", str(facts["raw_symbols_digest"])) is not None
        and re.fullmatch(r"[0-9a-f]{64}", str(facts["raw_locations_digest"])) is not None
    ):
        raise VerificationError(
            "raw_oracle_mismatch", f"oracle_facts[{label}] digests invalid"
        )
    try:
        raw = RawIndex.from_tables(file_rows, symbol_rows, location_rows)
    except Exception as exc:
        raise VerificationError(
            "raw_oracle_mismatch", f"oracle_facts[{label}] table row invalid"
        ) from exc
    if (
        raw.raw_symbols_digest != facts["raw_symbols_digest"]
        or raw.raw_locations_digest != facts["raw_locations_digest"]
    ):
        raise VerificationError(
            "raw_oracle_mismatch", f"oracle_facts[{label}] raw digests mismatch"
        )
    return raw, tables


def raw_sqlite_public(raw: RawIndex) -> dict[str, Any]:
    by_kind: dict[str, int] = {}
    by_lang: dict[str, int] = {}
    by_scheme: dict[str, int] = {}
    by_container: dict[str, int] = {}
    for row in raw.symbols:
        by_kind[row["kind"]] = by_kind.get(row["kind"], 0) + 1
        by_lang[row["lang"]] = by_lang.get(row["lang"], 0) + 1
        by_scheme[row["scheme"]] = by_scheme.get(row["scheme"], 0) + 1
        if row["container"] is not None:
            by_container[row["container"]] = by_container.get(row["container"], 0) + 1
    top_same_name = sorted(
        ((len(rows), name) for name, rows in raw.by_name.items()),
        key=lambda x: (-x[0], x[1].encode("utf-8")),
    )[:20]
    max_id = max(raw.symbol_by_id) if raw.symbol_by_id else 0
    def dist(counter: dict[str, int]) -> list[dict[str, Any]]:
        return [
            {"name": k, "count": counter[k]}
            for k in sorted(counter, key=lambda s: s.encode("utf-8"))
        ]
    return {
        "files": len(raw.files),
        "symbols": len(raw.symbols),
        "symbol_locations": len(raw.locations),
        "symbols_by_kind": dist(by_kind),
        "symbols_by_lang": dist(by_lang),
        "symbols_by_scheme": dist(by_scheme),
        "max_symbol_id": max_id,
        "max_same_name_bucket": top_same_name[0][0] if top_same_name else 0,
        "max_same_name_bucket_name": top_same_name[0][1] if top_same_name else None,
        "top_same_name_buckets": [
            {"name": name, "count": count} for count, name in top_same_name
        ],
        "raw_symbols_digest": raw.raw_symbols_digest,
        "raw_locations_digest": raw.raw_locations_digest,
    }


def build_raw_legacy_facts(raw: RawIndex, params: dict[str, Any]) -> dict[str, Any]:
    name = str(params["name"])
    role = params.get("role")
    limit = max(1, min(500, int(params.get("limit", 50))))
    offset = int(params.get("offset", 0))
    needle = _ascii_lower(name)
    matched: list[dict[str, Any]] = []
    for sym in raw.symbols:
        if needle not in _ascii_lower(sym["name"]):
            continue
        locs = raw.locations_by_symbol.get(sym["symbol_id"], [])
        if role is not None:
            locs = [l for l in locs if l["role"] == role]
        if not locs:
            continue
        rep = sorted(
            locs,
            key=lambda l: (0 if l["role"] == "definition" else 1, l["location_id"]),
        )[0]
        file_row = raw.files[rep["file_id"]]
        matched.append(
            {
                "symbol_id": sym["symbol_id"],
                "name": sym["name"],
                "kind": sym["kind"],
                "path": file_row["path"],
                "role": rep["role"],
                "start_byte": rep["start_byte"],
                "end_byte": rep["end_byte"],
                "location_id": rep["location_id"],
                "candidates": [
                    {
                        "location_id": l["location_id"],
                        "path": raw.files[l["file_id"]]["path"],
                        "role": l["role"],
                        "start_byte": l["start_byte"],
                        "end_byte": l["end_byte"],
                    }
                    for l in locs
                ],
            }
        )
    matched.sort(
        key=lambda r: (
            0 if r["name"] == name else 1,
            len(r["name"]),
            r["name"].encode("utf-8"),
            r["symbol_id"],
        )
    )
    top = matched[: offset + limit + 1]
    return {
        "route": ROUTE_SYMBOLS,
        "name": name,
        "role": role,
        "limit": limit,
        "offset": offset,
        "total_rows": len(matched),
        "rows": top,
    }


def build_raw_prefix_facts(raw: RawIndex, params: dict[str, Any]) -> dict[str, Any]:
    prefix = str(params["prefix"])
    limit = int(params.get("limit", 20))
    pb = prefix.encode("utf-8")
    lo = bisect.bisect_left(raw.name_bytes, pb)
    matches: list[dict[str, Any]] = []
    idx = lo
    while idx < len(raw.sorted_symbols):
        row = raw.sorted_symbols[idx]
        if not row["name"].encode("utf-8").startswith(pb):
            break
        matches.append(_identity(row))
        idx += 1
    return {
        "route": ROUTE_PREFIX,
        "prefix": prefix,
        "limit": limit,
        "total_symbols": len(raw.symbols),
        "match_count": len(matches),
        "ordered_matches": matches[: limit + 1],
    }


def build_raw_substring_facts(raw: RawIndex, params: dict[str, Any]) -> dict[str, Any]:
    substring = str(params["substring"])
    limit = int(params.get("limit", 20))
    sb = substring.encode("utf-8")
    total_matches = 0
    matches_within = 0
    first_ordinal = None
    k_plus_1_ordinal = None
    top_matches: list[dict[str, Any]] = []
    for ordinal, (row, nb) in enumerate(zip(raw.sorted_symbols, raw.name_bytes), start=1):
        if sb not in nb:
            continue
        total_matches += 1
        if first_ordinal is None:
            first_ordinal = ordinal
        if total_matches == limit + 1:
            k_plus_1_ordinal = ordinal
        if ordinal <= SCAN_BUDGET:
            matches_within += 1
        if len(top_matches) < limit:
            top_matches.append(_identity(row))
    return {
        "route": ROUTE_SUBSTRING,
        "substring": substring,
        "limit": limit,
        "total_symbols": len(raw.symbols),
        "total_matches": total_matches,
        "matches_within_scan_budget": matches_within,
        "first_match_ordinal": first_ordinal,
        "k_plus_1_match_ordinal": k_plus_1_ordinal,
        "top_matches": top_matches,
        "scan_budget": SCAN_BUDGET,
    }


def build_raw_qualified_facts(raw: RawIndex, params: dict[str, Any]) -> dict[str, Any]:
    container = str(params["container"])
    name = str(params["name"])
    limit = int(params.get("limit", 20))
    bucket = raw.by_name.get(name, [])
    ordered_exact: list[dict[str, Any]] = []
    unqualified_ordinals: list[int] = []
    exact_total = 0
    top_k: list[dict[str, Any]] = []
    for ordinal, row in enumerate(bucket, start=1):
        stored_container = row["container"] or ""
        if stored_container == container:
            exact_total += 1
            if len(ordered_exact) < limit + 1:
                ordered_exact.append(
                    {"ordinal": ordinal, "identity": _identity(row)}
                )
            if len(top_k) < limit:
                top_k.append(_identity(row))
        elif stored_container == "":
            unqualified_ordinals.append(ordinal)
    return {
        "route": ROUTE_QUALIFIED,
        "container": container,
        "name": name,
        "limit": limit,
        "total_symbols": len(raw.symbols),
        "same_name_total_rows": len(bucket),
        "exact_matches_total": exact_total,
        "unqualified_container_rows_total": len(unqualified_ordinals),
        "ordered_exact_matches": ordered_exact,
        "unqualified_row_ordinals": unqualified_ordinals,
        "oracle_top_k_matches": top_k,
        "scan_budget": SCAN_BUDGET,
    }


def build_raw_location_facts(raw: RawIndex, params: dict[str, Any]) -> dict[str, Any]:
    raw_id = params.get("symbol_id")
    try:
        symbol_id = int(str(raw_id))
    except Exception:
        symbol_id = None
    identity = raw.symbol_by_id.get(symbol_id) if symbol_id is not None else None
    if identity is None:
        return {
            "route": ROUTE_LOCATION,
            "symbol_id": str(raw_id),
            "known": False,
            "total_symbols": len(raw.symbols),
            "candidates": [],
            "candidate_total": 0,
        }
    candidates = []
    for loc in raw.locations_by_symbol.get(symbol_id, []):
        file_row = raw.files[loc["file_id"]]
        candidates.append(
            {
                "location_id": loc["location_id"],
                "path": file_row["path"],
                "role": loc["role"],
                "start_byte": loc["start_byte"],
                "end_byte": loc["end_byte"],
                "line": loc["line"],
                "col": loc["col"],
                "end_line": loc["end_line"],
                "end_col": loc["end_col"],
                "file_hash": file_row["hash"],
                "file_size": file_row["size"],
            }
        )
    return {
        "route": ROUTE_LOCATION,
        "symbol_id": str(symbol_id),
        "known": True,
        "identity": _identity(identity),
        "total_symbols": len(raw.symbols),
        "candidates": candidates,
        "candidate_total": len(candidates),
    }


def build_raw_facts_for_query(
    route: str, params: dict[str, Any], raw: RawIndex
) -> dict[str, Any]:
    if route == ROUTE_SYMBOLS:
        return build_raw_legacy_facts(raw, params)
    if route == ROUTE_PREFIX:
        return build_raw_prefix_facts(raw, params)
    if route == ROUTE_SUBSTRING:
        return build_raw_substring_facts(raw, params)
    if route == ROUTE_QUALIFIED:
        return build_raw_qualified_facts(raw, params)
    if route == ROUTE_LOCATION:
        return build_raw_location_facts(raw, params)
    raise VerificationError("raw_oracle_mismatch", f"unknown route {route}")


def oracle_facts_digest(generations: list[dict[str, Any]]) -> str:
    return NAV.canonical_digest(
        [
            {"label": g["label"], "oracle_facts": g["oracle_facts"]}
            for g in generations
        ]
    )


# ---------------------------------------------------------------------------
# Independent expected derivation from raw facts + source text
# ---------------------------------------------------------------------------


def _metrics_from_payload(route: str, status: int, payload: Any) -> dict[str, Any]:
    if status != 200 or not isinstance(payload, dict):
        code = payload.get("code") if isinstance(payload, dict) else None
        return {
            "outcome": "error",
            "error_code": code,
            "result_count": 0,
            "partial": False,
            "empty": False,
            "complete": None,
            "truncated": None,
            "work": None,
        }
    if route == ROUTE_SYMBOLS:
        rows = payload.get("symbols", [])
        complete = payload.get("complete")
        partial = complete is False
        return {
            "outcome": "complete" if complete else "partial",
            "error_code": None,
            "result_count": len(rows),
            "partial": partial,
            "empty": len(rows) == 0,
            "complete": complete,
            "truncated": None,
            "work": None,
        }
    if route == ROUTE_PREFIX:
        entries = payload.get("entries", [])
        truncated = payload.get("truncated") is True
        return {
            "outcome": "truncated" if truncated else "complete",
            "error_code": None,
            "result_count": len(entries),
            "partial": truncated,
            "empty": len(entries) == 0,
            "complete": not truncated,
            "truncated": truncated,
            "work": None,
        }
    if route == ROUTE_SUBSTRING:
        entries = payload.get("entries", [])
        outcome = payload.get("outcome")
        return {
            "outcome": outcome,
            "error_code": None,
            "result_count": len(entries),
            "partial": outcome != "complete",
            "empty": len(entries) == 0,
            "complete": outcome == "complete",
            "truncated": outcome == "truncated",
            "work": None,
        }
    if route == ROUTE_QUALIFIED:
        entries = payload.get("entries", [])
        outcome = payload.get("outcome")
        work = payload.get("work")
        return {
            "outcome": outcome,
            "error_code": None,
            "result_count": len(entries),
            "partial": outcome != "complete",
            "empty": len(entries) == 0,
            "complete": outcome == "complete",
            "truncated": outcome == "truncated",
            "work": copy.deepcopy(work) if isinstance(work, dict) else None,
        }
    if route == ROUTE_LOCATION:
        status_word = payload.get("status")
        return {
            "outcome": status_word,
            "error_code": None,
            "result_count": 1 if status_word == "located" else 0,
            "partial": False,
            "empty": status_word == "no_readable_location",
            "complete": True,
            "truncated": None,
            "work": None,
        }
    raise AssertionError(route)


def _validate_legacy_row(row: dict[str, Any], source_text) -> dict[str, Any]:
    path = row["path"]
    text = source_text(path)
    start = int(row["start_byte"])
    end = int(row["end_byte"])
    raw_len = len(text.encode("utf-8"))
    if start < 0 or end < 0 or start > raw_len or end > raw_len:
        raise VerificationError("raw_oracle_mismatch", f"legacy byte range out of source bounds: {path}")
    start_line, start_char = byte_to_utf16_position(text, start)
    end_line, end_char = byte_to_utf16_position(text, end)
    return {
        "symbol_id": int(row["symbol_id"]),
        "name": row["name"],
        "kind": row["kind"],
        "path": path,
        "role": row["role"],
        "start_byte": start,
        "end_byte": end,
        "start_line": start_line,
        "start_character": start_char,
        "end_line": end_line,
        "end_character": end_char,
    }


def _derive_legacy(raw_oracle: dict[str, Any], params: dict[str, Any], pin: str, source_text) -> dict[str, Any]:
    limit = max(1, min(500, int(params.get("limit", 50))))
    offset = int(params.get("offset", 0))
    _require(
        raw_oracle["name"] == params["name"]
        and raw_oracle["role"] == params.get("role")
        and raw_oracle["limit"] == limit
        and raw_oracle["offset"] == offset,
        "raw_oracle_mismatch",
        "legacy raw header mismatch",
    )
    rows = raw_oracle["rows"]
    total = raw_oracle["total_rows"]
    _require(
        isinstance(total, int)
        and not isinstance(total, bool)
        and total >= 0
        and isinstance(rows, list),
        "raw_oracle_mismatch",
        "legacy total/rows invalid",
    )
    expected_len = min(total, offset + limit + 1)
    _require(len(rows) == expected_len, "raw_oracle_mismatch", "legacy raw rows count mismatch")
    # Re-check SQL ordering keys and role/name fact consistency.
    keys = []
    seen_symbol_ids = set()
    for row in rows:
        _exact_keys(
            row,
            {
                "symbol_id", "name", "kind", "path", "role", "start_byte",
                "end_byte", "location_id", "candidates",
            },
            "raw_oracle_mismatch",
            "legacy raw row",
        )
        _require(
            isinstance(row["symbol_id"], int)
            and not isinstance(row["symbol_id"], bool)
            and row["symbol_id"] > 0
            and row["symbol_id"] not in seen_symbol_ids
            and isinstance(row["name"], str)
            and row["name"]
            and isinstance(row["kind"], str)
            and row["kind"]
            and isinstance(row["role"], str)
            and row["role"]
            and isinstance(row["start_byte"], int)
            and not isinstance(row["start_byte"], bool)
            and isinstance(row["end_byte"], int)
            and not isinstance(row["end_byte"], bool)
            and isinstance(row["location_id"], int)
            and not isinstance(row["location_id"], bool)
            and row["location_id"] > 0,
            "raw_oracle_mismatch",
            "legacy raw row fields invalid",
        )
        seen_symbol_ids.add(row["symbol_id"])
        _require(
            _safe_repo_relative_path(row["path"]),
            "raw_oracle_mismatch",
            "legacy raw row path invalid",
        )
        keys.append(
            (
                0 if row["name"] == params["name"] else 1,
                len(row["name"]),
                row["name"].encode("utf-8"),
                row["symbol_id"],
            )
        )
        # Representative location must satisfy definition-first lowest id among candidates.
        cands = row["candidates"]
        _require(isinstance(cands, list) and cands, "raw_oracle_mismatch", "legacy candidates missing")
        for cand in cands:
            _exact_keys(
                cand,
                {
                    "location_id", "path", "role", "start_byte", "end_byte",
                },
                "raw_oracle_mismatch",
                "legacy candidate",
            )
            _require(
                isinstance(cand["location_id"], int)
                and not isinstance(cand["location_id"], bool)
                and cand["location_id"] > 0
                and _safe_repo_relative_path(cand["path"])
                and isinstance(cand["role"], str)
                and cand["role"]
                and isinstance(cand["start_byte"], int)
                and not isinstance(cand["start_byte"], bool)
                and isinstance(cand["end_byte"], int)
                and not isinstance(cand["end_byte"], bool),
                "raw_oracle_mismatch",
                "legacy candidate fields invalid",
            )
        role_filter = params.get("role")
        filtered = [c for c in cands if role_filter is None or c["role"] == role_filter]
        _require(filtered, "raw_oracle_mismatch", "legacy no location for role")
        selected = min(
            filtered,
            key=lambda c: (0 if c["role"] == "definition" else 1, c["location_id"]),
        )
        _require(
            selected["location_id"] == row["location_id"]
            and selected["path"] == row["path"]
            and selected["role"] == row["role"]
            and selected["start_byte"] == row["start_byte"]
            and selected["end_byte"] == row["end_byte"],
            "raw_oracle_mismatch",
            "legacy representative location mismatch",
        )
    _require(keys == sorted(keys), "raw_oracle_mismatch", "legacy raw rows not in SQL order")
    page_rows = rows[offset : offset + limit]
    symbols = [_validate_legacy_row(r, source_text) for r in page_rows]
    has_more = len(rows) > offset + len(symbols)
    next_offset = offset + len(symbols) if has_more and symbols and offset + len(symbols) <= 10000 else None
    payload = {
        "snapshot_id": pin,
        "symbols": symbols,
        "next_offset": next_offset,
        "complete": not has_more,
    }
    return {
        "status": 200,
        "error_code": None,
        "payload": payload,
        "candidate_count": total,
        "oracle_work": None,
        "work_availability": {
            "available": False,
            "reason": "route response does not expose query work counters",
            "source": "unavailable",
            "oracle_candidate_count": total,
        },
    }


def _derive_prefix(raw_oracle: dict[str, Any], params: dict[str, Any], pin: str) -> dict[str, Any]:
    prefix = params["prefix"]
    limit = int(params.get("limit", 20))
    _require(
        raw_oracle["prefix"] == prefix
        and raw_oracle["limit"] == limit
        and isinstance(raw_oracle["total_symbols"], int)
        and not isinstance(raw_oracle["total_symbols"], bool)
        and raw_oracle["total_symbols"] > 0,
        "raw_oracle_mismatch",
        "prefix raw header mismatch",
    )
    match_count = raw_oracle["match_count"]
    matches = raw_oracle["ordered_matches"]
    _require(
        isinstance(match_count, int)
        and not isinstance(match_count, bool)
        and 0 <= match_count <= raw_oracle["total_symbols"]
        and isinstance(matches, list),
        "raw_oracle_mismatch",
        "prefix match count invalid",
    )
    expected_len = min(match_count, limit + 1)
    _require(len(matches) == expected_len, "raw_oracle_mismatch", "prefix ordered_matches count mismatch")
    prev_key = None
    seen_ids = set()
    for row in matches:
        _require_identity(row, "prefix match")
        _require(row["name"].startswith(prefix), "raw_oracle_mismatch", "prefix match does not start with prefix")
        _require(row["symbol_id"] not in seen_ids, "raw_oracle_mismatch", "prefix duplicate symbol id")
        seen_ids.add(row["symbol_id"])
        key = (row["name"].encode("utf-8"), row["symbol_id"])
        if prev_key is not None:
            _require(prev_key < key, "raw_oracle_mismatch", "prefix raw matches out of order")
        prev_key = key
    truncated = match_count > limit
    entries = matches[:limit]
    payload = {
        "snapshot_id": pin,
        "prefix": prefix,
        "limit": limit,
        "entries": entries,
        "truncated": truncated,
    }
    return {
        "status": 200,
        "error_code": None,
        "payload": payload,
        "candidate_count": match_count,
        "oracle_work": None,
        "work_availability": {
            "available": False,
            "reason": "route response does not expose query work counters",
            "source": "unavailable",
            "oracle_candidate_count": match_count,
        },
    }


def _derive_substring(raw_oracle: dict[str, Any], params: dict[str, Any], pin: str) -> dict[str, Any]:
    substring = params["substring"]
    limit = int(params.get("limit", 20))
    _require(
        raw_oracle["substring"] == substring
        and raw_oracle["limit"] == limit
        and raw_oracle["scan_budget"] == SCAN_BUDGET,
        "raw_oracle_mismatch",
        "substring raw header mismatch",
    )
    total_symbols = raw_oracle["total_symbols"]
    total_matches = raw_oracle["total_matches"]
    within = raw_oracle["matches_within_scan_budget"]
    first_ordinal = raw_oracle["first_match_ordinal"]
    k_plus_1 = raw_oracle["k_plus_1_match_ordinal"]
    top_matches = raw_oracle["top_matches"]
    _require(
        all(
            isinstance(x, int) and not isinstance(x, bool)
            for x in (total_symbols, total_matches, within)
        )
        and total_symbols > 0
        and 0 <= total_matches <= total_symbols
        and 0 <= within <= min(total_matches, SCAN_BUDGET)
        and isinstance(top_matches, list),
        "raw_oracle_mismatch",
        "substring raw counters invalid",
    )
    _require(
        len(top_matches) == min(limit, total_matches),
        "raw_oracle_mismatch",
        "substring top_matches count mismatch",
    )
    sb = substring.encode("utf-8")
    prev_key = None
    for row in top_matches:
        _require_identity(row, "substring top match")
        _require(sb in row["name"].encode("utf-8"), "raw_oracle_mismatch", "substring top row does not contain query")
        key = (row["name"].encode("utf-8"), row["symbol_id"])
        if prev_key is not None:
            _require(prev_key < key, "raw_oracle_mismatch", "substring top rows out of order")
        prev_key = key
    if total_matches == 0:
        _require(
            first_ordinal is None and k_plus_1 is None and within == 0,
            "raw_oracle_mismatch",
            "substring zero-match ordinals invalid",
        )
    else:
        _require(
            isinstance(first_ordinal, int)
            and not isinstance(first_ordinal, bool)
            and 1 <= first_ordinal <= total_symbols
            and within <= min(total_matches, SCAN_BUDGET)
            and (first_ordinal <= SCAN_BUDGET) == (within > 0),
            "raw_oracle_mismatch",
            "substring first ordinal/budget invalid",
        )
    if k_plus_1 is not None:
        _require(
            isinstance(k_plus_1, int)
            and not isinstance(k_plus_1, bool)
            and 1 <= k_plus_1 <= total_symbols
            and total_matches >= limit + 1
            and k_plus_1 >= limit + 1,
            "raw_oracle_mismatch",
            "substring k+1 ordinal invalid",
        )
        if first_ordinal is not None:
            _require(
                k_plus_1 > first_ordinal,
                "raw_oracle_mismatch",
                "substring k+1 ordinal not after first match",
            )
        if k_plus_1 <= SCAN_BUDGET:
            _require(
                within >= limit + 1,
                "raw_oracle_mismatch",
                "substring matches_within budget inconsistent with k+1 ordinal",
            )
    else:
        _require(total_matches <= limit, "raw_oracle_mismatch", "substring missing k+1 ordinal")
    oracle_for_recall = {
        "total_symbols": total_symbols,
        "total_matches": total_matches,
        "matches_within_scan_budget": within,
        "k_plus_1_match_ordinal": k_plus_1,
        "top_k": top_matches,
    }
    expected = RECALL.expected_query_result(oracle_for_recall, limit)
    entries = expected["entries"]
    payload = {
        "snapshot_id": pin,
        "substring": substring,
        "limit": limit,
        "entries": entries,
        "outcome": expected["outcome"],
    }
    oracle_work = {
        "algorithm": RECALL.WORK_ALGORITHM,
        "scan_budget": SCAN_BUDGET,
        "scanned_rows": expected["scanned_rows"],
        "matches_seen": expected["matches_seen"],
        "entries_returned": len(entries),
        "cursor_probes": 1,
    }
    return {
        "status": 200,
        "error_code": None,
        "payload": payload,
        "candidate_count": total_matches,
        "oracle_work": oracle_work,
        "work_availability": {
            "available": False,
            "reason": "route response does not expose query work counters",
            "source": "unavailable",
            "oracle_candidate_count": total_matches,
            "oracle_work_note": "raw SQLite row cursor oracle work counters (excludes SQLite VM steps)",
        },
    }


def _derive_qualified(raw_oracle: dict[str, Any], params: dict[str, Any], pin: str) -> dict[str, Any]:
    container = params["container"]
    name = params["name"]
    limit = int(params.get("limit", 20))
    _require(
        raw_oracle["container"] == container
        and raw_oracle["name"] == name
        and raw_oracle["limit"] == limit
        and raw_oracle["scan_budget"] == SCAN_BUDGET
        and isinstance(raw_oracle["total_symbols"], int)
        and not isinstance(raw_oracle["total_symbols"], bool)
        and raw_oracle["total_symbols"] > 0,
        "raw_oracle_mismatch",
        "qualified raw header mismatch",
    )
    total_rows = raw_oracle["same_name_total_rows"]
    exact_total = raw_oracle["exact_matches_total"]
    ordered = raw_oracle["ordered_exact_matches"]
    unqual = raw_oracle["unqualified_row_ordinals"]
    top_k = raw_oracle["oracle_top_k_matches"]
    _require(
        isinstance(total_rows, int)
        and not isinstance(total_rows, bool)
        and isinstance(exact_total, int)
        and not isinstance(exact_total, bool)
        and 0 <= total_rows <= raw_oracle["total_symbols"]
        and 0 <= exact_total <= total_rows
        and isinstance(ordered, list)
        and isinstance(unqual, list)
        and isinstance(top_k, list)
        and isinstance(raw_oracle["unqualified_container_rows_total"], int)
        and not isinstance(raw_oracle["unqualified_container_rows_total"], bool),
        "raw_oracle_mismatch",
        "qualified raw counters invalid",
    )
    expected_ordered_len = min(exact_total, limit + 1)
    _require(
        len(ordered) == expected_ordered_len,
        "raw_oracle_mismatch",
        "qualified ordered exact count mismatch",
    )
    _require(
        len(top_k) == min(limit, exact_total),
        "raw_oracle_mismatch",
        "qualified oracle_top_k count mismatch",
    )
    _require(
        isinstance(unqual, list)
        and len(unqual) == raw_oracle["unqualified_container_rows_total"]
        and raw_oracle["unqualified_container_rows_total"] <= total_rows
        and all(
            isinstance(x, int) and not isinstance(x, bool) and 1 <= x <= total_rows
            for x in unqual
        )
        and unqual == sorted(set(unqual)),
        "raw_oracle_mismatch",
        "qualified unqualified ordinals invalid",
    )
    prev_id = None
    prev_ord = None
    ordered_identities = []
    for item in ordered:
        _exact_keys(
            item,
            {"ordinal", "identity"},
            "raw_oracle_mismatch",
            "qualified ordered entry",
        )
        ordv = item["ordinal"]
        ident = item["identity"]
        _require_identity(ident, "qualified ordered identity")
        _require(
            isinstance(ordv, int)
            and not isinstance(ordv, bool)
            and 1 <= ordv <= total_rows,
            "raw_oracle_mismatch",
            "qualified ordinal out of range",
        )
        _require(
            ident["name"] == name and ident["container"] == container,
            "raw_oracle_mismatch",
            "qualified entry identity mismatch",
        )
        if prev_ord is not None:
            _require(prev_ord < ordv, "raw_oracle_mismatch", "qualified ordinals not ascending")
            _require(prev_id < ident["symbol_id"], "raw_oracle_mismatch", "qualified ids not ascending")
        prev_ord, prev_id = ordv, ident["symbol_id"]
        ordered_identities.append(ident)
    for ident in top_k:
        _require_identity(ident, "qualified top_k identity")
        _require(
            ident["name"] == name and ident["container"] == container,
            "raw_oracle_mismatch",
            "qualified top_k identity mismatch",
        )
    _require(
        top_k == ordered_identities[: min(limit, exact_total)],
        "raw_oracle_mismatch",
        "qualified top_k differs from ordered exact matches",
    )
    if exact_total > limit:
        k_plus_1_ord = int(ordered[limit]["ordinal"])
    else:
        k_plus_1_ord = None
    unqual_set = set(unqual)
    if k_plus_1_ord is not None and k_plus_1_ord <= SCAN_BUDGET:
        outcome = "truncated"
        scanned_rows = k_plus_1_ord
        matches_seen = limit + 1
        entries = [copy.deepcopy(x["identity"]) for x in ordered[:limit]]
        unqualified_rows = sum(1 for x in unqual if x <= scanned_rows)
    elif total_rows < SCAN_BUDGET:
        scanned_rows = total_rows
        matches_seen = exact_total
        entries = [copy.deepcopy(x["identity"]) for x in ordered]
        unqualified_rows = len(unqual)
        if not entries and unqualified_rows > 0:
            outcome = "missing_qualification_metadata"
        else:
            outcome = "complete"
    else:
        scanned_rows = SCAN_BUDGET
        within = [x for x in ordered if x["ordinal"] <= SCAN_BUDGET]
        entries = [copy.deepcopy(x["identity"]) for x in within[:limit]]
        matches_seen = len(within)
        unqualified_rows = sum(1 for x in unqual if x <= SCAN_BUDGET)
        outcome = "budget_exhausted"
    oracle_work = {
        "algorithm": "sqlite_symbols_name_index_qualified_cursor",
        "scan_budget": SCAN_BUDGET,
        "scanned_rows": scanned_rows,
        "matches_seen": matches_seen,
        "unqualified_container_rows": unqualified_rows,
        "entries_returned": len(entries),
        "cursor_probes": 1,
        "sqlite_vm_steps": 0,
    }
    payload = {
        "snapshot_id": pin,
        "container": container,
        "name": name,
        "limit": limit,
        "entries": entries,
        "outcome": outcome,
        "work": oracle_work,
    }
    return {
        "status": 200,
        "error_code": None,
        "payload": payload,
        "candidate_count": exact_total,
        "oracle_work": {k: v for k, v in oracle_work.items() if k != "sqlite_vm_steps"},
        "work_availability": {
            "available": True,
            "reason": "",
            "source": "response.work",
            "oracle_candidate_count": exact_total,
        },
    }


def _validate_location_candidate(
    cand: dict[str, Any], source_text
) -> dict[str, Any] | None:
    path = cand.get("path")
    if not isinstance(path, str) or not _safe_repo_relative_path(path):
        return None
    role = cand.get("role")
    if not isinstance(role, str) or not role or any(ord(c) < 32 or ord(c) == 127 for c in role):
        return None
    try:
        lid = int(cand["location_id"])
        start = int(cand["start_byte"])
        end = int(cand["end_byte"])
        line = int(cand["line"])
        col = int(cand["col"])
        end_line = int(cand["end_line"])
        end_col = int(cand["end_col"])
        fsize = int(cand["file_size"])
    except Exception:
        return None
    if not (0 <= start < end <= 0xFFFFFFFF):
        return None
    if not (1 <= line <= 0xFFFFFFFF and 1 <= col <= 0xFFFFFFFF
            and 1 <= end_line <= 0xFFFFFFFF and 1 <= end_col <= 0xFFFFFFFF):
        return None
    if end_line < line or (end_line == line and end_col <= col):
        return None
    try:
        text = source_text(path)
    except KeyError:
        return None
    raw = text.encode("utf-8")
    if fsize < 0 or len(raw) != fsize:
        return None
    if end > len(raw):
        return None
    for boundary in (start, end):
        if boundary < len(raw) and (raw[boundary] & 0xC0) == 0x80:
            return None
    if _line_col_at(raw, start) != (line, col):
        return None
    if _line_col_at(raw, end) != (end_line, end_col):
        return None
    return {
        "location_id": lid,
        "path": path,
        "role": role,
        "start_byte": start,
        "end_byte": end,
        "line": line,
        "col": col,
        "end_line": end_line,
        "end_col": end_col,
    }


def _derive_location(raw_oracle: dict[str, Any], params: dict[str, Any], pin: str, source_text) -> dict[str, Any]:
    symbol_id_text = str(params.get("symbol_id", ""))
    _require(
        raw_oracle["symbol_id"] == symbol_id_text
        and isinstance(raw_oracle["total_symbols"], int)
        and not isinstance(raw_oracle["total_symbols"], bool)
        and raw_oracle["total_symbols"] > 0
        and isinstance(raw_oracle["known"], bool)
        and isinstance(raw_oracle["candidates"], list)
        and isinstance(raw_oracle["candidate_total"], int)
        and not isinstance(raw_oracle["candidate_total"], bool),
        "raw_oracle_mismatch",
        "location raw header invalid",
    )
    if not raw_oracle["known"]:
        _require(
            raw_oracle["candidate_total"] == 0 and not raw_oracle["candidates"],
            "raw_oracle_mismatch",
            "unknown location raw candidates must be empty",
        )
        return {
            "status": 404,
            "error_code": "not_found",
            "payload": None,
            "candidate_count": 0,
            "oracle_work": None,
            "work_availability": {
                "available": False,
                "reason": "route response does not expose query work counters",
                "source": "unavailable",
                "oracle_candidate_count": 0,
            },
        }
    ident = raw_oracle["identity"]
    _require_identity(ident, "location identity")
    _require(str(ident["symbol_id"]) == symbol_id_text, "raw_oracle_mismatch", "location identity id mismatch")
    cands = raw_oracle["candidates"]
    _require(
        len(cands) == raw_oracle["candidate_total"],
        "raw_oracle_mismatch",
        "location candidate count mismatch",
    )
    for cand in cands:
        _exact_keys(
            cand,
            {
                "location_id", "path", "role", "start_byte", "end_byte",
                "line", "col", "end_line", "end_col", "file_hash",
                "file_size",
            },
            "raw_oracle_mismatch",
            "location candidate",
        )
        _require(
            isinstance(cand["location_id"], int)
            and not isinstance(cand["location_id"], bool)
            and cand["location_id"] > 0
            and isinstance(cand["file_hash"], str)
            and cand["file_hash"]
            and isinstance(cand["file_size"], int)
            and not isinstance(cand["file_size"], bool),
            "raw_oracle_mismatch",
            "location candidate fields invalid",
        )
    cands_sorted = sorted(cands, key=lambda c: c["location_id"])
    _require(cands_sorted == cands, "raw_oracle_mismatch", "location candidates not sorted by id")
    chosen = None
    accessed = 0
    invalid_skipped = 0
    exceeded = False
    for cand in cands_sorted:
        if accessed == 4096:
            exceeded = True
            break
        accessed += 1
        valid = _validate_location_candidate(cand, source_text)
        if valid is None:
            invalid_skipped += 1
            continue
        if valid["role"] == "definition":
            chosen = valid
            break
        priority = 1 if valid["role"] == "declaration" else 2
        if chosen is None:
            chosen = valid
        else:
            cur_priority = 1 if chosen["role"] == "declaration" else 2
            if (priority, valid["location_id"]) < (cur_priority, chosen["location_id"]):
                chosen = valid
    if exceeded:
        return {
            "status": 500,
            "error_code": "symbol_location_limit_exceeded",
            "payload": None,
            "candidate_count": len(cands),
            "oracle_work": None,
            "work_availability": {
                "available": False,
                "reason": "route response does not expose query work counters",
                "source": "unavailable",
                "oracle_candidate_count": len(cands),
            },
        }
    base = {
        "snapshot_id": pin,
        "symbol_id": ident["symbol_id"],
        "name": ident["name"],
        "scheme": ident["scheme"],
        "kind": ident["kind"],
        "lang": ident["lang"],
        "container": ident["container"],
    }
    if chosen is None:
        payload = {**base, "status": "no_readable_location"}
    else:
        payload = {
            **base,
            "status": "located",
            "location": chosen,
        }
    return {
        "status": 200,
        "error_code": None,
        "payload": payload,
        "candidate_count": len(cands),
        "oracle_work": None,
        "work_availability": {
            "available": False,
            "reason": "route response does not expose query work counters",
            "source": "unavailable",
            "oracle_candidate_count": len(cands),
        },
    }


def derive_expected(
    route: str,
    params: dict[str, Any],
    raw_oracle: dict[str, Any],
    pin: str,
    source_text,
) -> dict[str, Any]:
    if route == ROUTE_SYMBOLS:
        return _derive_legacy(raw_oracle, params, pin, source_text)
    if route == ROUTE_PREFIX:
        return _derive_prefix(raw_oracle, params, pin)
    if route == ROUTE_SUBSTRING:
        return _derive_substring(raw_oracle, params, pin)
    if route == ROUTE_QUALIFIED:
        return _derive_qualified(raw_oracle, params, pin)
    if route == ROUTE_LOCATION:
        return _derive_location(raw_oracle, params, pin, source_text)
    raise AssertionError(route)


def oracle_top_k_symbol_ids(route: str, raw_oracle: dict[str, Any], expected_payload: dict[str, Any] | None) -> list[int]:
    if route == ROUTE_SYMBOLS:
        if not expected_payload:
            return []
        return [int(r["symbol_id"]) for r in expected_payload.get("symbols", [])]
    if route == ROUTE_PREFIX:
        return [int(r["symbol_id"]) for r in raw_oracle.get("ordered_matches", [])[: int(raw_oracle["limit"])]]
    if route == ROUTE_SUBSTRING:
        return [int(r["symbol_id"]) for r in raw_oracle.get("top_matches", [])]
    if route == ROUTE_QUALIFIED:
        return [int(r["symbol_id"]) for r in raw_oracle.get("oracle_top_k_matches", [])]
    if route == ROUTE_LOCATION:
        if expected_payload and expected_payload.get("status") == "located":
            return [int(expected_payload["symbol_id"])]
        if expected_payload and expected_payload.get("status") == "no_readable_location":
            return [int(expected_payload["symbol_id"])]
        return []
    return []


def returned_symbol_ids(route: str, payload: Any) -> list[int]:
    if not isinstance(payload, dict):
        return []
    if route == ROUTE_SYMBOLS:
        return [int(r["symbol_id"]) for r in payload.get("symbols", [])]
    if route in (ROUTE_PREFIX, ROUTE_SUBSTRING, ROUTE_QUALIFIED):
        return [int(r["symbol_id"]) for r in payload.get("entries", [])]
    if route == ROUTE_LOCATION:
        if "symbol_id" in payload and payload.get("status") in ("located", "no_readable_location"):
            return [int(payload["symbol_id"])]
        return []
    return []


def compute_recall(
    route: str,
    raw_oracle: dict[str, Any],
    expected_payload: dict[str, Any] | None,
    actual_payload: Any,
    expected_metrics: dict[str, Any],
    candidate_count: int,
) -> dict[str, Any]:
    top_ids = oracle_top_k_symbol_ids(route, raw_oracle, expected_payload)
    expected_ids = returned_symbol_ids(route, expected_payload) if expected_payload else []
    actual_ids = returned_symbol_ids(route, actual_payload)
    top_denom = len(top_ids)
    budget_denom = len(expected_ids)
    top_hits = len(set(actual_ids) & set(top_ids))
    budget_hits = len(set(actual_ids) & set(expected_ids))
    partial_empty = bool(
        expected_metrics.get("outcome") in ("budget_exhausted",)
        and expected_metrics.get("empty") is True
        and int(candidate_count) > 0
    )
    return {
        "route": route,
        "oracle_total_matches": int(candidate_count),
        "oracle_top_k_count": top_denom,
        "in_budget_expected_count": budget_denom,
        "returned_count": len(actual_ids),
        "returned_in_oracle_top_k": top_hits,
        "returned_in_budget_expected": budget_hits,
        "top_k_recall": (top_hits / top_denom) if top_denom else None,
        "in_budget_recall": (budget_hits / budget_denom) if budget_denom else None,
        "partial_empty_with_oracle_matches": partial_empty,
        "outcome": expected_metrics.get("outcome"),
        "partial": bool(expected_metrics.get("partial")),
        "empty": bool(expected_metrics.get("empty")),
    }


def oracle_public_fields(
    route: str,
    expected: dict[str, Any],
) -> dict[str, Any]:
    status = expected["status"]
    payload = expected.get("payload")
    if status == 200:
        metrics = _metrics_from_payload(route, status, payload)
        normalized = copy.deepcopy(payload)
        if route == ROUTE_QUALIFIED and isinstance(normalized.get("work"), dict):
            normalized["work"]["sqlite_vm_steps"] = 0
        payload_sha = NAV.canonical_digest(normalized)
    else:
        metrics = _metrics_from_payload(route, status, None)
        payload_sha = None
    return {
        "expected_status": status,
        "expected_code": expected.get("error_code"),
        "expected_payload_sha256": payload_sha,
        "expected_outcome": metrics["outcome"],
        "expected_result_count": metrics["result_count"],
        "expected_partial": metrics["partial"],
        "expected_empty": metrics["empty"],
        "expected_complete": metrics["complete"],
        "expected_truncated": metrics["truncated"],
        "candidate_count": expected["candidate_count"],
        "work_availability": expected["work_availability"],
        "oracle_work": expected["oracle_work"],
    }


# ---------------------------------------------------------------------------
# Safety output marker / atomic writes (reuse #256 primitives)
# ---------------------------------------------------------------------------


def _marker_validate(directory: Path, harness_sha256: str) -> dict[str, Any]:
    marker_path = directory / OUTPUT_MARKER_NAME
    if not os.path.lexists(marker_path):
        fail(
            "output_marker_missing",
            "existing output directory has no dedicated symbol-scale marker; refusing to reuse or delete",
        )
    try:
        st = os.lstat(str(marker_path))
    except OSError:
        fail("output_marker_invalid", "symbol-scale output marker unreadable")
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        fail("output_marker_invalid", "symbol-scale output marker must be a regular file")
    if int(st.st_nlink) != 1:
        fail("output_marker_invalid", "symbol-scale output marker must not be a hardlink")
    try:
        marker = json.loads(marker_path.read_text(encoding="utf-8"))
    except Exception as exc:
        fail("output_marker_invalid", f"symbol-scale output marker invalid JSON: {exc}")
    if not isinstance(marker, dict) or set(marker.keys()) != {
        "kind", "schema_version", "harness_sha256"
    }:
        fail("output_marker_mismatch", "symbol-scale output marker fields not recognized")
    if (
        marker.get("kind") != OUTPUT_MARKER_KIND
        or marker.get("schema_version") != OUTPUT_MARKER_SCHEMA_VERSION
    ):
        fail("output_marker_mismatch", "symbol-scale output marker kind/schema mismatch")
    if marker.get("harness_sha256") != harness_sha256:
        fail("output_marker_mismatch", "symbol-scale output marker harness identity mismatch")
    return marker


def _marker_bytes(harness_sha256: str) -> bytes:
    return (
        json.dumps(
            {
                "kind": OUTPUT_MARKER_KIND,
                "schema_version": OUTPUT_MARKER_SCHEMA_VERSION,
                "harness_sha256": harness_sha256,
            },
            ensure_ascii=False,
            indent=2,
            sort_keys=True,
        )
        + "\n"
    ).encode("utf-8")


def prepare_output_directory(
    path: Path,
    repo_root: Path,
    harness_sha256: str,
    *,
    force: bool = False,
    allow_existing_marked: bool = False,
) -> Path:
    resolved = NAV.ensure_outside_repo(Path(path), repo_root)
    if os.path.lexists(resolved):
        if not resolved.is_dir():
            fail("output_not_directory", "benchmark output path must be a directory")
        _marker_validate(resolved, harness_sha256)
        if force:
            _marker_validate(resolved, harness_sha256)
            shutil.rmtree(resolved)
        elif allow_existing_marked:
            return resolved
        else:
            fail("output_exists", f"output exists (use --force): {path}")
    if not os.path.lexists(resolved):
        resolved.mkdir(parents=True, exist_ok=True)
    NAV._safe_write_bytes(resolved / OUTPUT_MARKER_NAME, _marker_bytes(harness_sha256))
    return resolved


def write_json_atomic(path: Path, obj: Any) -> None:
    data = (
        json.dumps(obj, ensure_ascii=False, indent=2, sort_keys=True) + "\n"
    ).encode("utf-8")
    NAV._safe_write_bytes(path, data)


# ---------------------------------------------------------------------------
# Server / raw index / fixture helpers
# ---------------------------------------------------------------------------


def start_symbol_server(
    binary: str,
    index_dir: Path,
    root: Path,
    pin: str,
    *,
    enable_substring: bool,
    enable_qualified: bool,
    timeout: float,
    log_path: Path,
) -> tuple[subprocess.Popen, int, dict[str, Any], float]:
    port = NAV.free_port()
    log_path.parent.mkdir(parents=True, exist_ok=True)
    log = open(log_path, "wb")
    cmd = [
        binary,
        "serve",
        "-i", str(index_dir),
        "--root", str(root),
        "--snapshot", pin,
        "--bind", "127.0.0.1",
        "-p", str(port),
    ]
    if enable_substring:
        cmd.append("--symbol-name-substring")
    if enable_qualified:
        cmd.append("--symbol-name-qualified")
    started = time.perf_counter()
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.DEVNULL,
        stdout=log,
        stderr=subprocess.STDOUT,
    )

    def cleanup_failed() -> None:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except Exception:
                proc.kill()
                try:
                    proc.wait(timeout=10)
                except Exception:
                    pass

    try:
        deadline = time.monotonic() + timeout
        while True:
            if proc.poll() is not None:
                cleanup_failed()
                fail("server_exited", f"xref serve exited before ready with code {proc.returncode}")
            if time.monotonic() > deadline:
                cleanup_failed()
                fail("server_timeout", "xref serve did not become ready in time")
            res = NAV.http_json_request(port, "/api/v1/health", {}, timeout=2.0)
            if (
                res["status"] == 200
                and isinstance(res["payload"], dict)
                and res["payload"].get("ready") is True
                and res["payload"].get("snapshot_id") == pin
            ):
                return proc, port, res["payload"], time.perf_counter() - started
            time.sleep(0.05)
    except BaseException:
        cleanup_failed()
        raise
    finally:
        log.close()


def _source_text_synthetic_factory(target_symbols: int, seed: int):
    def get(path: str) -> str:
        return synthetic_source_lookup(path, target_symbols, seed)
    return get


def build_and_inspect_symbol_index(
    binary: str,
    source_dir: Path,
    index_dir: Path,
    *,
    expected_files: int,
    expected_symbols: int | None,
    threads: int,
    timeout: float,
    time_bin: str | None,
) -> tuple[str, dict[str, Any], dict[str, Any], RawIndex]:
    env = dict(os.environ, RAYON_NUM_THREADS=str(threads))
    result = NAV.run_measured_process(
        [binary, "index", str(source_dir), "-o", str(index_dir)],
        env=env,
        timeout=timeout,
        time_bin=time_bin,
    )
    if result["exit"] != 0:
        fail("index_failed", f"xref index failed with exit {result['exit']}")
    facts = NAV.parse_facts(result["stdout"])
    current = index_dir / "CURRENT"
    if not current.is_file():
        fail("index_missing_current", "index did not publish CURRENT")
    pin = current.read_text(encoding="utf-8").strip()
    if not pin:
        fail("index_invalid_pin", "empty CURRENT generation id")
    manifest_path = index_dir / "generations" / pin / "manifest.json"
    if not manifest_path.is_file():
        fail("index_missing_manifest", "index generation manifest missing")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if not isinstance(manifest, dict):
        fail("index_invalid_manifest", "index manifest is not an object")
    sqlite_path = index_dir / "generations" / pin / "index.sqlite"
    raw = RawIndex(sqlite_path)
    if len(raw.files) != expected_files:
        fail(
            "index_files_mismatch",
            f"raw SQLite files={len(raw.files)} expected {expected_files}",
        )
    if expected_symbols is not None and len(raw.symbols) != expected_symbols:
        fail(
            "index_symbols_mismatch",
            f"raw SQLite symbols={len(raw.symbols)} expected target {expected_symbols}",
        )
    if int(manifest.get("files", -1)) != len(raw.files):
        fail("index_manifest_mismatch", "manifest files != SQLite files")
    if int(manifest.get("symbols", -1)) != len(raw.symbols):
        fail("index_manifest_mismatch", "manifest symbols != SQLite symbols")
    generation_dir = index_dir / "generations" / pin
    gen_files = []
    for p in sorted(
        [x for x in generation_dir.rglob("*") if x.is_file()],
        key=lambda x: str(x.relative_to(generation_dir)),
    ):
        rel = str(p.relative_to(generation_dir)).replace("\\", "/")
        if rel.endswith("-shm"):
            continue
        gen_files.append({
            "name": rel,
            "bytes": p.stat().st_size,
            "sha256": NAV.sha256_file(p),
        })
    gen_bytes = sum(g["bytes"] for g in gen_files)
    facts_dir = index_dir / "facts"
    facts_files = 0
    facts_bytes = 0
    if facts_dir.is_dir():
        for p in facts_dir.rglob("*"):
            if p.is_file():
                facts_files += 1
                facts_bytes += p.stat().st_size
    total_bytes = NAV.dir_bytes(index_dir)
    other_bytes = total_bytes - gen_bytes - facts_bytes
    if other_bytes < 0:
        other_bytes = 0
    index_public = {
        "generation": "",
        "pin": pin,
        "format": int(manifest.get("format", -1)),
        "extractor_version": int(manifest.get("extractor_version", -1)),
        "files": int(manifest.get("files", -1)),
        "symbols": int(manifest.get("symbols", -1)),
        "refs": int(manifest.get("refs", -1)),
        "index_dir_bytes": total_bytes,
        "generation_dir_bytes": gen_bytes,
        "facts_bytes": facts_bytes,
        "facts_files": facts_files,
        "other_bytes": other_bytes,
        "generation_files": gen_files,
        "manifest_files": int(manifest.get("files", -1)),
        "manifest_symbols": int(manifest.get("symbols", -1)),
        "manifest_refs": int(manifest.get("refs", -1)),
        "raw_sqlite_files": len(raw.files),
        "raw_sqlite_symbols": len(raw.symbols),
        "raw_sqlite_symbol_locations": len(raw.locations),
        "raw_rows_match_index": True,
    }
    build_public = {
        "generation": "",
        "wall_s": result["wall_s"],
        "peak_rss_kb": result["peak_rss_kb"],
        "exit": result["exit"],
        "facts": facts,
        "measurement_tool": "usr_bin_time_v" if time_bin else "wall_only",
        "rayon_threads": threads,
    }
    return pin, index_public, build_public, raw


def build_legacy_index_fixture(
    generation: str, files: dict[str, str], mtimes: dict[str, int]
) -> tuple[dict[str, str], list[dict[str, Any]]]:
    # create_git_fixture needs generation entries; caller handles repo.
    entries = []
    for path in sorted(files, key=lambda p: p.encode("utf-8")):
        text = files[path]
        data = text.encode("utf-8")
        entries.append({
            "path": path,
            "lang": synthetic_lang_for_path(path),
            "size": len(data),
            "mtime": mtimes[path],
            "sha256": hashlib.sha256(data).hexdigest(),
            "text": text,
        })
    return files, entries


# ---------------------------------------------------------------------------
# Resource preflight (1M opt-in only; never executes)
# ---------------------------------------------------------------------------


def symbol_resource_preflight(target_symbols: int, out_dir: Path, allow_1m: bool) -> dict[str, Any]:
    env = NAV.environment(out_dir)
    if target_symbols >= SPECIAL_INDEXED_SYMBOLS:
        files_estimated = synthetic_file_count(target_symbols)
    else:
        files_estimated = max(1, target_symbols)
    disk_required = max(
        1_000_000_000,
        files_estimated * 8192 + target_symbols * 512 + 512 * 1024 * 1024,
    )
    ram_required_kb = max(
        512 * 1024,
        files_estimated * 16 + target_symbols + 512 * 1024,
    )
    disk_free = env.get("disk_free_bytes")
    ram_total = env.get("ram_total_kb")
    disk_ok = isinstance(disk_free, int) and disk_free >= disk_required
    ram_ok = isinstance(ram_total, int) and ram_total >= ram_required_kb
    blockers: list[str] = []
    if not disk_ok:
        blockers.append("estimated disk requirement exceeds available disk space")
    if not ram_ok:
        blockers.append("estimated RAM requirement exceeds reported total RAM")
    blockers.append("preflight only: no 1M symbol corpus/index/query execution performed")
    if not allow_1m:
        blockers.append("1M execution requires explicit --allow-1m opt-in")
    return {
        "schema_version": 1,
        "kind": "openxref-symbol-navigation-scale-preflight",
        "status": "preflight_only",
        "executed": False,
        "symbols_requested": target_symbols,
        "files_estimated": files_estimated,
        "estimated_symbols_note": "the target is a requested planning scale, not a measured result",
        "allow_1m": allow_1m,
        "resource_estimate_ok": bool(disk_ok and ram_ok),
        "checks": {
            "disk_sufficient_estimate": bool(disk_ok),
            "ram_sufficient_estimate": bool(ram_ok),
        },
        "estimate": {
            "label": "conservative planning estimate, not a 1M benchmark result",
            "basis": "8192 bytes/file + 512 bytes/symbol + 512 MiB base disk; 16 KiB/file + 1 KiB/symbol + 512 MiB RAM",
            "files_estimated": files_estimated,
            "symbols_requested": target_symbols,
            "disk_required_bytes": disk_required,
            "ram_required_kb": ram_required_kb,
        },
        "environment": env,
        "blockers": blockers,
        "limitations": [
            "no 1M symbols or the estimated files were generated, indexed or measured by this preflight",
            "estimates are not extrapolated benchmark numbers",
        ],
    }


# ---------------------------------------------------------------------------
# Public report allowlist / redaction
# ---------------------------------------------------------------------------


PUBLIC_KEYS = {
    "schema_version", "kind", "status", "identity", "environment", "measurement",
    "corpus", "raw_oracle_digest", "query_manifest", "indexes", "builds",
    "servers", "queries", "controls", "recall_summary", "limitations",
    "redaction",
    "repo_commit", "repo_dirty", "tool_version", "index_format",
    "binary_sha256", "binary_bytes", "harness_sha256", "build_fingerprint_sha256",
    "platform", "kernel", "machine", "cpu_model", "cpu_count", "ram_total_kb",
    "disk_free_bytes", "disk_total_bytes", "python",
    "warmup_requests", "measured_warm_requests", "reopened_requests",
    "reopened_sequential_pass", "http_timeout_s", "latency_unit",
    "percentile_method", "warm_reopened_separated",
    "fixture_id", "primary_generation", "files", "paths_sha256",
    "source_digest", "generator", "upstream", "generations", "entries",
    "label", "pin", "path", "lang", "size", "mtime", "sha256", "text",
    "git_blob_sha1", "bytes", "name", "version", "seed", "files_requested",
    "target_symbols", "bulk_files", "fill_symbols", "special_symbols",
    "special_files", "bulk_symbols_per_file", "corpus_symbols",
    "symbols_requested", "files_estimated",
    "repository", "tag", "commit", "source_template", "file_count",
    "total_bytes", "raw_sqlite", "raw_targets", "selector", "symbol_id",
    "identity", "symbols", "symbol_locations", "symbols_by_kind",
    "symbols_by_lang", "symbols_by_scheme", "max_symbol_id",
    "max_same_name_bucket", "max_same_name_bucket_name",
    "top_same_name_buckets", "count", "raw_symbols_digest",
    "raw_locations_digest", "generation", "queries", "bindings",
    "digest_sha256",
    # index/build/server
    "format", "extractor_version", "refs", "index_dir_bytes",
    "generation_dir_bytes", "facts_bytes", "facts_files", "other_bytes",
    "generation_files", "manifest_files", "manifest_symbols", "manifest_refs",
    "raw_sqlite_files", "raw_sqlite_symbols", "raw_sqlite_symbol_locations",
    "raw_rows_match_index", "tree_descendants_enabled",
    "symbol_name_substring_enabled", "symbol_name_qualified_enabled",
    "wall_s", "peak_rss_kb", "exit", "facts", "measurement_tool",
    "rayon_threads", "hits", "misses", "start_wall_s", "warm_rss",
    "reopened_sequential_pass_metrics", "reopened_rss", "rss", "reopened",
    "sampled", "sample_count", "rss_samples_kb", "rss_start_kb",
    "rss_peak_kb", "rss_end_kb", "sampling_note", "read_only_unchanged",
    # manifest/query results/oracle/raw facts
    "query_id", "route", "variant", "category", "tags", "params",
    "oracle", "raw_oracle", "capture", "requests", "summary", "recall",
    "expected_status", "expected_code", "expected_payload_sha256",
    "expected_outcome", "expected_result_count", "expected_partial",
    "expected_empty", "expected_complete", "expected_truncated",
    "candidate_count", "work_availability", "oracle_work", "available",
    "reason", "source", "oracle_candidate_count", "oracle_work_note",
    "oracle_total_matches", "oracle_top_k_count", "in_budget_expected_count",
    "returned_count", "returned_in_oracle_top_k", "top_k_recall",
    "in_budget_recall", "partial_empty_with_oracle_matches", "outcome",
    "payload", "request_id", "phase", "seq", "status", "latency_ms",
    "body_bytes", "response_sha256", "result_count", "partial", "empty",
    "complete", "truncated", "work", "error_code", "error",
    "warmup", "warm", "reopened", "n", "errors", "p50_ms", "p95_ms",
    "max_ms", "control_id", "expected_code", "observed", "code",
    "allowlist_version", "allowlist_ok", "forbidden_hits",
    "absolute_path_scan_ok", "self_check",
    # response/raw facts keys
    "snapshot_id", "entries", "truncated", "container", "limit",
    "next_offset", "role", "start_byte", "end_byte", "start_line",
    "start_character", "end_line", "end_character", "location",
    "location_id", "line", "col", "end_col", "candidates", "location_id",
    "candidates", "total_rows", "rows", "match_count", "ordered_matches",
    "total_symbols", "total_matches", "matches_within_scan_budget",
    "first_match_ordinal", "k_plus_1_match_ordinal", "top_matches",
    "scan_budget", "limit", "same_name_total_rows", "exact_matches_total",
    "unqualified_container_rows_total", "ordered_exact_matches",
    "unqualified_row_ordinals", "oracle_top_k_matches", "ordinal",
    "known", "candidate_total", "file_hash", "file_size",
    "raw_oracle_digest", "recall_summary", "route", "query_count",
    "queries_with_positive_denominator", "top_k_numerator",
    "top_k_denominator", "top_k_rate", "in_budget_numerator",
    "in_budget_denominator", "in_budget_rate",
    "partial_empty_with_oracle_matches_count", "budget_exhausted_count",
    "missing_qualification_metadata_count", "by_route", "by_category",
    "overall", "sqlite_vm_steps", "returned_in_budget_expected",
    "routes", "categories", "target_key", "corpus_files", "scheme", "kind",
    "algorithm", "scanned_rows", "matches_seen", "entries_returned",
    "cursor_probes", "unqualified_container_rows", "retryable",
    "start_line", "start_character", "end_line", "end_character",
    "offset", "prefix", "substring", "role",
    # preflight JSON fields
    "executed", "allow_1m", "resource_estimate_ok", "checks",
    "disk_sufficient_estimate", "ram_sufficient_estimate", "estimate",
    "basis", "disk_required_bytes", "ram_required_kb", "blockers",
    "estimated_symbols_note",
    # Frozen full symbol/location oracle facts (compressed, identity-bound)
    "oracle_facts", "oracle_facts_digest", "encoding",
    "payload_gzip_base64", "payload_sha256", "files_count",
    "symbols_count", "locations_count",
}


FORBIDDEN_PATTERNS = [
    item
    for item in NAV.FORBIDDEN_PATH_PATTERNS
    if item[0] != "windows_drive_path"
] + [
    (
        "windows_drive_path",
        re.compile(
            r"(?<![A-Za-z0-9])[A-Za-z]:\\"
            r"(?:(?:[^\\\s\"']+\\)|(?:[^\\\s\"']{2,})(?=[\"'\s]|$))"
        ),
    ),
]


def walk_keys_strings(value: Any, keys: set[str], strings: list[str]) -> None:
    if isinstance(value, dict):
        for k, v in value.items():
            if not isinstance(k, str):
                fail("report_invalid", "non-string object key")
            keys.add(k)
            walk_keys_strings(v, keys, strings)
    elif isinstance(value, list):
        for item in value:
            walk_keys_strings(item, keys, strings)
    elif isinstance(value, str):
        strings.append(value)


def check_public_allowlist_and_redaction(
    report: dict[str, Any], forbidden_markers: list[str] | tuple[str, ...] = ()
) -> None:
    keys: set[str] = set()
    strings: list[str] = []
    walk_keys_strings(report, keys, strings)
    unknown = sorted(k for k in keys if k not in PUBLIC_KEYS)
    if unknown:
        fail(
            "unknown_public_field",
            f"report contains non-allowlisted field(s): {', '.join(unknown[:10])}",
        )
    hits = []
    for name, pattern in FORBIDDEN_PATTERNS:
        if any(pattern.search(s) for s in strings):
            hits.append(name)
    for marker in forbidden_markers:
        if marker and any(marker in s for s in strings):
            hits.append("custom_forbidden_marker")
    if hits:
        fail(
            "private_marker_leak",
            f"report failed redaction scan: {', '.join(sorted(set(hits)))}",
        )


def redaction_section(report: dict[str, Any], markers: list[str]) -> dict[str, Any]:
    check_public_allowlist_and_redaction(report, markers)
    return {
        "allowlist_version": 1,
        "allowlist_ok": True,
        "forbidden_hits": [],
        "absolute_path_scan_ok": True,
        "self_check": "passed",
    }


# ---------------------------------------------------------------------------
# Verifier helpers
# ---------------------------------------------------------------------------


def _validate_source_generation(
    corpus: dict[str, Any], generation: dict[str, Any], fixture_kind: str
) -> tuple[Any, str]:
    label = generation["label"]
    if fixture_kind == KIND_SYNTHETIC:
        # Return lazy lookup + verify source digest/paths digest from the
        # declared indexed-symbol target (never from a file count).
        target_symbols = corpus["generator"]["target_symbols"]
        seed = corpus["generator"]["seed"]
        def lookup(path: str) -> str:
            try:
                return synthetic_source_lookup(path, target_symbols, seed)
            except KeyError as exc:
                raise VerificationError("raw_oracle_mismatch", f"unknown synthetic source path {path}") from exc
        return lookup, synthetic_source_digest(target_symbols, seed)
    entries = generation.get("entries")
    _require(
        isinstance(entries, list) and entries,
        "corpus_invalid",
        f"generation {label} public entries missing",
    )
    mapping: dict[str, str] = {}
    seen = set()
    for e in entries:
        _require(isinstance(e, dict), "corpus_invalid", "entry invalid")
        _require(
            {"path", "lang", "size", "mtime", "sha256", "text"}.issubset(e.keys()),
            "corpus_invalid",
            "entry fields missing",
        )
        path = e["path"]
        _require(
            isinstance(path, str) and path and path not in seen and _safe_repo_relative_path(path),
            "corpus_invalid",
            "entry path invalid",
        )
        seen.add(path)
        text = e["text"]
        _require(isinstance(text, str), "corpus_invalid", "entry text invalid")
        data = text.encode("utf-8")
        _require(
            len(data) == e["size"] and hashlib.sha256(data).hexdigest() == e["sha256"],
            "corpus_invalid",
            f"entry text hash/size mismatch {path}",
        )
        mapping[path] = text
    if fixture_kind == KIND_LINUX:
        _require(len(entries) == len(LINUX_SLICE_FILES), "corpus_invalid", "linux file count mismatch")
        for e in entries:
            expected = next((f for f in LINUX_SLICE_FILES if f["path"] == e["path"]), None)
            _require(expected is not None, "corpus_invalid", f"linux unexpected path {e['path']}")
            _require(
                e["sha256"] == expected["sha256"]
                and e["size"] == expected["bytes"]
                and e["lang"] == expected["lang"],
                "corpus_invalid",
                f"linux file metadata mismatch {e['path']}",
            )
    if fixture_kind == KIND_SMOKE:
        files = smoke_files(label)
        _require(set(mapping) == set(files), "corpus_invalid", f"smoke paths differ for {label}")
        for p, t in files.items():
            _require(mapping[p] == t, "corpus_invalid", f"smoke content differs {label}:{p}")
    def lookup(path: str) -> str:
        if path not in mapping:
            raise VerificationError("raw_oracle_mismatch", f"source path not embedded: {path}")
        return mapping[path]
    digest = hashlib.sha256()
    for path in sorted(mapping, key=lambda p: p.encode("utf-8")):
        digest.update(path.encode("utf-8"))
        digest.update(b"\0")
        digest.update(hashlib.sha256(mapping[path].encode("utf-8")).hexdigest().encode("ascii"))
        digest.update(b"\n")
    return lookup, digest.hexdigest()


def _verify_summary_phase(events: list[dict[str, Any]], stored: Any, context: str) -> None:
    _exact_keys(
        stored,
        {"n", "errors", "partial", "empty", "p50_ms", "p95_ms", "max_ms"},
        "summary_mismatch",
        context,
    )
    lat = [e["latency_ms"] for e in events]
    expected = {
        "n": len(events),
        "errors": sum(1 for e in events if e["outcome"] == "error"),
        "partial": sum(1 for e in events if e["partial"]),
        "empty": sum(1 for e in events if e["empty"]),
        **NAV.percentile_summary(lat),
    }
    _require(stored == expected, "summary_mismatch", f"{context} summary mismatch")


def _verify_rss(rss: Any, context: str) -> None:
    _exact_keys(
        rss,
        {
            "sampled", "sample_count", "rss_samples_kb", "rss_start_kb",
            "rss_peak_kb", "rss_end_kb", "sampling_note",
        },
        "server_resource_invalid",
        context,
    )
    samples = rss["rss_samples_kb"]
    _require(
        isinstance(rss["sampled"], bool)
        and isinstance(samples, list)
        and isinstance(rss["sampling_note"], str)
        and rss["sampling_note"],
        "server_resource_invalid",
        f"{context} rss shape",
    )
    _require(
        isinstance(rss["sample_count"], int)
        and not isinstance(rss["sample_count"], bool)
        and rss["sample_count"] == len(samples),
        "server_resource_invalid",
        f"{context} sample_count",
    )
    if rss["sampled"]:
        _require(
            samples
            and all(
                isinstance(x, int) and not isinstance(x, bool) and x > 0
                for x in samples
            ),
            "server_resource_invalid",
            f"{context} sampled RSS invalid",
        )
        _require(
            rss["rss_start_kb"] == samples[0]
            and rss["rss_end_kb"] == samples[-1]
            and rss["rss_peak_kb"] == max(samples),
            "server_resource_invalid",
            f"{context} RSS summary mismatch",
        )
    else:
        _require(
            not samples
            and rss["rss_start_kb"] is None
            and rss["rss_peak_kb"] is None
            and rss["rss_end_kb"] is None,
            "server_resource_invalid",
            f"{context} unsampled RSS not empty",
        )


def _frozen_manifest_queries(
    fixture_kind: str,
    generations: list[dict[str, Any]],
    raw_targets_by_label: dict[str, dict[str, dict[str, Any]]],
) -> list[dict[str, Any]]:
    expected_labels = ["A", "B"] if fixture_kind == KIND_SMOKE else ["serving"]
    _require(
        [g.get("label") for g in generations if isinstance(g, dict)] == expected_labels,
        "corpus_invalid",
        "generation label/order mismatch",
    )
    out: list[dict[str, Any]] = []
    for gen in generations:
        label = gen["label"]
        pin = gen["pin"]
        out.extend(
            expand_manifest_and_specs(
                fixture_kind, label, pin, raw_targets_by_label
            )
        )
    return out


def _expected_control_specs(
    fixture_kind: str,
    frozen_queries: list[dict[str, Any]],
    gen_by_label: dict[str, dict[str, Any]],
    raw_targets_by_label: dict[str, dict[str, dict[str, Any]]],
    primary_label: str,
) -> dict[str, dict[str, Any]]:
    expected: dict[str, dict[str, Any]] = {}

    def first_params(route: str, label: str) -> dict[str, Any]:
        for mq in frozen_queries:
            if mq["route"] == route and mq["generation"] == label:
                return copy.deepcopy(mq["params"])
        raise VerificationError("control_mismatch", f"no frozen query for {route}/{label}")

    wrong_routes = {
        "wrong_pin_symbols_legacy": ROUTE_SYMBOLS,
        "wrong_pin_symbols_prefix": ROUTE_PREFIX,
        "wrong_pin_symbols_substring": ROUTE_SUBSTRING,
        "wrong_pin_symbols_qualified": ROUTE_QUALIFIED,
        "wrong_pin_symbols_location": ROUTE_LOCATION,
    }
    for cid, route in wrong_routes.items():
        params = first_params(route, primary_label)
        params["snapshot_id"] = WRONG_PIN
        expected[cid] = {
            "generation": primary_label,
            "route": route,
            "params": params,
            "expected_status": 409,
            "expected_code": "snapshot_mismatch",
        }
    expected["name_substring_disabled"] = {
        "generation": primary_label,
        "route": ROUTE_SUBSTRING,
        "params": first_params(ROUTE_SUBSTRING, primary_label),
        "expected_status": 409,
        "expected_code": "symbol_name_substring_unavailable",
    }
    expected["name_qualified_disabled"] = {
        "generation": primary_label,
        "route": ROUTE_QUALIFIED,
        "params": first_params(ROUTE_QUALIFIED, primary_label),
        "expected_status": 409,
        "expected_code": "symbol_name_qualified_unavailable",
    }
    expected["location_unknown"] = {
        "generation": primary_label,
        "route": ROUTE_LOCATION,
        "params": {
            "symbol_id": UNKNOWN_LOCATION_ID,
            "snapshot_id": gen_by_label[primary_label]["pin"],
        },
        "expected_status": 404,
        "expected_code": "not_found",
    }
    if fixture_kind == KIND_SMOKE:
        pin_a = gen_by_label["A"]["pin"]
        a_symbols = first_params(ROUTE_SYMBOLS, "A")
        expected["cross_generation_pin"] = {
            "generation": "B",
            "route": ROUTE_SYMBOLS,
            "params": a_symbols,
            "expected_status": 409,
            "expected_code": "snapshot_mismatch",
        }
        a_loc_target = raw_targets_to_map(raw_targets_by_label["A"])["overload_def"]
        expected["cross_generation_location_pin"] = {
            "generation": "B",
            "route": ROUTE_LOCATION,
            "params": {
                "symbol_id": str(a_loc_target["symbol_id"]),
                "snapshot_id": pin_a,
            },
            "expected_status": 409,
            "expected_code": "snapshot_mismatch",
        }
    return expected


# ---------------------------------------------------------------------------
# Offline verifier
# ---------------------------------------------------------------------------


def verify_report(
    report: Any,
    *,
    expect_binary_sha256: str | None = None,
    expect_commit: str | None = None,
    forbidden_markers: list[str] | tuple[str, ...] = (),
    script_path: Path | None = None,
) -> dict[str, Any]:
    _require(isinstance(report, dict), "schema_error", "report must be JSON object")
    try:
        check_public_allowlist_and_redaction(report, forbidden_markers)
    except BenchError as exc:
        raise VerificationError(exc.code, exc.message) from exc
    _exact_keys(
        report,
        {
            "schema_version", "kind", "status", "identity", "environment",
            "measurement", "corpus", "raw_oracle_digest", "query_manifest",
            "indexes", "builds", "servers", "queries", "controls",
            "recall_summary", "limitations", "redaction",
        },
        "schema_error",
        "top-level report",
    )
    _require(report["schema_version"] == SCHEMA_VERSION, "schema_error", "schema_version")
    _require(report["kind"] == KIND, "schema_error", "kind mismatch")
    _require(report["status"] == "success", "status_not_success", "status not success")

    identity = report["identity"]
    _exact_keys(
        identity,
        {
            "repo_commit", "repo_dirty", "tool_version", "index_format",
            "binary_sha256", "binary_bytes", "harness_sha256",
            "build_fingerprint_sha256",
        },
        "identity_mismatch",
        "identity",
    )
    _require(
        isinstance(identity["repo_commit"], str)
        and re.fullmatch(r"[0-9a-f]{40}", identity["repo_commit"]) is not None,
        "identity_mismatch",
        "repo_commit invalid",
    )
    _require(identity["repo_dirty"] == "false", "identity_mismatch", "binary must be clean")
    _require(
        isinstance(identity["binary_sha256"], str)
        and re.fullmatch(r"[0-9a-f]{64}", identity["binary_sha256"]) is not None,
        "identity_mismatch",
        "binary_sha256 invalid",
    )
    actual_script = script_path or SCRIPT_PATH
    _require(
        identity["harness_sha256"] == NAV.sha256_file(actual_script),
        "harness_hash_mismatch",
        "harness_sha256 mismatch",
    )
    _require(
        isinstance(identity["binary_bytes"], int) and identity["binary_bytes"] > 0,
        "identity_mismatch",
        "binary_bytes invalid",
    )
    _require(
        isinstance(identity["index_format"], int) and identity["index_format"] > 0,
        "identity_mismatch",
        "index_format invalid",
    )
    body = {k: v for k, v in identity.items() if k != "build_fingerprint_sha256"}
    _require(
        identity["build_fingerprint_sha256"] == NAV.canonical_digest(body),
        "identity_mismatch",
        "build_fingerprint_sha256 mismatch",
    )
    if expect_binary_sha256 is not None:
        _require(identity["binary_sha256"] == expect_binary_sha256, "binary_mismatch", "binary pin mismatch")
    if expect_commit is not None:
        _require(identity["repo_commit"] == expect_commit, "commit_mismatch", "commit pin mismatch")

    env = report["environment"]
    _exact_keys(
        env,
        {
            "platform", "kernel", "machine", "cpu_model", "cpu_count",
            "ram_total_kb", "disk_free_bytes", "disk_total_bytes", "python",
        },
        "schema_error",
        "environment",
    )
    _require(
        all(
            isinstance(env[k], str) and env[k]
            for k in ("platform", "kernel", "machine", "python")
        )
        and (env["cpu_model"] is None or isinstance(env["cpu_model"], str))
        and isinstance(env["cpu_count"], int)
        and not isinstance(env["cpu_count"], bool)
        and env["cpu_count"] > 0
        and (
            env["ram_total_kb"] is None
            or (
                isinstance(env["ram_total_kb"], int)
                and not isinstance(env["ram_total_kb"], bool)
                and env["ram_total_kb"] > 0
            )
        )
        and isinstance(env["disk_free_bytes"], int)
        and not isinstance(env["disk_free_bytes"], bool)
        and env["disk_free_bytes"] >= 0
        and isinstance(env["disk_total_bytes"], int)
        and not isinstance(env["disk_total_bytes"], bool)
        and env["disk_total_bytes"] >= env["disk_free_bytes"],
        "schema_error",
        "environment invalid",
    )
    measurement = report["measurement"]
    _exact_keys(
        measurement,
        {
            "warmup_requests", "measured_warm_requests", "reopened_requests",
            "reopened_sequential_pass", "http_timeout_s", "latency_unit",
            "percentile_method", "warm_reopened_separated",
        },
        "measurement_invalid",
        "measurement",
    )
    _require(
        isinstance(measurement["warmup_requests"], int) and measurement["warmup_requests"] >= 1,
        "measurement_invalid",
        "warmup_requests invalid",
    )
    _require(
        isinstance(measurement["measured_warm_requests"], int)
        and measurement["measured_warm_requests"] >= MIN_WARM_SAMPLES,
        "measurement_invalid",
        "measured warm samples <20",
    )
    _require(
        isinstance(measurement["reopened_requests"], int) and measurement["reopened_requests"] >= 1,
        "measurement_invalid",
        "reopened_requests invalid",
    )
    _require(
        measurement["reopened_sequential_pass"] is True,
        "measurement_invalid",
        "reopened_sequential_pass must be true",
    )
    _require(
        isinstance(measurement["http_timeout_s"], (int, float))
        and not isinstance(measurement["http_timeout_s"], bool)
        and math.isfinite(float(measurement["http_timeout_s"]))
        and measurement["http_timeout_s"] > 0,
        "measurement_invalid",
        "http_timeout_s invalid",
    )
    timeout_ms = float(measurement["http_timeout_s"]) * 1000.0
    _require(measurement["latency_unit"] == "ms", "measurement_invalid", "latency_unit")
    _require(measurement["percentile_method"] == "nearest_rank", "measurement_invalid", "percentile_method")
    _require(measurement["warm_reopened_separated"] is True, "measurement_invalid", "warm/reopened separated")

    corpus = report["corpus"]
    _require(isinstance(corpus, dict), "corpus_invalid", "corpus invalid")
    fixture_kind = corpus.get("kind")
    _require(
        fixture_kind in (KIND_SYNTHETIC, KIND_LINUX, KIND_SMOKE),
        "corpus_invalid",
        "corpus kind unsupported",
    )
    common_corpus_keys = {
        "fixture_id", "kind", "primary_generation", "upstream", "files",
        "symbols", "paths_sha256", "source_digest", "generations",
    }
    if fixture_kind == KIND_LINUX:
        _exact_keys(corpus, common_corpus_keys, "corpus_invalid", "corpus")
    else:
        _exact_keys(
            corpus,
            common_corpus_keys | {"generator"},
            "corpus_invalid",
            "corpus",
        )
    _require(
        corpus["fixture_id"] == KIND_NAMES[fixture_kind],
        "corpus_invalid",
        "fixture_id mismatch",
    )
    generations = corpus.get("generations")
    _require(isinstance(generations, list) and generations, "corpus_invalid", "generations missing")
    generator_desc = None
    if fixture_kind == KIND_SYNTHETIC:
        generator_desc = corpus.get("generator")
        _exact_keys(
            generator_desc,
            {
                "name", "version", "seed", "target_symbols", "files_requested",
                "special_files", "special_symbols", "bulk_files",
                "bulk_symbols_per_file", "fill_symbols",
            },
            "corpus_invalid",
            "generator",
        )
        _require(generator_desc["name"] == HARNESS_NAME, "corpus_invalid", "generator name")
        _require(
            generator_desc["version"] == SYNTHETIC_GENERATOR_VERSION,
            "corpus_invalid",
            "generator version",
        )
        _require(
            isinstance(generator_desc["seed"], int)
            and not isinstance(generator_desc["seed"], bool)
            and generator_desc["seed"] >= 0
            and isinstance(generator_desc["target_symbols"], int)
            and not isinstance(generator_desc["target_symbols"], bool)
            and generator_desc["target_symbols"] >= 10_000,
            "corpus_invalid",
            "generator fields invalid",
        )
        try:
            layout = synthetic_layout(generator_desc["target_symbols"])
        except ValueError as exc:
            raise VerificationError("corpus_invalid", str(exc)) from exc
        _require(
            generator_desc["files_requested"] == layout["files"]
            and generator_desc["special_files"] == layout["special_files"]
            and generator_desc["special_symbols"] == layout["special_symbols"]
            and generator_desc["bulk_files"] == layout["bulk_files"]
            and generator_desc["bulk_symbols_per_file"] == layout["bulk_symbols_per_file"]
            and generator_desc["fill_symbols"] == layout["fill_symbols"],
            "scale_mismatch",
            "generator layout disagrees with declared symbol target",
        )
    elif corpus.get("generator") is not None:
        raise VerificationError("corpus_invalid", "unexpected generator for non-synthetic corpus")
    if fixture_kind == KIND_LINUX:
        upstream = corpus.get("upstream")
        _exact_keys(
            upstream,
            {
                "repository", "tag", "commit", "source_template", "file_count",
                "total_bytes", "files",
            },
            "corpus_invalid",
            "linux upstream",
        )
        _require(
            upstream["repository"] == NAV.LINUX_SLICE_REPOSITORY
            and upstream["tag"] == NAV.LINUX_SLICE_TAG
            and upstream["commit"] == NAV.LINUX_SLICE_COMMIT
            and upstream["source_template"] == NAV.LINUX_SLICE_SOURCE_TEMPLATE
            and upstream["file_count"] == len(LINUX_SLICE_FILES)
            and upstream["total_bytes"] == NAV.LINUX_SLICE_TOTAL_BYTES
            and isinstance(upstream["files"], list)
            and len(upstream["files"]) == len(LINUX_SLICE_FILES),
            "corpus_invalid",
            "linux upstream provenance mismatch",
        )
        for got, want in zip(upstream["files"], LINUX_SLICE_FILES):
            _exact_keys(
                got,
                {"path", "bytes", "sha256", "git_blob_sha1"},
                "corpus_invalid",
                "linux upstream file",
            )
            _require(
                got["path"] == want["path"]
                and got["bytes"] == want["bytes"]
                and got["sha256"] == want["sha256"]
                and got["git_blob_sha1"] == want["git_blob_sha1"],
                "corpus_invalid",
                "linux upstream file record mismatch",
            )
    elif corpus["upstream"] is not None:
        raise VerificationError("corpus_invalid", "unexpected upstream for non-linux corpus")
    gen_by_label: dict[str, dict[str, Any]] = {}
    source_lookups: dict[str, Any] = {}
    source_digests: dict[str, str] = {}
    for gen in generations:
        _require(isinstance(gen, dict), "corpus_invalid", "generation invalid")
        if fixture_kind == KIND_SYNTHETIC:
            _exact_keys(
                gen,
                {"label", "files", "pin", "source_digest", "raw_sqlite", "raw_targets", "oracle_facts"},
                "corpus_invalid",
                "synthetic generation",
            )
        else:
            _exact_keys(
                gen,
                {
                    "label", "files", "pin", "source_digest", "commit",
                    "entries", "raw_sqlite", "raw_targets", "oracle_facts",
                },
                "corpus_invalid",
                "generation",
            )
            _require(
                isinstance(gen["commit"], str)
                and re.fullmatch(r"[0-9a-f]{40}", gen["commit"]) is not None,
                "corpus_invalid",
                "generation commit invalid",
            )
        label = gen["label"]
        _require(isinstance(label, str) and label and label not in gen_by_label, "corpus_invalid", "label invalid")
        _require(
            isinstance(gen["files"], int)
            and not isinstance(gen["files"], bool)
            and gen["files"] > 0,
            "scale_mismatch",
            f"generation {label} files invalid",
        )
        _require(
            isinstance(gen["pin"], str) and gen["pin"],
            "corpus_invalid",
            "generation pin invalid",
        )
        gen_by_label[label] = gen
        lookup, digest = _validate_source_generation(corpus, gen, fixture_kind)
        source_lookups[label] = lookup
        source_digests[label] = digest
        _require(
            gen["source_digest"] == digest,
            "corpus_digest_mismatch",
            f"generation {label} source_digest mismatch",
        )
        if fixture_kind == KIND_SYNTHETIC:
            _require(
                gen["files"] == corpus["files"] == generator_desc["files_requested"],
                "scale_mismatch",
                "synthetic files scale mismatch",
            )
        elif fixture_kind == KIND_LINUX:
            _require(len(gen["entries"]) == len(LINUX_SLICE_FILES), "corpus_invalid", "linux entries count")
        else:
            expected_paths = set(smoke_files(label))
            _require(
                {e["path"] for e in gen["entries"]} == expected_paths,
                "corpus_invalid",
                "smoke paths mismatch",
            )
    expected_labels = ["A", "B"] if fixture_kind == KIND_SMOKE else ["serving"]
    _require(
        [g["label"] for g in generations] == expected_labels,
        "corpus_invalid",
        "generation order mismatch",
    )
    primary_label = corpus.get("primary_generation")
    _require(primary_label in gen_by_label, "corpus_invalid", "primary_generation invalid")
    _require(
        corpus["source_digest"] == source_digests[primary_label]
        and corpus["paths_sha256"] == source_digests[primary_label],
        "corpus_digest_mismatch",
        "corpus source/paths digest mismatch primary generation",
    )
    if fixture_kind == KIND_SYNTHETIC:
        _require(
            corpus["files"] == gen_by_label[primary_label]["files"],
            "scale_mismatch",
            "corpus files mismatch",
        )
    _require(
        isinstance(corpus["symbols"], int)
        and not isinstance(corpus["symbols"], bool)
        and corpus["symbols"] > 0,
        "scale_mismatch",
        "corpus symbols invalid",
    )
    if fixture_kind == KIND_SMOKE:
        a_entries = {e["path"]: e for e in gen_by_label["A"]["entries"]}
        b_entries = {e["path"]: e for e in gen_by_label["B"]["entries"]}
        _require(
            "lib/rename_old.py" in a_entries
            and "lib/rename_old.py" not in b_entries
            and "lib/rename_new.py" in b_entries
            and "lib/rename_new.py" not in a_entries,
            "corpus_invalid",
            "smoke rename relation missing",
        )
        _require(
            gen_by_label["A"]["pin"] != gen_by_label["B"]["pin"],
            "corpus_invalid",
            "smoke pins must differ",
        )
    # Validate raw_sqlite scales and raw target facts.
    raw_targets_by_label: dict[str, dict[str, dict[str, Any]]] = {}
    for gen in generations:
        label = gen["label"]
        raw = gen["raw_sqlite"]
        _exact_keys(
            raw,
            {
                "files", "symbols", "symbol_locations", "symbols_by_kind",
                "symbols_by_lang", "symbols_by_scheme", "max_symbol_id",
                "max_same_name_bucket", "max_same_name_bucket_name",
                "top_same_name_buckets", "raw_symbols_digest",
                "raw_locations_digest",
            },
            "scale_mismatch",
            f"raw_sqlite[{label}]",
        )
        _require(
            raw["files"] == gen["files"],
            "scale_mismatch",
            "raw sqlite files mismatch",
        )
        _require(
            isinstance(raw["symbols"], int)
            and not isinstance(raw["symbols"], bool)
            and raw["symbols"] > 0,
            "scale_mismatch",
            "raw sqlite symbols invalid",
        )
        if fixture_kind == KIND_SYNTHETIC:
            _require(
                raw["symbols"] == generator_desc["target_symbols"],
                "scale_mismatch",
                "synthetic indexed symbols differ from declared target_symbols",
            )
        _require(
            isinstance(raw["max_symbol_id"], int)
            and not isinstance(raw["max_symbol_id"], bool)
            and raw["max_symbol_id"] >= raw["symbols"],
            "scale_mismatch",
            "raw sqlite max_symbol_id invalid",
        )
        buckets = raw["top_same_name_buckets"]
        _require(
            isinstance(buckets, list)
            and 0 < len(buckets) <= 20
            and all(
                isinstance(item, dict)
                and set(item.keys()) == {"name", "count"}
                and isinstance(item["name"], str)
                and isinstance(item["count"], int)
                and not isinstance(item["count"], bool)
                and item["count"] > 0
                for item in buckets
            )
            and len({item["name"] for item in buckets}) == len(buckets)
            and buckets
            == sorted(
                buckets,
                key=lambda item: (-item["count"], item["name"].encode("utf-8")),
            )
            and raw["max_same_name_bucket"] == buckets[0]["count"]
            and raw["max_same_name_bucket_name"] == buckets[0]["name"]
            and raw["max_same_name_bucket"] <= raw["symbols"],
            "scale_mismatch",
            "raw sqlite same-name buckets invalid",
        )
        for key in ("symbols_by_kind", "symbols_by_lang", "symbols_by_scheme"):
            _require(
                isinstance(raw[key], list)
                and all(
                    isinstance(item, dict)
                    and set(item.keys()) == {"name", "count"}
                    and isinstance(item["name"], str)
                    and isinstance(item["count"], int)
                    and item["count"] >= 0
                    for item in raw[key]
                )
                and len({item["name"] for item in raw[key]}) == len(raw[key])
                and sum(item["count"] for item in raw[key]) == raw["symbols"],
                "scale_mismatch",
                f"raw sqlite {key} sum mismatch",
            )
        _require(
            isinstance(raw["symbol_locations"], int) and raw["symbol_locations"] > 0,
            "scale_mismatch",
            "raw sqlite locations invalid",
        )
        _require(
            re.fullmatch(r"[0-9a-f]{64}", str(raw["raw_symbols_digest"]))
            is not None
            and re.fullmatch(r"[0-9a-f]{64}", str(raw["raw_locations_digest"]))
            is not None,
            "scale_mismatch",
            "raw sqlite digests invalid",
        )
        targets_raw = gen["raw_targets"]
        _require(isinstance(targets_raw, list) and targets_raw, "corpus_invalid", "raw_targets missing")
        expected_selector_keys = set(target_selectors_for_fixture(fixture_kind, label).keys())
        targets_map = {}
        for target in targets_raw:
            _require(
                isinstance(target, dict)
                and set(target.keys()) == {"target_key", "selector", "symbol_id", "identity"},
                "corpus_invalid",
                f"raw target {label} fields invalid",
            )
            key = target["target_key"]
            _require(isinstance(key, str) and key and key not in targets_map, "corpus_invalid", "target key invalid")
            targets_map[key] = target
            ident = target["identity"]
            _require(
                isinstance(ident, dict)
                and set(ident.keys()) == {"symbol_id", "name", "scheme", "kind", "lang", "container"}
                and ident["symbol_id"] == target["symbol_id"],
                "corpus_invalid",
                f"raw target identity invalid {label}:{key}",
            )
            selector = target["selector"]
            _require(
                isinstance(selector, dict)
                and ident["name"] == selector.get("name")
                and (
                    selector.get("container") is None
                    or ident["container"] == selector.get("container")
                ),
                "corpus_invalid",
                f"raw target selector mismatch {label}:{key}",
            )
        _require(
            set(targets_map.keys()) == expected_selector_keys,
            "corpus_invalid",
            f"raw target selectors mismatch for {label}",
        )
        raw_targets_by_label[label] = targets_map
    # Decode and validate the frozen full symbol/location oracle facts sidecar
    # embedded per generation; all per-query raw_oracle values are later
    # recomputed from this shared table rather than trusted per-query.
    facts_raw_by_label: dict[str, RawIndex] = {}
    for gen in generations:
        label = gen["label"]
        raw_obj, tables = _decode_facts_public(gen["oracle_facts"], label)
        _require(
            raw_sqlite_public(raw_obj) == gen["raw_sqlite"],
            "raw_oracle_mismatch",
            f"oracle_facts[{label}] disagrees with raw_sqlite public counts/digests",
        )
        lookup = source_lookups[label]
        if fixture_kind == KIND_SYNTHETIC:
            layout = synthetic_layout(generator_desc["target_symbols"])
            expected_paths = {
                synthetic_path_for(i, generator_desc["target_symbols"])
                for i in range(layout["files"])
            }
        else:
            expected_paths = {e["path"] for e in gen["entries"]}
        _require(
            {f["path"] for f in raw_obj.files.values()} == expected_paths,
            "corpus_invalid",
            f"oracle_facts[{label}] file path set differs from corpus source",
        )
        entry_by_path = (
            {e["path"]: e for e in gen["entries"]}
            if fixture_kind != KIND_SYNTHETIC
            else {}
        )
        source_bytes_by_path: dict[str, bytes] = {}
        for fid in sorted(raw_obj.files):
            frow = raw_obj.files[fid]
            try:
                text = lookup(frow["path"])
            except Exception as exc:
                raise VerificationError(
                    "corpus_invalid",
                    f"oracle_facts[{label}] file missing from source corpus",
                ) from exc
            data = text.encode("utf-8")
            source_bytes_by_path[frow["path"]] = data
            _require(
                len(data) == frow["size"]
                and isinstance(frow["hash"], str)
                and re.fullmatch(r"[0-9a-f]{64}", frow["hash"]) is not None,
                "raw_oracle_mismatch",
                f"oracle_facts[{label}] file size/hash fields invalid for source",
            )
            if fixture_kind != KIND_SYNTHETIC:
                entry = entry_by_path[frow["path"]]
                _require(
                    entry["size"] == frow["size"]
                    and entry["lang"] == frow["lang"],
                    "raw_oracle_mismatch",
                    f"oracle_facts[{label}] file metadata differs from corpus entry",
                )
        for sym in raw_obj.symbols:
            _require(
                isinstance(sym["name"], str)
                and sym["name"]
                and isinstance(sym["scheme"], str)
                and sym["scheme"]
                and isinstance(sym["kind"], str)
                and sym["kind"]
                and isinstance(sym["lang"], str)
                and sym["lang"]
                and (sym["container"] is None or isinstance(sym["container"], str)),
                "raw_oracle_mismatch",
                f"oracle_facts[{label}] symbol identity invalid",
            )
        for loc in raw_obj.locations:
            _require(
                loc["symbol_id"] in raw_obj.symbol_by_id
                and loc["file_id"] in raw_obj.files
                and isinstance(loc["role"], str)
                and loc["role"]
                and loc["line"] >= 1
                and loc["col"] >= 1
                and loc["end_line"] >= 1
                and loc["end_col"] >= 1,
                "raw_oracle_mismatch",
                f"oracle_facts[{label}] location reference invalid",
            )
            data = source_bytes_by_path[raw_obj.files[loc["file_id"]]["path"]]
            _require(
                0 <= loc["start_byte"] <= loc["end_byte"] <= len(data),
                "raw_oracle_mismatch",
                f"oracle_facts[{label}] location byte range outside source",
            )
        for target in raw_targets_by_label[label].values():
            sid = target["symbol_id"]
            _require(
                isinstance(sid, int)
                and sid in raw_obj.symbol_by_id
                and _identity(raw_obj.symbol_by_id[sid]) == target["identity"],
                "raw_oracle_mismatch",
                f"oracle_facts[{label}] target identity not in frozen facts",
            )
        facts_raw_by_label[label] = raw_obj
    _require(
        corpus["symbols"] == gen_by_label[primary_label]["raw_sqlite"]["symbols"],
        "scale_mismatch",
        "corpus symbols mismatch primary raw SQLite symbols",
    )

    # Indexes / builds / servers
    indexes = report["indexes"]
    builds = report["builds"]
    servers = report["servers"]
    _require(
        isinstance(indexes, list) and isinstance(builds, list) and isinstance(servers, list)
        and len(indexes) == len(generations) == len(builds) == len(servers),
        "scale_mismatch",
        "indexes/builds/servers coverage mismatch",
    )
    index_by_label: dict[str, dict[str, Any]] = {}
    for idx in indexes:
        _require(isinstance(idx, dict), "index_invalid", "index item invalid")
        _exact_keys(
            idx,
            {
                "generation", "pin", "format", "extractor_version", "files",
                "symbols", "refs", "index_dir_bytes", "generation_dir_bytes",
                "facts_bytes", "facts_files", "other_bytes", "generation_files",
                "manifest_files", "manifest_symbols", "manifest_refs",
                "raw_sqlite_files", "raw_sqlite_symbols",
                "raw_sqlite_symbol_locations", "raw_rows_match_index",
                "read_only_unchanged",
            },
            "index_invalid",
            "index item",
        )
        label = idx["generation"]
        _require(label in gen_by_label and label not in index_by_label, "index_invalid", "index generation invalid")
        index_by_label[label] = idx
        raw = gen_by_label[label]["raw_sqlite"]
        _require(idx["pin"] == gen_by_label[label]["pin"], "identity_mismatch", "index pin mismatch")
        _require(idx["format"] == identity["index_format"], "index_invalid", "index format mismatch")
        _require(
            isinstance(idx["extractor_version"], int)
            and not isinstance(idx["extractor_version"], bool)
            and idx["extractor_version"] > 0,
            "index_invalid",
            "extractor_version invalid",
        )
        _require(
            isinstance(idx["refs"], int)
            and not isinstance(idx["refs"], bool)
            and idx["refs"] >= 0
            and idx["manifest_refs"] == idx["refs"],
            "index_invalid",
            "index refs invalid",
        )
        for key in ("files", "manifest_files", "raw_sqlite_files"):
            _require(idx[key] == gen_by_label[label]["files"], "scale_mismatch", f"index {key} mismatch")
        for key in ("symbols", "manifest_symbols", "raw_sqlite_symbols"):
            _require(idx[key] == raw["symbols"], "scale_mismatch", f"index {key} mismatch")
        _require(
            idx["raw_sqlite_symbol_locations"] == raw["symbol_locations"],
            "scale_mismatch",
            "index raw symbol_locations mismatch",
        )
        _require(
            idx["raw_rows_match_index"] is True,
            "index_invalid",
            "index raw row match flag missing",
        )
        _require(
            idx["read_only_unchanged"] is True,
            "index_invalid",
            "index read_only_unchanged flag missing/false",
        )
        for key in ("index_dir_bytes", "generation_dir_bytes", "facts_bytes", "facts_files", "other_bytes"):
            _require(
                isinstance(idx[key], int)
                and not isinstance(idx[key], bool)
                and idx[key] >= 0,
                "index_size_mismatch",
                f"index {key} invalid",
            )
        _require(
            isinstance(idx["generation_files"], list) and idx["generation_files"],
            "index_size_mismatch",
            "index generation_files invalid",
        )
        _require(
            idx["generation_dir_bytes"]
            == sum(item["bytes"] for item in idx["generation_files"]),
            "index_size_mismatch",
            "index generation size mismatch",
        )
        _require(
            idx["index_dir_bytes"]
            == idx["generation_dir_bytes"] + idx["facts_bytes"] + idx["other_bytes"]
            and idx["index_dir_bytes"] > 0,
            "index_size_mismatch",
            "index dir size mismatch",
        )
        seen_gen_files = set()
        for item in idx["generation_files"]:
            _require(
                isinstance(item, dict)
                and set(item.keys()) == {"name", "bytes", "sha256"}
                and isinstance(item["name"], str)
                and item["name"]
                and item["name"] not in seen_gen_files
                and isinstance(item["bytes"], int)
                and not isinstance(item["bytes"], bool)
                and item["bytes"] >= 0
                and re.fullmatch(r"[0-9a-f]{64}", str(item["sha256"])) is not None,
                "index_size_mismatch",
                "generation file entry invalid",
            )
            seen_gen_files.add(item["name"])
    build_by_label: dict[str, dict[str, Any]] = {}
    for b in builds:
        _require(isinstance(b, dict), "build_invalid", "build item invalid")
        label = b.get("generation")
        _require(label in gen_by_label and label not in build_by_label, "build_invalid", "build generation invalid")
        build_by_label[label] = b
        _exact_keys(
            b,
            {
                "generation", "wall_s", "peak_rss_kb", "exit", "facts",
                "measurement_tool", "rayon_threads",
            },
            "build_invalid",
            "build item",
        )
        _require(isinstance(b["wall_s"], (int, float)) and b["wall_s"] > 0, "build_invalid", "build wall invalid")
        _require(b["exit"] == 0, "build_invalid", "build exit invalid")
        _require(
            b["measurement_tool"] in ("usr_bin_time_v", "wall_only"),
            "build_invalid",
            "build measurement_tool invalid",
        )
        if b["measurement_tool"] == "usr_bin_time_v":
            _require(
                isinstance(b["peak_rss_kb"], int) and b["peak_rss_kb"] >= 1024,
                "build_invalid",
                "build peak_rss invalid",
            )
        _require(
            isinstance(b["rayon_threads"], int) and b["rayon_threads"] >= 1,
            "build_invalid",
            "build threads invalid",
        )
        facts = b["facts"]
        _require(
            isinstance(facts, dict)
            and set(facts.keys()) == {"hits", "misses"}
            and facts["hits"] == 0
            and facts["misses"] == gen_by_label[label]["files"],
            "build_invalid",
            "build facts invalid",
        )
    server_by_label: dict[str, dict[str, Any]] = {}
    for srv in servers:
        _require(isinstance(srv, dict), "server_resource_invalid", "server item invalid")
        _exact_keys(
            srv,
            {
                "generation", "pin", "symbol_name_substring_enabled",
                "symbol_name_qualified_enabled", "start_wall_s", "warm_rss",
                "reopened_sequential_pass", "reopened_sequential_pass_metrics",
            },
            "server_resource_invalid",
            "server item",
        )
        label = srv["generation"]
        _require(label in gen_by_label and label not in server_by_label, "server_resource_invalid", "server generation invalid")
        server_by_label[label] = srv
        _require(srv["pin"] == gen_by_label[label]["pin"], "identity_mismatch", "server pin mismatch")
        _require(
            srv["symbol_name_substring_enabled"] is True
            and srv["symbol_name_qualified_enabled"] is True,
            "server_resource_invalid",
            "server opt-in flags not recorded enabled",
        )
        _require(
            isinstance(srv["start_wall_s"], (int, float))
            and not isinstance(srv["start_wall_s"], bool)
            and math.isfinite(float(srv["start_wall_s"]))
            and srv["start_wall_s"] > 0,
            "server_resource_invalid",
            "server start_wall invalid",
        )
        _verify_rss(srv["warm_rss"], f"server[{label}].warm_rss")
        _require(srv["reopened_sequential_pass"] is True, "server_resource_invalid", "reopened pass flag missing")
        reopened_metrics = srv["reopened_sequential_pass_metrics"]
        _exact_keys(
            reopened_metrics,
            {"start_wall_s", "rss"},
            "server_resource_invalid",
            f"server[{label}].reopened_sequential_pass_metrics",
        )
        _require(
            isinstance(reopened_metrics["start_wall_s"], (int, float))
            and not isinstance(reopened_metrics["start_wall_s"], bool)
            and math.isfinite(float(reopened_metrics["start_wall_s"]))
            and reopened_metrics["start_wall_s"] > 0,
            "server_resource_invalid",
            "reopened sequential pass metrics missing",
        )
        _verify_rss(
            reopened_metrics["rss"],
            f"server[{label}].reopened_sequential_pass_metrics.rss",
        )

    # Query manifest + frozen query matrix
    qm = report["query_manifest"]
    _exact_keys(
        qm,
        {"schema_version", "queries", "bindings", "digest_sha256"},
        "manifest_mismatch",
        "query_manifest",
    )
    manifest_queries = qm["queries"]
    _require(
        isinstance(manifest_queries, list) and manifest_queries,
        "manifest_mismatch",
        "manifest queries missing",
    )
    bindings = qm["bindings"]
    _exact_keys(
        bindings,
        {
            "binary_sha256", "repo_commit", "index_format", "harness_sha256",
            "primary_generation", "corpus_files", "corpus_symbols", "generations",
            "oracle_facts_digest",
            "warmup_requests", "measured_warm_requests", "reopened_requests",
        },
        "manifest_mismatch",
        "query_manifest.bindings",
    )
    expected_bindings = {
        "binary_sha256": identity["binary_sha256"],
        "repo_commit": identity["repo_commit"],
        "index_format": identity["index_format"],
        "harness_sha256": identity["harness_sha256"],
        "primary_generation": primary_label,
        "corpus_files": corpus["files"],
        "corpus_symbols": corpus["symbols"],
        "generations": [
            {
                "label": g["label"],
                "pin": g["pin"],
                "files": g["files"],
                "symbols": g["raw_sqlite"]["symbols"],
                "source_digest": g["source_digest"],
            }
            for g in generations
        ],
        "oracle_facts_digest": oracle_facts_digest(generations),
        "warmup_requests": measurement["warmup_requests"],
        "measured_warm_requests": measurement["measured_warm_requests"],
        "reopened_requests": measurement["reopened_requests"],
    }
    _require(bindings == expected_bindings, "scale_mismatch", "manifest bindings mismatch")
    _require(
        qm["digest_sha256"]
        == NAV.canonical_digest(
            {
                "schema_version": qm["schema_version"],
                "queries": manifest_queries,
                "bindings": bindings,
            }
        ),
        "manifest_digest_mismatch",
        "manifest digest mismatch",
    )
    for mq in manifest_queries:
        _require(
            isinstance(mq, dict)
            and set(mq.keys()) == {"query_id", "route", "variant", "category", "tags", "generation", "params"},
            "manifest_mismatch",
            "manifest query shape invalid",
        )
        _require(mq["route"] in REQUIRED_ROUTES, "manifest_mismatch", "unknown route")
        _require(mq["generation"] in gen_by_label, "manifest_mismatch", "unknown generation")
        _require(
            isinstance(mq["params"], dict)
            and set(mq["params"].keys()).issubset(ALLOWED_PARAM_KEYS),
            "manifest_mismatch",
            "manifest params invalid",
        )
        _require(
            mq["params"].get("snapshot_id") == gen_by_label[mq["generation"]]["pin"],
            "identity_mismatch",
            "query pin mismatch",
        )
    frozen_queries = _frozen_manifest_queries(
        fixture_kind, generations, raw_targets_by_label
    )
    _require(
        manifest_queries == frozen_queries,
        "manifest_mismatch",
        "report query manifest differs from frozen fixture query matrix",
    )
    manifest_by_id = {q["query_id"]: q for q in frozen_queries}
    _require(len(manifest_by_id) == len(frozen_queries), "query_duplicate", "duplicate manifest query id")

    results = report["queries"]
    _require(isinstance(results, list), "schema_error", "queries results invalid")
    results_by_id: dict[str, dict[str, Any]] = {}
    for res in results:
        _require(isinstance(res, dict), "schema_error", "query result not object")
        _exact_keys(
            res,
            {
                "query_id", "oracle", "raw_oracle", "capture", "requests",
                "summary", "recall",
            },
            "schema_error",
            "query result",
        )
        qid = res["query_id"]
        _require(isinstance(qid, str) and qid and qid not in results_by_id, "query_duplicate", "duplicate result query id")
        results_by_id[qid] = res
    _require(
        set(results_by_id.keys()) == set(manifest_by_id.keys()),
        "query_missing",
        "result query ids differ from manifest",
    )
    _require(
        [r["query_id"] for r in results] == [q["query_id"] for q in frozen_queries],
        "manifest_mismatch",
        "result order differs from frozen manifest",
    )
    raw_oracle_binding = {
        "generations": [
            {
                "label": g["label"],
                "pin": g["pin"],
                "files": g["files"],
                "source_digest": g["source_digest"],
                "raw_sqlite": g["raw_sqlite"],
                "raw_targets": g["raw_targets"],
            }
            for g in generations
        ],
        "oracle_facts_digest": oracle_facts_digest(generations),
        "queries": {r["query_id"]: r["raw_oracle"] for r in results},
    }
    _require(
        report["raw_oracle_digest"] == NAV.canonical_digest(raw_oracle_binding),
        "raw_oracle_mismatch",
        "raw_oracle_digest mismatch",
    )

    global_request_ids: set[str] = set()
    total_requests = 0
    computed_recalls: list[tuple[dict[str, Any], dict[str, Any]]] = []
    for mq in frozen_queries:
        qid = mq["query_id"]
        res = results_by_id[qid]
        route = mq["route"]
        params = mq["params"]
        label = mq["generation"]
        pin = gen_by_label[label]["pin"]
        source_text = source_lookups[label]
        raw_oracle = res["raw_oracle"]
        _require(isinstance(raw_oracle, dict), "raw_oracle_mismatch", "raw_oracle invalid")
        if route == ROUTE_SYMBOLS:
            raw_oracle_keys = {
                "route", "name", "role", "limit", "offset", "total_rows", "rows",
            }
        elif route == ROUTE_PREFIX:
            raw_oracle_keys = {
                "route", "prefix", "limit", "total_symbols", "match_count",
                "ordered_matches",
            }
        elif route == ROUTE_SUBSTRING:
            raw_oracle_keys = {
                "route", "substring", "limit", "total_symbols", "total_matches",
                "matches_within_scan_budget", "first_match_ordinal",
                "k_plus_1_match_ordinal", "top_matches", "scan_budget",
            }
        elif route == ROUTE_QUALIFIED:
            raw_oracle_keys = {
                "route", "container", "name", "limit", "total_symbols",
                "same_name_total_rows", "exact_matches_total",
                "unqualified_container_rows_total", "ordered_exact_matches",
                "unqualified_row_ordinals", "oracle_top_k_matches", "scan_budget",
            }
        else:
            _require(
                isinstance(raw_oracle.get("known"), bool),
                "raw_oracle_mismatch",
                "location known flag invalid",
            )
            raw_oracle_keys = {
                "route", "symbol_id", "known", "total_symbols",
                "candidates", "candidate_total",
            }
            if raw_oracle["known"]:
                raw_oracle_keys.add("identity")
        _exact_keys(
            raw_oracle,
            raw_oracle_keys,
            "raw_oracle_mismatch",
            f"raw_oracle[{qid}]",
        )
        _require(
            raw_oracle["route"] == route,
            "raw_oracle_mismatch",
            f"raw_oracle route mismatch {qid}",
        )
        expected_raw_oracle = build_raw_facts_for_query(
            route, params, facts_raw_by_label[label]
        )
        _require(
            raw_oracle == expected_raw_oracle,
            "raw_oracle_mismatch",
            f"stored raw_oracle differs from frozen full symbol facts for {qid}",
        )
        if "total_symbols" in raw_oracle:
            _require(
                raw_oracle["total_symbols"]
                == gen_by_label[label]["raw_sqlite"]["symbols"],
                "raw_oracle_mismatch",
                f"raw_oracle total_symbols differs from generation symbols for {qid}",
            )
        try:
            expected = derive_expected(route, params, expected_raw_oracle, pin, source_text)
        except VerificationError:
            raise
        except Exception as exc:
            raise VerificationError("raw_oracle_mismatch", f"derive failed for {qid}: {exc}") from exc
        expected_public = oracle_public_fields(route, expected)
        stored_oracle = res["oracle"]
        _exact_keys(
            stored_oracle,
            {
                "expected_status", "expected_code", "expected_payload_sha256",
                "expected_outcome", "expected_result_count", "expected_partial",
                "expected_empty", "expected_complete", "expected_truncated",
                "candidate_count", "work_availability", "oracle_work",
            },
            "oracle_mismatch",
            f"oracle[{qid}]",
        )
        _require(
            stored_oracle == expected_public,
            "oracle_mismatch",
            f"stored oracle differs from independent raw-fact derivation for {qid}",
        )
        capture = res["capture"]
        _exact_keys(
            capture,
            {"request_id", "status", "payload"},
            "schema_error",
            f"capture[{qid}]",
        )
        expected_status = expected["status"]
        _require(capture["status"] == expected_status, "status_mismatch", f"capture status mismatch {qid}")
        if expected_status == 200:
            actual_payload = capture["payload"]
            _require(isinstance(actual_payload, dict), "payload_mismatch", f"capture payload invalid {qid}")
            normalized_actual = copy.deepcopy(actual_payload)
            if route == ROUTE_QUALIFIED:
                _require(
                    isinstance(normalized_actual.get("work"), dict)
                    and isinstance(normalized_actual["work"].get("sqlite_vm_steps"), int)
                    and not isinstance(normalized_actual["work"]["sqlite_vm_steps"], bool)
                    and 0 <= normalized_actual["work"]["sqlite_vm_steps"] <= 2147483647,
                    "work_mismatch",
                    f"qualified sqlite_vm_steps invalid {qid}",
                )
                normalized_actual["work"]["sqlite_vm_steps"] = 0
            _require(
                normalized_actual == expected["payload"],
                "payload_mismatch",
                f"captured payload differs from independent expected for {qid}",
            )
            capture_digest = NAV.canonical_digest(actual_payload)
            _require(
                NAV.canonical_digest(expected["payload"]) == expected_public["expected_payload_sha256"],
                "oracle_mismatch",
                f"expected payload digest mismatch {qid}",
            )
        else:
            payload = capture["payload"]
            _exact_keys(payload, {"error", "code", "retryable"}, "payload_mismatch", f"error payload[{qid}]")
            _require(
                payload["code"] == expected.get("error_code")
                and payload["retryable"] is False
                and isinstance(payload["error"], str)
                and payload["error"],
                "payload_mismatch",
                f"error payload mismatch {qid}",
            )
            actual_payload = payload
            capture_digest = NAV.canonical_digest(payload)
        expected_metrics = _metrics_from_payload(route, expected_status, expected.get("payload"))
        if expected_status != 200:
            expected_metrics["error_code"] = expected.get("error_code")
        expected_work = expected_metrics["work"]
        capture_actual_payload = capture["payload"] if expected_status == 200 else None
        recall_expected = compute_recall(
            route,
            raw_oracle,
            expected.get("payload"),
            capture_actual_payload,
            expected_metrics,
            expected["candidate_count"],
        )
        _require(
            isinstance(res["recall"], dict) and res["recall"] == recall_expected,
            "recall_mismatch",
            f"recall mismatch for {qid}",
        )
        computed_recalls.append((mq, recall_expected))
        requests = res["requests"]
        _require(isinstance(requests, list), "schema_error", "requests invalid")
        phases = {"warmup": [], "warm": [], "reopened": []}
        request_by_id: dict[str, dict[str, Any]] = {}
        seen_seq: set[tuple[str, int]] = set()
        for req in requests:
            _require(isinstance(req, dict), "schema_error", "request not object")
            _exact_keys(
                req,
                {
                    "request_id", "phase", "seq", "status", "outcome",
                    "error_code", "latency_ms", "body_bytes", "response_sha256",
                    "result_count", "partial", "empty", "complete", "truncated",
                    "work",
                },
                "schema_error",
                f"request[{qid}]",
            )
            rid = req["request_id"]
            _require(
                isinstance(rid, str) and rid and rid not in request_by_id and rid not in global_request_ids,
                "request_duplicate",
                f"duplicate request id {rid!r}",
            )
            request_by_id[rid] = req
            global_request_ids.add(rid)
            phase = req["phase"]
            _require(phase in phases, "outcome_mismatch", f"invalid phase {phase!r}")
            seq = req["seq"]
            _require(
                isinstance(seq, int) and seq >= 0 and (phase, seq) not in seen_seq,
                "request_duplicate",
                f"invalid/duplicate seq {seq!r}",
            )
            seen_seq.add((phase, seq))
            phases[phase].append(req)
            _require(
                isinstance(req["status"], int) and req["status"] == expected_status,
                "status_mismatch",
                f"request status mismatch {qid}/{rid}",
            )
            _require(
                req["response_sha256"] == capture_digest,
                "payload_mismatch",
                f"request response digest mismatch {qid}/{rid}",
            )
            _require(
                isinstance(req["latency_ms"], (int, float))
                and not isinstance(req["latency_ms"], bool)
                and math.isfinite(req["latency_ms"])
                and req["latency_ms"] >= 0,
                "event_invalid",
                f"invalid latency {qid}/{rid}",
            )
            _require(
                isinstance(req["body_bytes"], int)
                and not isinstance(req["body_bytes"], bool)
                and req["body_bytes"] >= 0,
                "event_invalid",
                f"invalid body_bytes {qid}/{rid}",
            )
            _require(
                req["body_bytes"] > 0,
                "event_invalid",
                f"accepted HTTP JSON response body_bytes must be > 0 {qid}/{rid}",
            )
            _require(
                req["latency_ms"] <= timeout_ms,
                "event_invalid",
                f"accepted latency exceeds real http_timeout_s deadline {qid}/{rid}",
            )
            for field in (
                "outcome", "error_code", "result_count", "partial", "empty",
                "complete", "truncated",
            ):
                _require(
                    req[field] == expected_metrics[field],
                    "outcome_mismatch" if field in ("outcome", "partial", "empty", "complete", "truncated")
                    else "payload_mismatch",
                    f"request {field} mismatch {qid}/{rid}",
                )
            if route == ROUTE_QUALIFIED and expected_status == 200:
                work = req["work"]
                _require(
                    isinstance(work, dict)
                    and set(work.keys()) == {
                        "algorithm", "scan_budget", "scanned_rows", "matches_seen",
                        "unqualified_container_rows", "entries_returned",
                        "cursor_probes", "sqlite_vm_steps",
                    }
                    and isinstance(work["sqlite_vm_steps"], int)
                    and not isinstance(work["sqlite_vm_steps"], bool)
                    and 0 <= work["sqlite_vm_steps"] <= 2147483647,
                    "work_mismatch",
                    f"qualified work shape invalid {qid}/{rid}",
                )
                non_vm = {k: v for k, v in work.items() if k != "sqlite_vm_steps"}
                _require(
                    non_vm == expected["oracle_work"],
                    "work_mismatch",
                    f"qualified work counters mismatch {qid}/{rid}",
                )
                _require(
                    work["sqlite_vm_steps"] == actual_payload["work"]["sqlite_vm_steps"],
                    "work_mismatch",
                    f"qualified per-request VM steps differ from capture {qid}/{rid}",
                )
            else:
                _require(req["work"] is None, "work_mismatch", f"unavailable route fabricated work {qid}")
        expected_counts = {
            "warmup": measurement["warmup_requests"],
            "warm": measurement["measured_warm_requests"],
            "reopened": measurement["reopened_requests"],
        }
        for phase, want_n in expected_counts.items():
            got = phases[phase]
            _require(len(got) == want_n, "request_count_mismatch", f"{qid}/{phase} count mismatch")
            _require(
                sorted(r["seq"] for r in got) == list(range(want_n)),
                "request_missing",
                f"{qid}/{phase} sequence missing/duplicate",
            )
        _require(
            len(phases["warm"]) >= MIN_WARM_SAMPLES,
            "measurement_invalid",
            f"{qid} fewer than 20 warm samples",
        )
        _require(capture["request_id"] in request_by_id, "request_missing", "capture request missing")
        _require(
            request_by_id[capture["request_id"]]["phase"] == "warm",
            "measurement_invalid",
            "capture request not warm phase",
        )
        summary = res["summary"]
        _exact_keys(summary, {"warmup", "warm", "reopened"}, "summary_mismatch", f"summary[{qid}]")
        for phase in ("warmup", "warm", "reopened"):
            _verify_summary_phase(phases[phase], summary[phase], f"summary[{qid}].{phase}")
        total_requests += len(requests)

    # Recall summary independent recomputation
    def _aggregate_recalls(items: list[tuple[dict[str, Any], dict[str, Any]]]) -> dict[str, Any]:
        top_num = sum(x[1]["returned_in_oracle_top_k"] for x in items)
        top_den = sum(x[1]["oracle_top_k_count"] for x in items)
        bud_num = sum(x[1]["returned_in_budget_expected"] for x in items)
        bud_den = sum(x[1]["in_budget_expected_count"] for x in items)
        return {
            "query_count": len(items),
            "queries_with_positive_denominator": sum(1 for x in items if x[1]["oracle_top_k_count"] > 0),
            "top_k_numerator": top_num,
            "top_k_denominator": top_den,
            "top_k_rate": (top_num / top_den) if top_den else None,
            "in_budget_numerator": bud_num,
            "in_budget_denominator": bud_den,
            "in_budget_rate": (bud_num / bud_den) if bud_den else None,
            "partial_empty_with_oracle_matches_count": sum(
                1 for x in items if x[1]["partial_empty_with_oracle_matches"]
            ),
            "budget_exhausted_count": sum(1 for x in items if x[1]["outcome"] == "budget_exhausted"),
            "missing_qualification_metadata_count": sum(
                1 for x in items if x[1]["outcome"] == "missing_qualification_metadata"
            ),
        }

    expected_recall_summary = {
        "overall": _aggregate_recalls(computed_recalls),
        "routes": [
            {
                "route": route,
                **_aggregate_recalls([x for x in computed_recalls if x[0]["route"] == route]),
            }
            for route in REQUIRED_ROUTES
        ],
        "categories": [
            {
                "category": cat,
                **_aggregate_recalls([x for x in computed_recalls if x[0]["category"] == cat]),
            }
            for cat in sorted({x[0]["category"] for x in computed_recalls})
        ],
    }
    _require(
        report["recall_summary"] == expected_recall_summary,
        "recall_mismatch",
        "recall_summary differs from independent recomputation",
    )

    # Controls canonical binding
    controls = report["controls"]
    _require(isinstance(controls, list) and controls, "control_mismatch", "controls missing")
    control_by_id: dict[str, dict[str, Any]] = {}
    for ctrl in controls:
        _require(isinstance(ctrl, dict), "control_mismatch", "control invalid")
        _exact_keys(
            ctrl,
            {
                "control_id", "generation", "route", "params",
                "expected_status", "expected_code", "observed",
            },
            "control_mismatch",
            "control",
        )
        cid = ctrl["control_id"]
        _require(
            isinstance(cid, str) and cid and cid not in control_by_id,
            "control_mismatch",
            "duplicate control id",
        )
        control_by_id[cid] = ctrl
        _exact_keys(
            ctrl["observed"],
            {
                "status", "code", "response_sha256", "body_bytes",
                "latency_ms", "payload",
            },
            "control_mismatch",
            f"control[{cid}].observed",
        )
        obs = ctrl["observed"]
        _require(
            obs["status"] == ctrl["expected_status"]
            and obs["code"] == ctrl["expected_code"],
            "control_mismatch",
            f"control {cid} observed status/code mismatch",
        )
        _require(
            isinstance(obs["payload"], dict),
            "control_mismatch",
            f"control {cid} observed payload invalid",
        )
        _exact_keys(
            obs["payload"],
            {"error", "code", "retryable"},
            "control_mismatch",
            f"control[{cid}].observed.payload",
        )
        _require(
            obs["payload"]["code"] == ctrl["expected_code"]
            and obs["payload"]["retryable"] is False
            and isinstance(obs["payload"]["error"], str)
            and obs["payload"]["error"],
            "control_mismatch",
            f"control {cid} observed error payload mismatch",
        )
        _require(
            isinstance(obs["response_sha256"], str)
            and re.fullmatch(r"[0-9a-f]{64}", obs["response_sha256"]) is not None
            and obs["response_sha256"] == NAV.canonical_digest(obs["payload"])
            and isinstance(obs["body_bytes"], int)
            and not isinstance(obs["body_bytes"], bool)
            and obs["body_bytes"] > 0,
            "control_mismatch",
            f"control {cid} observed digest/body invalid",
        )
        _require(
            isinstance(obs["latency_ms"], (int, float))
            and not isinstance(obs["latency_ms"], bool)
            and math.isfinite(obs["latency_ms"])
            and 0 <= obs["latency_ms"] <= timeout_ms,
            "control_mismatch",
            f"control {cid} observed latency invalid",
        )
    expected_controls = _expected_control_specs(
        fixture_kind,
        frozen_queries,
        gen_by_label,
        raw_targets_by_label,
        primary_label,
    )
    _require(
        set(control_by_id.keys()) == set(expected_controls.keys()),
        "control_mismatch",
        f"control id set mismatch missing={sorted(set(expected_controls)-set(control_by_id))} "
        f"extra={sorted(set(control_by_id)-set(expected_controls))}",
    )
    for cid, expected_ctrl in expected_controls.items():
        ctrl = control_by_id[cid]
        _require(
            ctrl["generation"] == expected_ctrl["generation"]
            and ctrl["route"] == expected_ctrl["route"]
            and ctrl["params"] == expected_ctrl["params"]
            and ctrl["expected_status"] == expected_ctrl["expected_status"]
            and ctrl["expected_code"] == expected_ctrl["expected_code"],
            "control_mismatch",
            f"control {cid} canonical route/params/generation mismatch",
        )

    limitations = report["limitations"]
    _require(
        isinstance(limitations, list) and limitations
        and all(isinstance(x, str) and x for x in limitations),
        "limitations_invalid",
        "limitations invalid",
    )
    redaction = report["redaction"]
    _require(
        redaction == {
            "allowlist_version": 1,
            "allowlist_ok": True,
            "forbidden_hits": [],
            "absolute_path_scan_ok": True,
            "self_check": "passed",
        },
        "allowlist_violation",
        "redaction fields mismatch",
    )
    return {
        "ok": True,
        "schema_version": SCHEMA_VERSION,
        "fixture": KIND_NAMES[fixture_kind],
        "generations": len(generations),
        "queries_checked": len(frozen_queries),
        "requests_checked": total_requests,
        "controls_checked": len(controls),
    }


# ---------------------------------------------------------------------------
# Harness run path
# ---------------------------------------------------------------------------


def _event_metrics(route: str, status: int, payload: Any) -> dict[str, Any]:
    metrics = _metrics_from_payload(route, status, payload)
    if metrics["outcome"] == "error":
        metrics["error_code"] = payload.get("code") if isinstance(payload, dict) else None
    return metrics


def _limit_value(route: str, params: dict[str, Any]) -> int:
    raw = params.get("limit")
    default = 50 if route == ROUTE_SYMBOLS else 20
    if raw is None:
        value = default
    else:
        value = int(raw)
    if route == ROUTE_SYMBOLS:
        return max(1, min(500, value))
    return value


def _make_recall_summary(items: list[tuple[dict[str, Any], dict[str, Any]]]) -> dict[str, Any]:
    def agg(part):
        top_num = sum(x[1]["returned_in_oracle_top_k"] for x in part)
        top_den = sum(x[1]["oracle_top_k_count"] for x in part)
        bud_num = sum(x[1]["returned_in_budget_expected"] for x in part)
        bud_den = sum(x[1]["in_budget_expected_count"] for x in part)
        return {
            "query_count": len(part),
            "queries_with_positive_denominator": sum(1 for x in part if x[1]["oracle_top_k_count"] > 0),
            "top_k_numerator": top_num,
            "top_k_denominator": top_den,
            "top_k_rate": (top_num / top_den) if top_den else None,
            "in_budget_numerator": bud_num,
            "in_budget_denominator": bud_den,
            "in_budget_rate": (bud_num / bud_den) if bud_den else None,
            "partial_empty_with_oracle_matches_count": sum(
                1 for x in part if x[1]["partial_empty_with_oracle_matches"]
            ),
            "budget_exhausted_count": sum(1 for x in part if x[1]["outcome"] == "budget_exhausted"),
            "missing_qualification_metadata_count": sum(
                1 for x in part if x[1]["outcome"] == "missing_qualification_metadata"
            ),
        }
    return {
        "overall": agg(items),
        "routes": [
            {"route": route, **agg([x for x in items if x[0]["route"] == route])}
            for route in REQUIRED_ROUTES
        ],
        "categories": [
            {"category": cat, **agg([x for x in items if x[0]["category"] == cat])}
            for cat in sorted({x[0]["category"] for x in items})
        ],
    }


def run_command(args: argparse.Namespace) -> int:
    repo_root = REPO_ROOT
    out_input = Path(args.out)
    out = NAV.ensure_outside_repo(out_input, repo_root)
    harness_sha256 = NAV.sha256_file(SCRIPT_PATH)
    out_prepared = False
    requested_symbols = args.symbols
    if args.fixture == "synthetic":
        if requested_symbols is None:
            requested_symbols = 10_000
        if requested_symbols < MIN_SYNTHETIC_SYMBOLS:
            fail(
                "invalid_symbols",
                f"--symbols must be >= {MIN_SYNTHETIC_SYMBOLS} for synthetic",
            )
        try:
            layout = synthetic_layout(requested_symbols)
        except ValueError as exc:
            fail("invalid_symbols", str(exc))
        files = layout["files"]
    else:
        if requested_symbols is not None:
            fail("invalid_symbols", "--symbols applies only to the synthetic fixture")
        files = len(smoke_files("A")) if args.fixture == "smoke" else len(LINUX_SLICE_FILES)
        layout = None
    if args.fixture == "synthetic" and requested_symbols >= 1_000_000:
        preflight = symbol_resource_preflight(requested_symbols, out, bool(args.allow_1m))
        if not args.allow_1m or not preflight["resource_estimate_ok"]:
            out = prepare_output_directory(
                out_input, repo_root, harness_sha256, force=bool(args.force)
            )
            out_prepared = True
            write_json_atomic(out / "preflight.json", preflight)
            if not args.allow_1m:
                print(json.dumps(preflight, ensure_ascii=False, indent=2))
                print(
                    "1M symbol benchmark requires --allow-1m (opt-in) after resource preflight; "
                    "no 1M measurements were produced",
                    file=sys.stderr,
                )
                return 2
            print(json.dumps(preflight, ensure_ascii=False, indent=2))
            print("resource preflight blocked 1M symbol run", file=sys.stderr)
            return 1
    binary = str(Path(args.binary).resolve())
    if not Path(binary).is_file():
        fail("binary_missing", f"binary not found: {args.binary}")
    if args.samples < MIN_WARM_SAMPLES:
        fail("invalid_samples", f"--samples must be >= {MIN_WARM_SAMPLES}")
    if args.warmup < 1 or args.reopened < 1:
        fail("invalid_measurement", "--warmup and --reopened must be >= 1")
    if not out_prepared:
        out = prepare_output_directory(
            out_input, repo_root, harness_sha256, force=bool(args.force)
        )
    if args.fixture == "synthetic" and requested_symbols >= 1_000_000:
        write_json_atomic(
            out / "preflight.json",
            symbol_resource_preflight(requested_symbols, out, True),
        )
    scratch = out / "scratch"
    scratch.mkdir()
    time_bin = (
        "/usr/bin/time"
        if os.name != "nt" and Path("/usr/bin/time").exists()
        else None
    )
    info = NAV.tool_info(binary)
    identity = {
        **info,
        "harness_sha256": harness_sha256,
        "build_fingerprint_sha256": "",
    }
    identity_body = {k: v for k, v in identity.items() if k != "build_fingerprint_sha256"}
    identity["build_fingerprint_sha256"] = NAV.canonical_digest(identity_body)
    env_public = NAV.environment(out)
    measurement_public = {
        "warmup_requests": args.warmup,
        "measured_warm_requests": args.samples,
        "reopened_requests": args.reopened,
        "reopened_sequential_pass": True,
        "http_timeout_s": args.http_timeout,
        "latency_unit": "ms",
        "percentile_method": "nearest_rank",
        "warm_reopened_separated": True,
    }

    # Prepare corpus sources.
    entries_by_label: dict[str, list[dict[str, Any]]] = {}
    source_dirs: dict[str, Path] = {}
    source_lookups: dict[str, Any] = {}
    corpus_public: dict[str, Any] = {
        "fixture_id": args.fixture,
        "kind": "",
        "primary_generation": "serving",
        "generations": [],
    }
    if args.fixture == "synthetic":
        assert layout is not None
        corpus_public["kind"] = KIND_SYNTHETIC
        corpus_public["generator"] = {
            "name": HARNESS_NAME,
            "version": SYNTHETIC_GENERATOR_VERSION,
            "seed": args.seed,
            "target_symbols": requested_symbols,
            "files_requested": layout["files"],
            "special_files": layout["special_files"],
            "special_symbols": layout["special_symbols"],
            "bulk_files": layout["bulk_files"],
            "bulk_symbols_per_file": layout["bulk_symbols_per_file"],
            "fill_symbols": layout["fill_symbols"],
        }
        corpus_public["upstream"] = None
        corpus_dir = scratch / "corpus"
        for index in range(layout["files"]):
            entry = synthetic_entry_at(index, requested_symbols, args.seed)
            p = corpus_dir / entry["path"]
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(entry["text"].encode("utf-8"))
            os.utime(p, ns=(entry["mtime"] * 1_000_000, entry["mtime"] * 1_000_000))
        source_dirs["serving"] = corpus_dir
        source_lookups["serving"] = _source_text_synthetic_factory(requested_symbols, args.seed)
        digest = synthetic_source_digest(requested_symbols, args.seed)
        corpus_public["files"] = layout["files"]
        corpus_public["paths_sha256"] = digest
        corpus_public["source_digest"] = digest
        corpus_public["generations"] = [{
            "label": "serving",
            "files": layout["files"],
            "pin": "",
            "source_digest": digest,
        }]
        entries_by_label["serving"] = []  # lazy
    elif args.fixture == "linux":
        corpus_public["kind"] = KIND_LINUX
        if not args.linux_slice_dir:
            fail("linux_slice_missing", "--fixture linux requires --linux-slice-dir")
        slice_dir = Path(args.linux_slice_dir).resolve()
        if not slice_dir.is_dir():
            fail("linux_slice_missing", "linux slice directory not found")
        file_texts = {}
        for want in LINUX_SLICE_FILES:
            p = slice_dir / want["path"]
            if not p.is_file():
                fail("linux_slice_invalid", f"missing slice file {want['path']}")
            data = p.read_bytes()
            if len(data) != want["bytes"] or hashlib.sha256(data).hexdigest() != want["sha256"]:
                fail("linux_slice_invalid", f"slice hash mismatch {want['path']}")
            file_texts[want["path"]] = data.decode("utf-8")
        repo_dir = scratch / "git-repo"
        base_mtime = 1_700_400_000_000
        mtime_by_path = {
            p: base_mtime + i * 1000
            for i, p in enumerate(sorted(file_texts, key=lambda x: x.encode("utf-8")))
        }
        commits, tree_blobs = NAV.create_git_fixture(
            repo_dir,
            [{
                "label": "serving",
                "files": file_texts,
                "date": "2026-01-04T00:00:00 +0000",
                "message": "public linux v6.12 sched 7-file symbol slice",
            }],
        )
        records = tree_blobs["serving"]
        _require_harness = len(records) == len(LINUX_SLICE_FILES)
        if not _require_harness:
            fail("git_tree_mismatch", "linux git tree count mismatch")
        entries = []
        for rec in records:
            want = next((f for f in LINUX_SLICE_FILES if f["path"] == rec["path"]), None)
            if want is None:
                fail("git_tree_mismatch", "linux unexpected git path")
            if hashlib.sha1(
                f"blob {len(rec['bytes'])}\x00".encode("ascii") + rec["bytes"]
            ).hexdigest() != want["git_blob_sha1"]:
                fail("git_blob_mismatch", f"linux blob sha mismatch {want['path']}")
            entries.append({
                "path": rec["path"],
                "lang": want["lang"],
                "size": len(rec["bytes"]),
                "mtime": mtime_by_path[rec["path"]],
                "sha256": hashlib.sha256(rec["bytes"]).hexdigest(),
                "text": rec["bytes"].decode("utf-8"),
            })
        entries.sort(key=lambda e: e["path"].encode("utf-8"))
        entries_by_label["serving"] = entries
        src = scratch / "src-serving"
        NAV.materialize_git_tree(repo_dir, commits["serving"], src, mtime_by_path)
        source_dirs["serving"] = src
        mapping = {e["path"]: e["text"] for e in entries}
        source_lookups["serving"] = lambda p: mapping[p]
        h = hashlib.sha256()
        for path in sorted(mapping, key=lambda p: p.encode("utf-8")):
            h.update(path.encode("utf-8"))
            h.update(b"\0")
            h.update(hashlib.sha256(mapping[path].encode("utf-8")).hexdigest().encode("ascii"))
            h.update(b"\n")
        digest = h.hexdigest()
        corpus_public["files"] = len(entries)
        corpus_public["paths_sha256"] = digest
        corpus_public["source_digest"] = digest
        corpus_public["upstream"] = {
            "repository": NAV.LINUX_SLICE_REPOSITORY,
            "tag": NAV.LINUX_SLICE_TAG,
            "commit": NAV.LINUX_SLICE_COMMIT,
            "source_template": NAV.LINUX_SLICE_SOURCE_TEMPLATE,
            "file_count": len(LINUX_SLICE_FILES),
            "total_bytes": NAV.LINUX_SLICE_TOTAL_BYTES,
            "files": [
                {
                    "path": f["path"],
                    "bytes": f["bytes"],
                    "sha256": f["sha256"],
                    "git_blob_sha1": f["git_blob_sha1"],
                }
                for f in LINUX_SLICE_FILES
            ],
        }
        corpus_public["generations"] = [{
            "label": "serving",
            "files": len(entries),
            "pin": "",
            "source_digest": digest,
            "commit": commits["serving"],
            "entries": entries,
        }]
    elif args.fixture == "smoke":
        corpus_public["kind"] = KIND_SMOKE
        corpus_public["primary_generation"] = "A"
        corpus_public["generator"] = None
        corpus_public["upstream"] = None
        files_by_label = {"A": smoke_files("A"), "B": smoke_files("B")}
        repo_dir = scratch / "git-repo"
        commits, tree_blobs = NAV.create_git_fixture(
            repo_dir,
            [
                {
                    "label": "A",
                    "files": files_by_label["A"],
                    "date": "2026-01-01T00:00:00 +0000",
                    "message": "symbol smoke fixture A",
                },
                {
                    "label": "B",
                    "files": files_by_label["B"],
                    "date": "2026-01-02T00:00:00 +0000",
                    "message": "symbol smoke fixture B rename/moved location",
                },
            ],
        )
        corpus_public["files"] = len(files_by_label["A"])
        corpus_public["paths_sha256"] = smoke_source_digest("A")
        corpus_public["source_digest"] = smoke_source_digest("A")
        for label in ("A", "B"):
            files_gen = files_by_label[label]
            mtimes = smoke_mtimes(label, list(files_gen))
            records = tree_blobs[label]
            if sorted(r["path"] for r in records) != sorted(files_gen):
                fail("git_tree_mismatch", f"smoke tree mismatch {label}")
            entries = []
            for rec in records:
                path = rec["path"]
                text = files_gen[path]
                if rec["bytes"] != text.encode("utf-8"):
                    fail("git_blob_mismatch", f"smoke blob mismatch {label}:{path}")
                data = rec["bytes"]
                entries.append({
                    "path": path,
                    "lang": synthetic_lang_for_path(path),
                    "size": len(data),
                    "mtime": mtimes[path],
                    "sha256": hashlib.sha256(data).hexdigest(),
                    "text": text,
                })
            entries.sort(key=lambda e: e["path"].encode("utf-8"))
            entries_by_label[label] = entries
            src = scratch / f"src-{label.lower()}"
            NAV.materialize_git_tree(repo_dir, commits[label], src, mtimes)
            source_dirs[label] = src
            mapping = {e["path"]: e["text"] for e in entries}
            source_lookups[label] = lambda p, m=mapping: m[p]
            corpus_public["generations"].append({
                "label": label,
                "files": len(entries),
                "pin": "",
                "source_digest": smoke_source_digest(label),
                "commit": commits[label],
                "entries": entries,
            })
    else:
        fail("fixture_invalid", f"unknown fixture {args.fixture}")

    # Build indexes and raw SQLite facts.
    indexes_public: list[dict[str, Any]] = []
    builds_public: list[dict[str, Any]] = []
    raw_by_label: dict[str, RawIndex] = {}
    pins: dict[str, str] = {}
    for gen in corpus_public["generations"]:
        label = gen["label"]
        index_dir = scratch / f"index-{label.lower()}"
        expected_files = gen["files"]
        pin, idx_pub, build_pub, raw = build_and_inspect_symbol_index(
            binary,
            source_dirs[label],
            index_dir,
            expected_files=expected_files,
            expected_symbols=(
                requested_symbols if args.fixture == "synthetic" else None
            ),
            threads=args.threads,
            timeout=args.command_timeout,
            time_bin=time_bin,
        )
        pins[label] = pin
        raw_by_label[label] = raw
        gen["pin"] = pin
        idx_pub["generation"] = label
        build_pub["generation"] = label
        indexes_public.append(idx_pub)
        builds_public.append(build_pub)
        gen["raw_sqlite"] = raw_sqlite_public(raw)
        gen["oracle_facts"] = raw_facts_public(raw)
        selectors = target_selectors_for_fixture(
            KIND_SYNTHETIC if args.fixture == "synthetic" else (
                KIND_LINUX if args.fixture == "linux" else KIND_SMOKE
            ),
            label,
        )
        targets = []
        for key in sorted(selectors, key=lambda k: k.encode("utf-8")):
            selector = selectors[key]
            if args.fixture == "smoke" and key == "rename_target":
                selector = {"name": "renamed_alpha", "container": None}
            target = raw.resolve_target(selector)
            target["target_key"] = key
            targets.append(target)
        gen["raw_targets"] = targets
    fixture_kind = corpus_public["kind"]
    primary_label = corpus_public["primary_generation"]
    corpus_public["symbols"] = len(raw_by_label[primary_label].symbols)
    if args.fixture == "synthetic" and corpus_public["symbols"] != requested_symbols:
        fail(
            "scale_mismatch",
            f"actual indexed symbols {corpus_public['symbols']} != target {requested_symbols}",
        )
    raw_targets_by_label = {
        g["label"]: raw_targets_to_map(g["raw_targets"])
        for g in corpus_public["generations"]
    }

    # Snapshot index fingerprint to verify read-only requests.
    def index_fingerprint(index_dir: Path) -> dict[str, Any]:
        current = (index_dir / "CURRENT").read_bytes()
        pin = current.decode().strip()
        gen_dir = index_dir / "generations" / pin
        entries = []
        for p in sorted([x for x in gen_dir.rglob("*") if x.is_file()]):
            if p.name.endswith("-shm"):
                continue
            entries.append({
                "path": str(p.relative_to(gen_dir)),
                "size": p.stat().st_size,
                "sha256": NAV.sha256_file(p),
            })
        return {"current_sha256": NAV.sha256_bytes(current), "files": entries}

    index_fp_before = {
        label: index_fingerprint(scratch / f"index-{label.lower()}")
        for label in pins
    }

    # Build frozen manifest + raw oracle facts + expected derivations.
    manifest_queries: list[dict[str, Any]] = []
    result_items: list[dict[str, Any]] = []
    expected_by_qid: dict[str, dict[str, Any]] = {}
    manifest_by_qid: dict[str, dict[str, Any]] = {}
    for gen in corpus_public["generations"]:
        label = gen["label"]
        pin = gen["pin"]
        raw = raw_by_label[label]
        source_lookup = source_lookups[label]
        specs = expand_manifest_and_specs(
            fixture_kind, label, pin, raw_targets_by_label
        )
        for mq in specs:
            qid = mq["query_id"]
            route = mq["route"]
            params = mq["params"]
            if route == ROUTE_SYMBOLS:
                raw_oracle = build_raw_legacy_facts(raw, params)
            elif route == ROUTE_PREFIX:
                raw_oracle = build_raw_prefix_facts(raw, params)
            elif route == ROUTE_SUBSTRING:
                raw_oracle = build_raw_substring_facts(raw, params)
            elif route == ROUTE_QUALIFIED:
                raw_oracle = build_raw_qualified_facts(raw, params)
            elif route == ROUTE_LOCATION:
                raw_oracle = build_raw_location_facts(raw, params)
            else:
                raise AssertionError(route)
            expected = derive_expected(route, params, raw_oracle, pin, source_lookup)
            manifest_queries.append(mq)
            manifest_by_qid[qid] = mq
            expected_by_qid[qid] = expected
            result_items.append({
                "query_id": qid,
                "oracle": oracle_public_fields(route, expected),
                "raw_oracle": raw_oracle,
                "capture": None,
                "requests": [],
                "summary": {"warmup": {}, "warm": {}, "reopened": {}},
                "recall": {},
            })
    result_by_qid = {r["query_id"]: r for r in result_items}

    # Start enabled servers for each generation.
    def start_enabled(label: str, log_name: str):
        return start_symbol_server(
            binary,
            scratch / f"index-{label.lower()}",
            source_dirs[label],
            pins[label],
            enable_substring=True,
            enable_qualified=True,
            timeout=args.server_timeout,
            log_path=scratch / log_name,
        )

    servers_state: dict[str, dict[str, Any]] = {}
    for label in pins:
        proc, port, _health, start_wall = start_enabled(
            label, f"serve-{label.lower()}-warm.log"
        )
        sampler = NAV.ResourceSampler(proc.pid)
        sampler.start()
        servers_state[label] = {
            "proc": proc,
            "port": port,
            "sampler": sampler,
            "start_wall_s": round(start_wall, 4),
        }

    request_counter = 0

    def next_request_id() -> str:
        nonlocal request_counter
        request_counter += 1
        return f"req-{request_counter:06d}"

    def execute(port: int, route: str, params: dict[str, Any]) -> dict[str, Any]:
        return NAV.http_json_request(port, route, params, timeout=args.http_timeout)

    def verify_actual(qid: str, actual: dict[str, Any]) -> tuple[bool, str | None]:
        route = manifest_by_qid[qid]["route"]
        expected = expected_by_qid[qid]
        if actual["error_class"] != "none":
            return False, f"transport error {actual['error_class']} for {qid}"
        if actual["status"] != expected["status"]:
            return False, f"status mismatch {qid}: {actual['status']} != {expected['status']}"
        if expected["status"] == 200:
            payload = actual["payload"]
            if not isinstance(payload, dict):
                return False, f"invalid JSON payload for {qid}"
            normalized = copy.deepcopy(payload)
            if route == ROUTE_QUALIFIED:
                work = normalized.get("work")
                if not isinstance(work, dict):
                    return False, f"missing qualified work for {qid}"
                if not isinstance(work.get("sqlite_vm_steps"), int) or isinstance(work.get("sqlite_vm_steps"), bool):
                    return False, f"invalid sqlite_vm_steps for {qid}"
                work["sqlite_vm_steps"] = 0
            if normalized != expected["payload"]:
                return False, f"payload mismatch for {qid}"
        else:
            payload = actual["payload"]
            if not isinstance(payload, dict) or payload.get("code") != expected.get("error_code"):
                return False, f"error payload mismatch for {qid}"
        return True, None

    def make_event(qid: str, phase: str, seq: int, actual: dict[str, Any]) -> dict[str, Any]:
        route = manifest_by_qid[qid]["route"]
        payload = actual["payload"] if actual["error_class"] == "none" else None
        metrics = _event_metrics(route, actual["status"], payload)
        normalized_for_digest = payload
        digest = NAV.canonical_digest(
            normalized_for_digest if normalized_for_digest is not None
            else {"transport_error": actual["error_class"], "status": actual["status"]}
        )
        work = None
        if route == ROUTE_QUALIFIED and actual["status"] == 200 and isinstance(payload, dict):
            work = copy.deepcopy(payload.get("work"))
        return {
            "request_id": next_request_id(),
            "phase": phase,
            "seq": seq,
            "status": actual["status"],
            "outcome": metrics["outcome"],
            "error_code": metrics.get("error_code"),
            "latency_ms": round(actual["latency_ms"], 3),
            "body_bytes": actual["body_bytes"],
            "response_sha256": digest,
            "result_count": metrics["result_count"],
            "partial": metrics["partial"],
            "empty": metrics["empty"],
            "complete": metrics["complete"],
            "truncated": metrics["truncated"],
            "work": work,
        }

    errors: list[str] = []
    # Warmup + measured warm samples.
    for mq in manifest_queries:
        qid = mq["query_id"]
        label = mq["generation"]
        port = servers_state[label]["port"]
        res = result_by_qid[qid]
        capture = None
        for phase, count in (("warmup", args.warmup), ("warm", args.samples)):
            for seq in range(count):
                actual = execute(port, mq["route"], mq["params"])
                ok, msg = verify_actual(qid, actual)
                if not ok:
                    errors.append(msg or f"verification failed for {qid}")
                event = make_event(qid, phase, seq, actual)
                res["requests"].append(event)
                if phase == "warm" and capture is None:
                    capture = {
                        "request_id": event["request_id"],
                        "status": actual["status"],
                        "payload": actual["payload"],
                    }
        res["capture"] = capture
        route = mq["route"]
        expected = expected_by_qid[qid]
        metrics = _metrics_from_payload(route, expected["status"], expected.get("payload"))
        actual_payload = capture["payload"] if capture and capture["status"] == 200 else None
        res["recall"] = compute_recall(
            route,
            res["raw_oracle"],
            expected.get("payload"),
            actual_payload,
            metrics,
            expected["candidate_count"],
        )

    # Controls.
    controls: list[dict[str, Any]] = []

    def record_control(
        control_id: str,
        generation: str,
        route: str,
        params: dict[str, Any],
        expected_status: int,
        expected_code: str,
        *,
        server_generation: str | None = None,
        port_override: int | None = None,
    ) -> None:
        srv_label = server_generation or generation
        port = port_override if port_override is not None else servers_state[srv_label]["port"]
        actual = execute(port, route, params)
        payload = actual["payload"] if isinstance(actual["payload"], dict) else {}
        code = payload.get("code") if isinstance(payload, dict) else None
        if actual["status"] != expected_status or code != expected_code:
            errors.append(
                f"control {control_id} mismatch status={actual['status']} code={code!r} "
                f"expected {expected_status}/{expected_code}"
            )
        controls.append({
            "control_id": control_id,
            "generation": generation,
            "route": route,
            "params": params,
            "expected_status": expected_status,
            "expected_code": expected_code,
            "observed": {
                "status": actual["status"],
                "code": code,
                "response_sha256": NAV.canonical_digest(actual["payload"])
                if actual["payload"] is not None else NAV.canonical_digest({"status": actual["status"]}),
                "body_bytes": actual["body_bytes"],
                "latency_ms": round(actual["latency_ms"], 3),
                "payload": actual["payload"],
            },
        })

    def first_query_params(route: str, label: str) -> dict[str, Any]:
        for mq in manifest_queries:
            if mq["route"] == route and mq["generation"] == label:
                return copy.deepcopy(mq["params"])
        fail("control_setup", f"no query for {route}/{label}")

    primary_pin = pins[primary_label]
    for route, cid in (
        (ROUTE_SYMBOLS, "wrong_pin_symbols_legacy"),
        (ROUTE_PREFIX, "wrong_pin_symbols_prefix"),
        (ROUTE_SUBSTRING, "wrong_pin_symbols_substring"),
        (ROUTE_QUALIFIED, "wrong_pin_symbols_qualified"),
        (ROUTE_LOCATION, "wrong_pin_symbols_location"),
    ):
        params = first_query_params(route, primary_label)
        params["snapshot_id"] = WRONG_PIN
        record_control(cid, primary_label, route, params, 409, "snapshot_mismatch")
    record_control(
        "location_unknown",
        primary_label,
        ROUTE_LOCATION,
        {"symbol_id": UNKNOWN_LOCATION_ID, "snapshot_id": primary_pin},
        404,
        "not_found",
    )
    # Disabled opt-in routes on a short-lived default server.
    disabled_proc, disabled_port, _h, _s = start_symbol_server(
        binary,
        scratch / f"index-{primary_label.lower()}",
        source_dirs[primary_label],
        primary_pin,
        enable_substring=False,
        enable_qualified=False,
        timeout=args.server_timeout,
        log_path=scratch / "serve-disabled.log",
    )
    try:
        record_control(
            "name_substring_disabled",
            primary_label,
            ROUTE_SUBSTRING,
            first_query_params(ROUTE_SUBSTRING, primary_label),
            409,
            "symbol_name_substring_unavailable",
            port_override=disabled_port,
        )
        record_control(
            "name_qualified_disabled",
            primary_label,
            ROUTE_QUALIFIED,
            first_query_params(ROUTE_QUALIFIED, primary_label),
            409,
            "symbol_name_qualified_unavailable",
            port_override=disabled_port,
        )
    finally:
        NAV.stop_server(disabled_proc)
    if args.fixture == "smoke":
        pin_a = pins["A"]
        a_symbols = first_query_params(ROUTE_SYMBOLS, "A")
        record_control(
            "cross_generation_pin",
            "B",
            ROUTE_SYMBOLS,
            a_symbols,
            409,
            "snapshot_mismatch",
            server_generation="B",
        )
        a_loc_id = raw_targets_to_map(raw_targets_by_label["A"])["overload_def"]["symbol_id"]
        record_control(
            "cross_generation_location_pin",
            "B",
            ROUTE_LOCATION,
            {"symbol_id": str(a_loc_id), "snapshot_id": pin_a},
            409,
            "snapshot_mismatch",
            server_generation="B",
        )

    # Finish warm servers.
    for label in list(servers_state.keys()):
        state = servers_state[label]
        NAV.stop_server(state["proc"])
        state["warm_rss"] = state["sampler"].finish()

    # One sequential reopened pass per generation (not per-query OS cold).
    servers_public: list[dict[str, Any]] = []
    for gen in corpus_public["generations"]:
        label = gen["label"]
        proc, port, _health, start_wall = start_enabled(
            label, f"serve-{label.lower()}-reopened.log"
        )
        sampler = NAV.ResourceSampler(proc.pid)
        sampler.start()
        try:
            for mq in manifest_queries:
                if mq["generation"] != label:
                    continue
                qid = mq["query_id"]
                res = result_by_qid[qid]
                for seq in range(args.reopened):
                    actual = execute(port, mq["route"], mq["params"])
                    ok, msg = verify_actual(qid, actual)
                    if not ok:
                        errors.append(msg or f"reopened verification failed for {qid}")
                    event = make_event(qid, "reopened", seq, actual)
                    res["requests"].append(event)
        finally:
            NAV.stop_server(proc)
            reopened_rss = sampler.finish()
        servers_public.append({
            "generation": label,
            "pin": pins[label],
            "symbol_name_substring_enabled": True,
            "symbol_name_qualified_enabled": True,
            "start_wall_s": round(servers_state[label]["start_wall_s"], 4),
            "warm_rss": servers_state[label]["warm_rss"],
            "reopened_sequential_pass": True,
            "reopened_sequential_pass_metrics": {
                "start_wall_s": round(start_wall, 4),
                "rss": reopened_rss,
            },
        })

    # Summaries.
    for res in result_items:
        summary = {}
        for phase in ("warmup", "warm", "reopened"):
            events = [e for e in res["requests"] if e["phase"] == phase]
            summary[phase] = {
                "n": len(events),
                "errors": sum(1 for e in events if e["outcome"] == "error"),
                "partial": sum(1 for e in events if e["partial"]),
                "empty": sum(1 for e in events if e["empty"]),
                **NAV.percentile_summary([e["latency_ms"] for e in events]),
            }
        res["summary"] = summary

    # Read-only index check.
    index_fp_after = {
        label: index_fingerprint(scratch / f"index-{label.lower()}")
        for label in pins
    }
    for idx in indexes_public:
        label = idx["generation"]
        idx["read_only_unchanged"] = index_fp_before[label] == index_fp_after[label]
        if not idx["read_only_unchanged"]:
            errors.append(f"index {label} changed during read-only HTTP requests")
    # The read-only flag is stored on indexes, verifier checks it.
    # Allowlist key read_only_unchanged exists.

    gen_bindings = [
        {
            "label": g["label"],
            "pin": g["pin"],
            "files": g["files"],
            "symbols": g["raw_sqlite"]["symbols"],
            "source_digest": g["source_digest"],
        }
        for g in corpus_public["generations"]
    ]
    bindings = {
        "binary_sha256": identity["binary_sha256"],
        "repo_commit": identity["repo_commit"],
        "index_format": identity["index_format"],
        "harness_sha256": identity["harness_sha256"],
        "primary_generation": primary_label,
        "corpus_files": corpus_public["files"],
        "corpus_symbols": corpus_public["symbols"],
        "generations": gen_bindings,
        "oracle_facts_digest": oracle_facts_digest(corpus_public["generations"]),
        "warmup_requests": args.warmup,
        "measured_warm_requests": args.samples,
        "reopened_requests": args.reopened,
    }
    query_manifest = {
        "schema_version": SCHEMA_VERSION,
        "queries": manifest_queries,
        "bindings": bindings,
        "digest_sha256": NAV.canonical_digest(
            {
                "schema_version": SCHEMA_VERSION,
                "queries": manifest_queries,
                "bindings": bindings,
            }
        ),
    }
    raw_oracle_binding = {
        "generations": [
            {
                "label": g["label"],
                "pin": g["pin"],
                "files": g["files"],
                "source_digest": g["source_digest"],
                "raw_sqlite": g["raw_sqlite"],
                "raw_targets": g["raw_targets"],
            }
            for g in corpus_public["generations"]
        ],
        "oracle_facts_digest": oracle_facts_digest(corpus_public["generations"]),
        "queries": {r["query_id"]: r["raw_oracle"] for r in result_items},
    }
    recall_items = [
        (manifest_by_qid[r["query_id"]], r["recall"]) for r in result_items
    ]
    limitations = [
        "synthetic symbol corpus is not AOSP and not a full source tree",
        "Linux corpus is only the public v6.12 seven-file kernel/sched slice; not a buildable/full tree",
        "measurements are single-host loopback HTTP with fixed pin; no SLO, pass threshold or forced positive-gain claim",
        "warmup, measured warm and one sequential reopened pass per generation are reported separately and never mixed",
        "1M is preflight-only unless explicit --allow-1m opt-in; no 1M measurements are claimed",
        "routes without public work fields report unavailable plus independent raw-SQLite oracle counts/work",
        "symbol substring scan budget is fixed at 4096 rows; budget_exhausted/truncated/missing_qualification_metadata are not flattened to complete/no-match",
    ]
    status = "success" if not errors else "failed"
    report: dict[str, Any] = {
        "schema_version": SCHEMA_VERSION,
        "kind": KIND,
        "status": status,
        "identity": identity,
        "environment": env_public,
        "measurement": measurement_public,
        "corpus": corpus_public,
        "raw_oracle_digest": NAV.canonical_digest(raw_oracle_binding),
        "query_manifest": query_manifest,
        "indexes": indexes_public,
        "builds": builds_public,
        "servers": servers_public,
        "queries": result_items,
        "controls": controls,
        "recall_summary": _make_recall_summary(recall_items),
        "limitations": limitations,
        "redaction": {
            "allowlist_version": 1,
            "allowlist_ok": True,
            "forbidden_hits": [],
            "absolute_path_scan_ok": True,
            "self_check": "passed",
        },
    }
    forbidden_markers = [
        str(repo_root),
        str(out),
        str(scratch),
        str(Path.home()),
    ]
    try:
        report["redaction"] = redaction_section(report, forbidden_markers)
        report["status"] = "success" if not errors else "failed"
    except BenchError as exc:
        report["status"] = "failed"
        report["redaction"] = {
            "allowlist_version": 1,
            "allowlist_ok": False,
            "forbidden_hits": [exc.code],
            "absolute_path_scan_ok": False,
            "self_check": "failed",
        }
        write_json_atomic(out / "report.json", report)
        fail(exc.code, exc.message)
    write_json_atomic(out / "report.json", report)
    if errors:
        for err in errors[:20]:
            print(f"benchmark error: {err}", file=sys.stderr)
        print(f"report written with status=failed: {out / 'report.json'}", file=sys.stderr)
        return 1
    if not args.keep:
        shutil.rmtree(scratch, ignore_errors=True)
    print(out / "report.json")
    return 0


def verify_command(args: argparse.Namespace) -> int:
    try:
        report = json.loads(Path(args.report).read_text(encoding="utf-8"))
    except Exception as exc:
        print(f"verification failed: schema_error: cannot read report JSON: {exc}", file=sys.stderr)
        return 1
    try:
        summary = verify_report(
            report,
            expect_binary_sha256=args.expect_binary_sha256,
            expect_commit=args.expect_commit,
            forbidden_markers=args.forbidden_marker or [],
        )
    except VerificationError as exc:
        print(f"verification failed: {exc.code}: {exc.message}", file=sys.stderr)
        return 1
    print(json.dumps(summary, ensure_ascii=False, sort_keys=True))
    return 0


def preflight_command(args: argparse.Namespace) -> int:
    harness_sha256 = NAV.sha256_file(SCRIPT_PATH)
    if args.out:
        out = prepare_output_directory(
            Path(args.out), REPO_ROOT, harness_sha256, allow_existing_marked=True
        )
        preflight = symbol_resource_preflight(args.symbols, out, bool(args.allow_1m))
        write_json_atomic(out / "preflight.json", preflight)
    else:
        preflight = symbol_resource_preflight(
            args.symbols, Path(tempfile.gettempdir()), bool(args.allow_1m)
        )
    print(json.dumps(preflight, ensure_ascii=False, indent=2, sort_keys=True))
    return 0 if preflight["resource_estimate_ok"] else 1


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Fixed-snapshot symbol navigation scale and recall benchmark (#257)"
    )
    sub = parser.add_subparsers(dest="command", required=True)
    run_p = sub.add_parser("run")
    run_p.add_argument("--fixture", choices=["synthetic", "linux", "smoke"], default="synthetic")
    run_p.add_argument("--out", required=True)
    run_p.add_argument("--binary", default="target/release/xref")
    run_p.add_argument(
        "--symbols",
        dest="symbols",
        type=int,
        default=None,
        help="target indexed symbols for the synthetic fixture (default 10000; 100000 for the 100k ladder)",
    )
    run_p.add_argument("--seed", type=int, default=DEFAULT_SEED)
    run_p.add_argument("--samples", type=int, default=DEFAULT_WARM)
    run_p.add_argument("--warmup", type=int, default=DEFAULT_WARMUP)
    run_p.add_argument("--reopened", type=int, default=DEFAULT_REOPENED)
    run_p.add_argument("--threads", type=int, default=8)
    run_p.add_argument("--http-timeout", type=float, default=DEFAULT_HTTP_TIMEOUT_S)
    run_p.add_argument("--server-timeout", type=float, default=60.0)
    run_p.add_argument("--command-timeout", type=float, default=1800.0)
    run_p.add_argument("--linux-slice-dir", default=None)
    run_p.add_argument("--allow-1m", action="store_true")
    run_p.add_argument("--force", action="store_true")
    run_p.add_argument("--keep", action="store_true")
    verify_p = sub.add_parser("verify")
    verify_p.add_argument("--report", required=True)
    verify_p.add_argument("--expect-binary-sha256", default=None)
    verify_p.add_argument("--expect-commit", default=None)
    verify_p.add_argument("--forbidden-marker", action="append", default=[])
    preflight_p = sub.add_parser("preflight")
    preflight_p.add_argument("--symbols", type=int, default=1_000_000)
    preflight_p.add_argument("--out", default=None)
    preflight_p.add_argument("--allow-1m", action="store_true")
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        if args.command == "run":
            return run_command(args)
        if args.command == "verify":
            return verify_command(args)
        if args.command == "preflight":
            return preflight_command(args)
        parser.error("unknown command")
    except BenchError as exc:
        print(f"benchmark failed: {exc.code}: {exc.message}", file=sys.stderr)
        return 1
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
