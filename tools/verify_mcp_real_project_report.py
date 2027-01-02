#!/usr/bin/env python3
"""Fail-closed verifier for the #160 real public-project MCP workflow benchmark.

Checks the official-SDK stdio report against the frozen task truth manifest and
pinned real public corpus manifest: exact task set, per-repeat evidence, pins,
HTTP request/body-byte counts vs MCP protocol/effective bytes, SDK call counts,
timing aggregates and summary totals. Missing/extra tasks, forged counts, wrong
pin/evidence or mismatched SDK metadata are rejected with typed JSON errors and
non-zero exit status.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import re
import sys
import urllib.parse
from pathlib import Path
from typing import Any

TOOLS = Path(__file__).resolve().parent
ROOT = TOOLS.parent
DEFAULT_TASKS = TOOLS / "real-project-mcp-workflow.tasks.json"
VERIFY_SCHEMA = "openxref-mcp-real-project-report-verification-v1"
REPORT_SCHEMA = "openxref-mcp-real-project-workflow-benchmark-v1"
TASK_SCHEMA = "openxref-mcp-real-project-workflow-tasks-v1"
EXPECTED_TASK_IDS = [
    "prefix_location_file_refs_chain",
    "ambiguous_conditional_definitions",
    "full_text_search_and_context_batch",
    "stored_relationships_l1_absence",
    "no_hit_unresolved_and_prefix_empty",
    "declaration_definition_l1_gap",
    "wrong_pin_dirty_and_generation_isolation",
]
EXPECTED_HTTP_REQUESTS = {
    "prefix_location_file_refs_chain": 7,
    "ambiguous_conditional_definitions": 4,
    "full_text_search_and_context_batch": 4,
    "stored_relationships_l1_absence": 3,
    "no_hit_unresolved_and_prefix_empty": 3,
    "declaration_definition_l1_gap": 6,
    "wrong_pin_dirty_and_generation_isolation": 11,
}
EXPECTED_VALIDATION_REQUESTS = {
    "prefix_location_file_refs_chain": {"a": 7, "b": 0},
    "ambiguous_conditional_definitions": {"a": 4, "b": 0},
    "full_text_search_and_context_batch": {"a": 4, "b": 0},
    "stored_relationships_l1_absence": {"a": 3, "b": 0},
    "no_hit_unresolved_and_prefix_empty": {"a": 3, "b": 0},
    "declaration_definition_l1_gap": {"a": 6, "b": 0},
    "wrong_pin_dirty_and_generation_isolation": {"a": 8, "b": 3},
}
SDK_ROUTES = {
    "prefix_location_file_refs_chain": [
        ("GET", "/api/v1/symbols/name-prefix"),
        ("GET", "/api/v1/symbols/location"),
        ("GET", "/api/v1/file"),
        ("GET", "/api/v1/refs"),
        ("GET", "/api/v1/refs"),
        ("GET", "/api/v1/refs"),
        ("POST", "/api/v1/context"),
    ],
    "ambiguous_conditional_definitions": [
        ("GET", "/api/v1/symbols/name-prefix"),
        ("GET", "/api/v1/symbols/location"),
        ("GET", "/api/v1/symbols/location"),
        ("GET", "/api/v1/xref"),
    ],
    "full_text_search_and_context_batch": [
        ("GET", "/api/v1/search"),
        ("GET", "/api/v1/file"),
        ("GET", "/api/v1/xref"),
        ("POST", "/api/v1/context"),
    ],
    "stored_relationships_l1_absence": [
        ("GET", "/api/v1/symbols/name-prefix"),
        ("GET", "/api/v1/relationships"),
        ("POST", "/api/v1/context"),
    ],
    "no_hit_unresolved_and_prefix_empty": [
        ("GET", "/api/v1/search"),
        ("GET", "/api/v1/symbols/name-prefix"),
        ("GET", "/api/v1/xref"),
    ],
    "declaration_definition_l1_gap": [
        ("GET", "/api/v1/symbols/name-prefix"),
        ("GET", "/api/v1/symbols/location"),
        ("GET", "/api/v1/refs"),
        ("GET", "/api/v1/symbols/location"),
        ("GET", "/api/v1/refs"),
        ("GET", "/api/v1/xref"),
    ],
    "wrong_pin_dirty_and_generation_isolation": [
        ("GET", "/api/v1/search"),
        ("GET", "/api/v1/refs"),
        ("GET", "/api/v1/file"),
        ("GET", "/api/v1/search"),
        ("GET", "/api/v1/file"),
        ("GET", "/api/v1/search"),
        ("GET", "/api/v1/file"),
        ("GET", "/api/v1/file"),
        ("GET", "/api/v1/search"),
        ("GET", "/api/v1/file"),
        ("GET", "/api/v1/search"),
    ],
}
SDK_STATUSES = {
    "prefix_location_file_refs_chain": [200] * 7,
    "ambiguous_conditional_definitions": [200] * 4,
    "full_text_search_and_context_batch": [200] * 4,
    "stored_relationships_l1_absence": [200] * 3,
    "no_hit_unresolved_and_prefix_empty": [200] * 3,
    "declaration_definition_l1_gap": [200] * 6,
    "wrong_pin_dirty_and_generation_isolation": [409, 409, 200, 200, 404, 200, 404, 409, 200, 200, 409],
}
SDK_ERROR_CODES = {
    "prefix_location_file_refs_chain": [None] * 7,
    "ambiguous_conditional_definitions": [None] * 4,
    "full_text_search_and_context_batch": [None] * 4,
    "stored_relationships_l1_absence": [None] * 3,
    "no_hit_unresolved_and_prefix_empty": [None] * 3,
    "declaration_definition_l1_gap": [None] * 6,
    "wrong_pin_dirty_and_generation_isolation": [
        "snapshot_mismatch",
        "snapshot_mismatch",
        None,
        None,
        "not_found",
        None,
        "not_found",
        "snapshot_mismatch",
        None,
        None,
        "snapshot_mismatch",
    ],
}
VALIDATION_ROUTES = {
    "prefix_location_file_refs_chain": {
        "a": [
            ("GET", "/api/v1/symbols/name-prefix"),
            ("GET", "/api/v1/symbols/location"),
            ("GET", "/api/v1/file"),
            ("GET", "/api/v1/refs"),
            ("GET", "/api/v1/refs"),
            ("GET", "/api/v1/refs"),
            ("POST", "/api/v1/context"),
        ],
        "b": [],
    },
    "ambiguous_conditional_definitions": {
        "a": [
            ("GET", "/api/v1/symbols/name-prefix"),
            ("GET", "/api/v1/symbols/location"),
            ("GET", "/api/v1/symbols/location"),
            ("GET", "/api/v1/xref"),
        ],
        "b": [],
    },
    "full_text_search_and_context_batch": {
        "a": [
            ("GET", "/api/v1/search"),
            ("GET", "/api/v1/file"),
            ("GET", "/api/v1/xref"),
            ("POST", "/api/v1/context"),
        ],
        "b": [],
    },
    "stored_relationships_l1_absence": {
        "a": [
            ("GET", "/api/v1/symbols/name-prefix"),
            ("GET", "/api/v1/relationships"),
            ("POST", "/api/v1/context"),
        ],
        "b": [],
    },
    "no_hit_unresolved_and_prefix_empty": {
        "a": [
            ("GET", "/api/v1/search"),
            ("GET", "/api/v1/symbols/name-prefix"),
            ("GET", "/api/v1/xref"),
        ],
        "b": [],
    },
    "declaration_definition_l1_gap": {
        "a": [
            ("GET", "/api/v1/symbols/name-prefix"),
            ("GET", "/api/v1/symbols/location"),
            ("GET", "/api/v1/refs"),
            ("GET", "/api/v1/symbols/location"),
            ("GET", "/api/v1/refs"),
            ("GET", "/api/v1/xref"),
        ],
        "b": [],
    },
    "wrong_pin_dirty_and_generation_isolation": {
        "a": [
            ("GET", "/api/v1/search"),
            ("GET", "/api/v1/refs"),
            ("GET", "/api/v1/file"),
            ("GET", "/api/v1/search"),
            ("GET", "/api/v1/file"),
            ("GET", "/api/v1/search"),
            ("GET", "/api/v1/file"),
            ("GET", "/api/v1/file"),
        ],
        "b": [
            ("GET", "/api/v1/search"),
            ("GET", "/api/v1/file"),
            ("GET", "/api/v1/search"),
        ],
    },
}
VALIDATION_STATUSES = {
    "prefix_location_file_refs_chain": {"a": [200] * 7, "b": []},
    "ambiguous_conditional_definitions": {"a": [200] * 4, "b": []},
    "full_text_search_and_context_batch": {"a": [200] * 4, "b": []},
    "stored_relationships_l1_absence": {"a": [200] * 3, "b": []},
    "no_hit_unresolved_and_prefix_empty": {"a": [200] * 3, "b": []},
    "declaration_definition_l1_gap": {"a": [200] * 6, "b": []},
    "wrong_pin_dirty_and_generation_isolation": {
        "a": [409, 409, 200, 200, 404, 200, 404, 409],
        "b": [200, 200, 409],
    },
}
TOOL_NAMES = {
    "openxref_workspace",
    "openxref_file",
    "openxref_xref",
    "openxref_refs",
    "openxref_relationships",
    "openxref_context",
    "openxref_search",
    "openxref_symbols_qualified",
    "openxref_symbols_location",
    "openxref_symbols_prefix",
}
HISTORICAL_BASELINE_COMMIT = "8dfdec541ea0c9253ab2827664d664786cb89afd"
ELEVEN_TOOL_BASELINE_COMMIT = "73e9e06fa19fde53fbd1777d44d1c625278e2452"
TWELVE_TOOL_BASELINE_COMMIT = "2ebdf920964877436b646bb089143f81510481a5"
THIRTEEN_TOOL_BASELINE_COMMIT = "904bed80bb9c6156386f1c2e3c34602eb6265b30"
# Known #167 implementation commit with the same exact thirteen-tool inventory.
EARLY_THIRTEEN_TOOL_BASELINE_COMMIT = "c52a3906af9aa4854b5726b30962cee4fc828e60"
# Known #170 implementation commits with the exact fourteen-tool inventory.
FOURTEEN_TOOL_BASELINE_COMMIT = "d9ad404006312621a63d90c5ec948507746433b0"
EARLY_FOURTEEN_TOOL_BASELINE_COMMIT = "cf28c0fe163eca41782773eaaba9fe22db85a9fd"
# Known #174 implementation commit with the exact fifteen-tool inventory.
FIFTEEN_TOOL_BASELINE_COMMIT = "27f9d019f19f4f19e4c65d229ce2e5752c94c0f5"
# Known #176 implementation/fix commits with both independent real runs of the
# exact sixteen-tool inventory (adds openxref_file_history_pages only).
SIXTEEN_TOOL_BASELINE_COMMITS = {
    "333fcda7eead5586f4345c2d07ad1f51a3195ec6",
    "5773a8cc898a30f0da4e126aa50fa802099d367f",
}
# Known #178 implementation commit with the exact seventeen-tool inventory
# (adds openxref_directory_history_pages only).
SEVENTEEN_TOOL_BASELINE_COMMITS = {
    "3a1bd3f6a79a9d7f44d85acaa893bb8e4f1a1718",
}
# Known #245 implementation/fix/final-acceptance commits with the exact
# eighteen-tool inventory (adds openxref_search_ast only; openxref_include
# did not exist yet). All six produced real 18-tool reports and must remain
# verifiable by the current verifier without being accepted for other SHAs.
EIGHTEEN_TOOL_BASELINE_COMMITS = {
    "0d87b5e0987ef5540408bc29cc31d6914113b2f9",
    "97e6166af45e6516814dd545889a6565a5220a7f",
    "5d042098edf84b2287391a4e50c03587598e8c00",
    "57087a63df8fa2c5530258aed62fdb73ceabcbce",
    "1675d6fbb981775fffdfbf8256bd97287a70131e",
    "c93ee3252492dab0472358b77e0d5761c5fb82a7",
}
# Known #247 implementation/fix/final-acceptance commits with the exact
# nineteen-tool inventory (adds openxref_include only; openxref_file_symbols
# did not exist yet). All four produced real 19-tool reports and must remain
# verifiable by the current verifier without being accepted for other SHAs.
NINETEEN_TOOL_BASELINE_COMMITS = {
    "1357a561daa5fe07491127fe28580fd47964bc54",
    "f37cc1a2644d30f8197a71f09aa8f88b7434cd65",
    "b8a0a7d220cdd544816d5521159300852d499597",
    "1c1ce90f88a0c0bb0c9d86979277fdbc162286de",
}
# Known #249/#248/#250 clean commits with the exact twenty-tool inventory
# (adds openxref_file_symbols only; openxref_symbols_substring did not exist).
TWENTY_TOOL_BASELINE_COMMITS = {
    "c40f7b566b7cbc03b5f03f0030d39ba00caaf53f",
    "1cbfeaf879d814f22e6441bd03d3190d5b569bd4",
    "98ff8b08943d4cbd6a37587893f5394fc3fb68e9",
    "d3095d1854c1cd805b4bd14e6f77427666dea6e4",
    "4e9d4edc21157fcde66d1c813cb5e6e778ea652d",
    "b882a3fae89e368716a7eee1801850ad4e1542c5",
    "798d6308d0296eaad8b78afad1ecb995bf447ad0",
    "4397b69852dd45403a04c4e0a51171766580c3a6",
    "2bdabb777122f5aa8848dcb3cb41284aeb55d4c5",
}
# Known #251/#252 clean commits with the exact twenty-one-tool inventory
# (adds openxref_symbols_substring only; openxref_files_basename did not
# exist). #252 (c68ce93) did not touch mcp.rs and shares the same blob.
TWENTY_ONE_TOOL_BASELINE_COMMITS = {
    "b53e0c88124abe438e500e1e7d15054f577770e2",
    "00fce2ecd96cb35e52bfb2aa02220a589a5df052",
    "b6c4160b2cec993d7a757c13f447112946625c28",
    "39ea3349e92986a9625ed4c9910ade28d5b2f2eb",
    "c68ce9318a81e700f4efaef0e69009f30528853b",
}
# Known #253 22-tool clean commits/reports (adds openxref_files_basename;
# openxref_symbol_details did not exist yet). Preserve old 22-tool archives
# without accepting a 22-tool report as the current 26-tool inventory.
TWENTY_TWO_TOOL_BASELINE_COMMITS = {
    "e3ce794b5dd6a5fa4a382a66cdd78b0d37368989",
    "8f05066ea69067bf1a7a626403518044aa2bf82f",
    "c6c61f8115fc0ef929befb61535ac10bf2f16064",
}
# Known #289/#293/#294/#295 clean commits with the exact twenty-three-tool
# inventory (adds openxref_symbol_details only;
# openxref_relationship_neighborhood did not exist yet). Preserve archived
# 23-tool reports without accepting them as the current 26-tool inventory.
TWENTY_THREE_TOOL_BASELINE_COMMITS = {
    "02b1e7893be5b47616236156083645170d1dadc9",
    "1e691639fe379b780b882d5d4f8d4ce53e4bd0e8",
    "2a3b66fa22325e27d03de83a4fb150124ebe2d37",
    "30a11209fe60b2f93448473ec50feb1355315ceb",
    "3bf199649fbcfa8b32e50db5dbe639afd02bd863",
    "4492f64e423d557f11b305ce22a782da1b3ed0a3",
    "57fb823ee599d9393074108dc0fa2072caa3fe97",
    "65376d69cb8fbf43a16989373a0f136f2771845e",
    "6c7385b3b97755e5f7e01c1f997cb397d2ac886c",
    "71a088e14d2105a7a14376c9ffe462fccb61c1c8",
    "7c35f1fd951ae2be1551920ab54c1edc5e29d77e",
    "7d7b434cc7850e21815fea36f562582d832c5def",
    "8d57ac8870f6de9b09abd1dd1a8da92df77597c7",
    "afeba313f10182171d084047dc91f853ad7bf1c2",
    "bd3cd128b6aa5b3a301d053582733642ae92408b",
    "c6da53b1242d58a391e2a9c8d8b10cfc836204b2",
    "c7b2c8ead771ed4d0a0eea0dd6d305075cd2b0e0",
    "c9ccb2b826ccf620c361268f0342f8413224ebd5",
    "e3101614cf073feb070b425b65d960b01af02a5b",
    "e37e4135c5d5ac659ab46adcb86b9e52aa6426c9",
    "efa39793f8918a82bf2503b3dcbb54eccd5f1550",
}
# Known #296 clean commits with the exact twenty-four-tool inventory (adds
# openxref_relationship_neighborhood only; openxref_mount_file_diff did not
# exist yet). Preserve archived 24-tool reports without accepting them as the
# current 26-tool inventory.
TWENTY_FOUR_TOOL_BASELINE_COMMITS = {
    "d95eb829bd19cdbd3b7857690b2724017ff72085",
    "5b73ce6bf4aab4b5b2a52273d4471f520d85b90a",
}
# Known #297/#298 clean commits with the exact twenty-five-tool inventory
# (adds openxref_mount_file_diff only; openxref_mount_file_blame did not
# exist yet). Preserve archived 25-tool reports without accepting them as the
# current 27-tool inventory.
TWENTY_FIVE_TOOL_BASELINE_COMMITS = {
    "b609effe012010c78f7108b9f504b02aa07bb22e",
    "34fa1652a9cdfdf84cbd4156ee203bf57b5ba4fb",
}
# Known #299/#300 clean commits with the exact twenty-six-tool inventory
# (adds openxref_mount_file_blame only; openxref_mount_file_history did not
# exist yet; #300 did not touch mcp.rs and shares the same blob). Preserve
# archived 26-tool reports without accepting them as the current 29-tool
# inventory.
TWENTY_SIX_TOOL_BASELINE_COMMITS = {
    "1a8b94cb9ed2e6c30225198280dee36df1ba4670",
    "63cf5f077356dc2273b801e57952c4d93cf1858d",
}
# Known #301 through #315 clean commits with the exact twenty-seven-tool
# inventory (adds openxref_mount_file_history only; openxref_search_literal did
# not exist yet). Preserve archived 27-tool reports without accepting them as
# the current 29-tool inventory.
TWENTY_SEVEN_TOOL_BASELINE_COMMITS = {
    "0f56d27784dc7cfe88c68e3a2d9328fdf5ee06d2",
    "dede117e29b8b0206fa1a09c2d33bb72d5bd5533",
    "eb55a3c0263bcb3bacb328d7d1683ff00a384f2e",
    "44c0b85d5debcedf2267602a436a0aa416a854e4",
    "e1e9c95f1095d5ee020ea6ae8891720f6dc0cde5",
    "9b24cd9ebc3a788f2adb3d3f1676bbb5929855c5",
    "ffa114bdcbfadc302b219aa93ceb9c4826c3002b",
    "033f2eb982ab38413e30d2a53807f25dad86ebfd",
    "0b39f6d8407ec462a8f5f1c8b7de18d6aed3b56a",
    "d40634b966eb7f6c31b95c9330383f96dd7c7f26",
    "f9882e1bff4df8e856381aa2f11dc26abefce6e2",
    "fb7aaefb2e70cc5943f3c4e322de408c0220e55c",
    "41fc1a81bcc994ec6ae430e0ce42c938708b55c3",
    "071fa033c5e5bcecdc5f5b4baa9466af7728d5b0",
    "a58ed84b93be934cd836138cf80c7190069da48d",
    "362a36d66496533db22f450ed66ce7b7eed7f2fa",
    "7c6e784c5dbe0b3464878fda20dfc6d8799860c4",
    "5b939d6375c8fda243692f364aacad1c7ac6d81e",
    "c314277f69e9de88e3189a04a754e884d724461c",
    "fff2380b713aa02f1fea8687b75537dd4b625101",
    "d28868593a733e8edce3c2a0451a0786ec780ecf",
    "bbe7b1eed5260ded81480b8b588fbbdd182a48a7",
    "245a21f1cc0b14ca96622a4c4c9dee7117838649",
    "3443b9d11fd0c80d2dc2435b83feedac4a4cbbc4",
}
# Known #316 through #319 clean commits with the exact twenty-eight-tool
# inventory (adds openxref_search_literal only; openxref_symbols_prefix_pages
# did not exist yet). Preserve archived 28-tool reports without accepting them
# as the current 29-tool inventory.
TWENTY_EIGHT_TOOL_BASELINE_COMMITS = {
    "683951e684f02c3dc3be772dfd882412a8c2d516",
    "40942a79664c9a4c5c728f0eea354f3381481b66",
    "7e707ef0e8ed13361b398f2cc03b1f8352083f5d",
    "4fcbb0e0cfb6fe722acf9e3749da660bbcfd6f30",
    "f061cf0cb0256a9be63f0d7b4678f6414350b767",
    "ca3b5241de13f2d6258707d564d91daa3cbd2212",
    "eb920465f44e9bcea92951241ff4b7ece271d820",
    "a6288dc13467dd943d52c2a109b76b4a908abbeb",
    "623075cc668c2ac1ca1d5c10d0e67bd8355e512d",
    "10f906a2cb208b3976d8e04b80cfdea2a7e14258",
    "b6c8ba29db41204d37b9e881bffffba4b0512b94",
}
HISTORICAL_TOOL_NAMES = sorted(TOOL_NAMES)
ELEVEN_TOOL_NAMES = sorted(TOOL_NAMES | {"openxref_file_find"})
TWELVE_TOOL_NAMES = sorted(set(ELEVEN_TOOL_NAMES) | {"openxref_file_blame"})
THIRTEEN_TOOL_NAMES = sorted(set(TWELVE_TOOL_NAMES) | {"openxref_file_history"})
FOURTEEN_TOOL_NAMES = sorted(set(THIRTEEN_TOOL_NAMES) | {"openxref_file_diff"})
FIFTEEN_TOOL_NAMES = sorted(set(FOURTEEN_TOOL_NAMES) | {"openxref_directory_history"})
SIXTEEN_TOOL_NAMES = sorted(set(FIFTEEN_TOOL_NAMES) | {"openxref_file_history_pages"})
SEVENTEEN_TOOL_NAMES = sorted(set(SIXTEEN_TOOL_NAMES) | {"openxref_directory_history_pages"})
EIGHTEEN_TOOL_NAMES = sorted(set(SEVENTEEN_TOOL_NAMES) | {"openxref_search_ast"})
NINETEEN_TOOL_NAMES = sorted(set(EIGHTEEN_TOOL_NAMES) | {"openxref_include"})
TWENTY_TOOL_NAMES = sorted(set(NINETEEN_TOOL_NAMES) | {"openxref_file_symbols"})
TWENTY_ONE_TOOL_NAMES = sorted(set(TWENTY_TOOL_NAMES) | {"openxref_symbols_substring"})
TWENTY_TWO_TOOL_NAMES = sorted(set(TWENTY_ONE_TOOL_NAMES) | {"openxref_files_basename"})
TWENTY_THREE_TOOL_NAMES = sorted(set(TWENTY_TWO_TOOL_NAMES) | {"openxref_symbol_details"})
TWENTY_FOUR_TOOL_NAMES = sorted(
    set(TWENTY_THREE_TOOL_NAMES) | {"openxref_relationship_neighborhood"}
)
TWENTY_FIVE_TOOL_NAMES = sorted(
    set(TWENTY_FOUR_TOOL_NAMES) | {"openxref_mount_file_diff"}
)
TWENTY_SIX_TOOL_NAMES = sorted(
    set(TWENTY_FIVE_TOOL_NAMES) | {"openxref_mount_file_blame"}
)
TWENTY_SEVEN_TOOL_NAMES = sorted(
    set(TWENTY_SIX_TOOL_NAMES) | {"openxref_mount_file_history"}
)
TWENTY_EIGHT_TOOL_NAMES = sorted(
    set(TWENTY_SEVEN_TOOL_NAMES) | {"openxref_search_literal"}
)
CURRENT_TOOL_NAMES = sorted(
    set(TWENTY_EIGHT_TOOL_NAMES) | {"openxref_symbols_prefix_pages"}
)
EXPECTED_TOOL_NAMES = CURRENT_TOOL_NAMES


class VerifyError(Exception):
    def __init__(self, code: str, message: str, details: Any = None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.details = details


def require(cond: bool, code: str, message: str, details: Any = None) -> None:
    if not cond:
        raise VerifyError(code, message, details)


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def sha256_json(value: Any) -> str:
    return hashlib.sha256(json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")).hexdigest()


def median_value(values: list[float]) -> float:
    ordered = sorted(values)
    mid = len(ordered) // 2
    return ordered[mid] if len(ordered) % 2 == 1 else (ordered[mid - 1] + ordered[mid]) / 2.0


def approx(a: Any, b: Any, tol: float = 0.002) -> bool:
    return isinstance(a, (int, float)) and not isinstance(a, bool) and isinstance(b, (int, float)) and not isinstance(b, bool) and math.isfinite(float(a)) and math.isfinite(float(b)) and abs(float(a) - float(b)) <= tol


def require_dict(value: Any, code: str, label: str) -> dict[str, Any]:
    require(isinstance(value, dict), code, f"{label} must be an object", value)
    return value


def require_list(value: Any, code: str, label: str) -> list[Any]:
    require(isinstance(value, list), code, f"{label} must be an array", value)
    return value


def require_int(value: Any, code: str, label: str, minimum: int | None = None) -> int:
    require(isinstance(value, int) and not isinstance(value, bool), code, f"{label} must be an integer", value)
    if minimum is not None:
        require(value >= minimum, code, f"{label} must be >= {minimum}", value)
    return value


def require_number(value: Any, code: str, label: str, minimum: float | None = None) -> float:
    require(isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(float(value)), code, f"{label} must be finite number", value)
    if minimum is not None:
        require(float(value) >= minimum, code, f"{label} must be >= {minimum}", value)
    return float(value)


def require_hex(value: Any, length: int, code: str, label: str) -> str:
    require(isinstance(value, str) and len(value) == length and all(c in "0123456789abcdef" for c in value), code, f"{label} must be {length} lowercase hex", value)
    return value


def canonical_ref(ref: dict[str, Any]) -> dict[str, Any]:
    return {
        "path": ref["path"],
        "line0": ref["start_line"],
        "line1": ref["start_line"] + 1,
        "start_character": ref["start_character"],
        "end_character": ref["end_character"],
        "start_byte": ref["start_byte"],
        "end_byte": ref["end_byte"],
        "kind": ref.get("kind"),
        "origins": ref.get("origins"),
    }


def expected_ref_from_truth(ref: dict[str, Any]) -> dict[str, Any]:
    return {k: ref[k] for k in ("path", "line0", "line1", "start_character", "end_character", "start_byte", "end_byte", "kind", "origins")}


def validate_manifest(tasks_doc: dict[str, Any], corpus_manifest: dict[str, Any]) -> None:
    require(tasks_doc.get("schema") == TASK_SCHEMA, "schema_error", "unexpected task manifest schema")
    corpus = require_dict(tasks_doc.get("corpus"), "schema_error", "tasks.corpus")
    expected_corpus = corpus_manifest["corpus"]
    require(corpus.get("commit") == expected_corpus["commit"], "corpus_mismatch", "task manifest commit differs from pinned corpus manifest")
    require(corpus.get("repository") == expected_corpus["repository"], "corpus_mismatch", "task manifest repository differs")
    require(corpus.get("slice_paths") == [e["path"] for e in expected_corpus["files"]], "corpus_mismatch", "task manifest slice paths differ")
    require(corpus.get("file_count") == len(expected_corpus["files"]), "corpus_mismatch", "task manifest file count differs")
    require(corpus.get("total_bytes") == sum(e["bytes"] for e in expected_corpus["files"]), "corpus_mismatch", "task manifest total bytes differs")
    require(corpus.get("digest_sha256") == expected_corpus["digest_sha256"], "corpus_mismatch", "task manifest digest differs")
    extra = require_dict(corpus.get("generation_b_extra_file"), "corpus_mismatch", "generation_b_extra_file")
    require(extra.get("path") == "kernel/sched/rt.c" and len(extra.get("sha256", "")) == 64 and len(extra.get("git_blob_sha1", "")) == 40 and extra.get("bytes", 0) > 0, "corpus_mismatch", "generation B rt.c pinned hash metadata invalid")
    tasks = require_list(tasks_doc.get("tasks"), "schema_error", "tasks")
    require([t.get("id") for t in tasks] == EXPECTED_TASK_IDS, "task_set_mismatch", "task manifest ids differ from frozen set")
    by_id = {t["id"]: t for t in tasks}
    for task in tasks:
        require(task.get("expected_status") in {"success", "partial"}, "schema_error", f"invalid expected_status for {task.get('id')}")
        require(isinstance(task.get("expected_classification"), str) and task["expected_classification"], "schema_error", f"missing classification for {task['id']}")
        require(isinstance(task.get("truth"), dict), "schema_error", f"missing truth for {task['id']}")
    require(isinstance(corpus.get("language_coverage"), str) and "C source" in corpus["language_coverage"] and "L1" in corpus["language_coverage"], "corpus_mismatch", "task manifest language coverage missing")
    w1 = by_id["prefix_location_file_refs_chain"]["truth"]
    loc = w1["location"]
    u = loc["utf16"]
    require(sha256_text(u["line_text"]) == u["line_sha256"] and u["line_text"][u["start_character"]:u["end_character"]] == "sugov_update_single_freq", "truth_mismatch", "W1 location truth internal mismatch")
    require(loc["raw_line1"] == u["line1"] and loc["raw_col1"] == u["start_character"] + 1, "truth_mismatch", "W1 raw/UTF16 mapping mismatch")
    w1cb = require_dict(w1.get("context_batch"), "truth_mismatch", "W1 context_batch")
    w1fw = w1["file_window"]
    require(
        w1cb.get("items") == [
            {"kind": "file", "path": w1fw["path"], "start_line": w1fw["requested_start_line"], "end_line": w1fw["requested_end_line"]},
            {"kind": "refs", "symbol_id_selector": "selected_symbol_id", "limit": 20},
        ]
        and w1cb.get("refs_limit") == 20
        and w1cb.get("expected_item_kinds") == ["file", "refs"]
        and w1cb.get("expected_items_ok") == [True, True]
        and w1cb.get("limits") == {"complete": True, "successful_items": 2, "failed_items": 0, "items_requested": 2, "items_processed": 2, "skipped_items": 0},
        "truth_mismatch",
        "W1 context_batch truth mismatch",
    )
    w2 = by_id["ambiguous_conditional_definitions"]["truth"]
    require(w2["expected_candidate_count"] == 2 and w2["auto_selected"] is False and w2["xref_call"]["status"] == "ambiguous", "truth_mismatch", "W2 truth shape mismatch")
    w3 = by_id["full_text_search_and_context_batch"]["truth"]
    require(len(w3["search"]["hits"]) == 7 and sha256_json(w3["search"]["hits"]) == w3["search"]["hits_sha256"], "truth_mismatch", "W3 search truth sha mismatch")
    require(w3["context"]["items"][0]["path"] == "kernel/sched/fair.c" and len(w3["context"]["items"][0]["expected_lines"]) == 7, "truth_mismatch", "W3 context file truth mismatch")
    w4 = by_id["stored_relationships_l1_absence"]["truth"]
    require(w4["edges"] == [] and w4["coverage"]["active_origin"] is None and w4["coverage"]["by_origin"] == [], "truth_mismatch", "W4 L1-only truth mismatch")
    w5 = by_id["no_hit_unresolved_and_prefix_empty"]["truth"]
    require(w5["search"]["hits"] == [] and w5["prefix"]["entries"] == [] and w5["xref_unresolved"]["status"] == "unresolved", "truth_mismatch", "W5 negative truth mismatch")
    w6 = by_id["declaration_definition_l1_gap"]["truth"]
    require(w6["refs_by_role"]["definition"]["references"] == [] and len(w6["refs_by_role"]["declaration"]["references"]) == 1 and w6["xref_call"]["definition_is_null"] is True, "truth_mismatch", "W6 L1 gap truth mismatch")
    w7 = by_id["wrong_pin_dirty_and_generation_isolation"]["truth"]
    require(len(w7["generation_b"]["search"]["hits"]) >= 2 and w7["generation_b"]["extra_real_file"]["path"] == "kernel/sched/rt.c", "truth_mismatch", "W7 generation B truth mismatch")


def route_of(exchange: dict[str, Any]) -> tuple[str, str]:
    method = exchange.get("method")
    path = exchange.get("path")
    require(isinstance(path, str), "http_route_mismatch", "HTTP exchange path must be a string", exchange)
    return (str(method), path.split("?", 1)[0])


def validate_exchange_matches_arguments(exchange: dict[str, Any], arguments: dict[str, Any], label: str, index: int) -> None:
    method = exchange.get("method")
    path = exchange.get("path")
    parsed = urllib.parse.urlsplit(path)
    if method == "GET":
        query = urllib.parse.parse_qs(parsed.query, keep_blank_values=True)
        require(all(len(values) == 1 for values in query.values()), "evidence_mismatch", f"{label}: GET exchange[{index}] has duplicate/ambiguous query params", path)
        actual = {key: values[0] for key, values in query.items()}
        expected = {
            key: ("true" if value is True else "false" if value is False else str(value))
            for key, value in arguments.items()
        }
        require(actual == expected, "evidence_mismatch", f"{label}: recorded GET exchange[{index}] query does not match SDK call arguments", {"actual": actual, "expected": expected})
    elif method == "POST":
        require(parsed.path == "/api/v1/context", "http_route_mismatch", f"{label}: unexpected POST route for exchange[{index}]", parsed.path)
        require("snapshot_id" in arguments and isinstance(arguments.get("items"), list), "evidence_mismatch", f"{label}: POST context exchange[{index}] arguments missing snapshot_id/items", arguments)
    else:
        raise VerifyError("http_route_mismatch", f"{label}: unsupported method for exchange[{index}]", method)


def validate_route_sequence(
    exchanges: list[dict[str, Any]],
    expected_routes: list[tuple[str, str]],
    expected_statuses: list[int],
    label: str,
) -> None:
    require(
        len(exchanges) == len(expected_routes) and len(expected_statuses) == len(expected_routes),
        "http_route_mismatch",
        f"{label}: exchange/route count mismatch",
        {"exchanges": len(exchanges), "expected": len(expected_routes)},
    )
    for i, (ex, expected_route, expected_status) in enumerate(zip(exchanges, expected_routes, expected_statuses)):
        actual_route = route_of(ex)
        require(actual_route == expected_route, "http_route_mismatch", f"{label}: exchange[{i}] route mismatch", {"expected": expected_route, "actual": actual_route})
        require(ex.get("status") == expected_status, "http_route_mismatch", f"{label}: exchange[{i}] status mismatch", {"expected": expected_status, "actual": ex.get("status")})


def validate_http_exchanges(http: Any, label: str, *, expected_requests: int | None = None) -> dict[str, Any]:
    obj = require_dict(http, "http_count_mismatch", label)
    requests = require_int(obj.get("requests"), "http_count_mismatch", f"{label}.requests", minimum=0)
    req_bytes = require_int(obj.get("request_body_bytes"), "http_count_mismatch", f"{label}.request_body_bytes", minimum=0)
    resp_bytes = require_int(obj.get("response_body_bytes"), "http_count_mismatch", f"{label}.response_body_bytes", minimum=0)
    exchanges = require_list(obj.get("exchanges"), "http_count_mismatch", f"{label}.exchanges")
    require(len(exchanges) == requests, "http_count_mismatch", f"{label}: requests != len(exchanges)", {"requests": requests, "len": len(exchanges)})
    if expected_requests is not None:
        require(requests == expected_requests, "http_count_mismatch", f"{label}: unexpected HTTP request count", {"expected": expected_requests, "actual": requests})
    sum_req = 0
    sum_resp = 0
    for i, raw in enumerate(exchanges):
        ex = require_dict(raw, "http_count_mismatch", f"{label}.exchanges[{i}]")
        require(ex.get("method") in {"GET", "POST"}, "http_count_mismatch", f"{label}: invalid method", ex)
        require(isinstance(ex.get("path"), str) and ex["path"].startswith("/api/v1/"), "http_count_mismatch", f"{label}: invalid API path", ex)
        require_int(ex.get("status"), "http_count_mismatch", f"{label}.status", minimum=0)
        sum_req += require_int(ex.get("request_body_bytes"), "http_count_mismatch", f"{label}.request_body_bytes", minimum=0)
        sum_resp += require_int(ex.get("response_body_bytes"), "http_count_mismatch", f"{label}.response_body_bytes", minimum=0)
        if ex.get("server") is not None:
            require(ex["server"] in {"A", "B"}, "http_count_mismatch", f"{label}: invalid server tag", ex)
    require(sum_req == req_bytes, "http_count_mismatch", f"{label}: request body byte sum mismatch", {"declared": req_bytes, "computed": sum_req})
    require(sum_resp == resp_bytes, "http_count_mismatch", f"{label}: response body byte sum mismatch", {"declared": resp_bytes, "computed": sum_resp})
    return {"requests": requests, "request_body_bytes": req_bytes, "response_body_bytes": resp_bytes, "exchanges": exchanges}


def validate_metrics(metrics: Any, task_id: str, label: str, repeat: dict[str, Any]) -> dict[str, Any]:
    m = require_dict(metrics, "metrics_invalid", f"{label}.metrics")
    task_ms = require_number(m.get("task_ms"), "timing_mismatch", f"{label}.task_ms", minimum=0)
    sum_call_ms = require_number(m.get("sum_sdk_call_ms"), "timing_mismatch", f"{label}.sum_sdk_call_ms", minimum=0)
    require(task_ms > 0 and sum_call_ms > 0, "timing_mismatch", f"{label}: task timings must be positive", m)
    expected = EXPECTED_HTTP_REQUESTS[task_id]
    sdk_calls = require_list(m.get("sdk_calls"), "count_mismatch", f"{label}.sdk_calls")
    require(len(sdk_calls) == expected, "count_mismatch", f"{label}: sdk_calls count != expected", {"expected": expected, "actual": len(sdk_calls)})
    require(require_int(m.get("sdk_call_count"), "count_mismatch", "sdk_call_count", minimum=0) == expected, "count_mismatch", f"{label}: sdk_call_count != expected")
    http = validate_http_exchanges(m.get("http"), f"{label}.http", expected_requests=expected)
    validate_route_sequence(http["exchanges"], SDK_ROUTES[task_id], SDK_STATUSES[task_id], f"{label}.http")
    require(require_int(m.get("effective_data_bytes"), "bytes_mismatch", "effective_data_bytes", minimum=0) == sum(require_int(c.get("effective_data_bytes"), "bytes_mismatch", "call effective_data_bytes", minimum=0) for c in sdk_calls), "bytes_mismatch", f"{label}: effective_data_bytes sum mismatch")
    protocol = require_dict(m.get("mcp_protocol_bytes"), "bytes_mismatch", f"{label}.mcp_protocol_bytes")
    proto_req = require_int(protocol.get("request_bytes"), "bytes_mismatch", "protocol request_bytes", minimum=0)
    proto_resp = require_int(protocol.get("response_bytes"), "bytes_mismatch", "protocol response_bytes", minimum=0)
    require(proto_req > 0 and proto_resp > 0, "bytes_mismatch", f"{label}: protocol bytes must be positive", protocol)
    sum_call_proto_req = 0
    sum_call_proto_resp = 0
    sum_call_http_req = 0
    sum_call_http_resp = 0
    sum_call_duration = 0.0
    for i, raw in enumerate(sdk_calls):
        c = require_dict(raw, "count_mismatch", f"{label}.sdk_calls[{i}]")
        ex = http["exchanges"][i]
        require(c.get("name") in TOOL_NAMES, "evidence_mismatch", f"{label}: unknown SDK tool name", c.get("name"))
        require(isinstance(c.get("arguments"), dict), "evidence_mismatch", f"{label}: SDK call arguments missing")
        require("snapshot_id" in c["arguments"], "pin_mismatch", f"{label}: SDK call[{i}] {c.get('name')} missing explicit snapshot_id")
        validate_exchange_matches_arguments(ex, c["arguments"], f"{label}.http", i)
        require(isinstance(c.get("is_error"), bool), "evidence_mismatch", f"{label}: is_error must be bool")
        require(require_int(c.get("http_requests"), "count_mismatch", "call http_requests", minimum=0) == 1, "count_mismatch", f"{label}: each SDK tool call must issue exactly one HTTP request", c)
        call_req_bytes = require_int(c.get("http_request_body_bytes"), "bytes_mismatch", "call http_request_body_bytes", minimum=0)
        call_resp_bytes = require_int(c.get("http_response_body_bytes"), "bytes_mismatch", "call http_response_body_bytes", minimum=0)
        require(call_req_bytes == ex["request_body_bytes"] and call_resp_bytes == ex["response_body_bytes"], "bytes_mismatch", f"{label}: SDK call[{i}] HTTP bytes do not match its unique recorded exchange", {"call": {"request": call_req_bytes, "response": call_resp_bytes}, "exchange": {"request": ex["request_body_bytes"], "response": ex["response_body_bytes"]}})
        require(require_int(c.get("effective_data_bytes"), "bytes_mismatch", "call effective_data_bytes", minimum=0) == ex["response_body_bytes"], "bytes_mismatch", f"{label}: SDK call[{i}] effective_data_bytes does not match its recorded HTTP response body", {"call": c.get("effective_data_bytes"), "exchange": ex["response_body_bytes"]})
        sum_call_http_req += call_req_bytes
        sum_call_http_resp += call_resp_bytes
        call_proto_req = require_int(c.get("protocol_request_bytes"), "bytes_mismatch", "call protocol_request_bytes", minimum=0)
        call_proto_resp = require_int(c.get("protocol_response_bytes"), "bytes_mismatch", "call protocol_response_bytes", minimum=0)
        require(call_proto_req > 0 and call_proto_resp > 0, "bytes_mismatch", f"{label}: per-call protocol bytes must be positive", c)
        sum_call_proto_req += call_proto_req
        sum_call_proto_resp += call_proto_resp
        sum_call_duration += require_number(c.get("duration_ms"), "timing_mismatch", "call duration_ms", minimum=0)
        expected_status = SDK_STATUSES[task_id][i]
        expected_meta_status = None if expected_status == 200 else expected_status
        require(c.get("http_status") == expected_meta_status, "evidence_mismatch", f"{label}: SDK call[{i}] http_status mismatch", {"expected": expected_meta_status, "actual": c.get("http_status")})
        require(c.get("error_code") == SDK_ERROR_CODES[task_id][i], "evidence_mismatch", f"{label}: SDK call[{i}] error_code mismatch", {"expected": SDK_ERROR_CODES[task_id][i], "actual": c.get("error_code")})
        require(c.get("is_error") is (expected_status != 200), "evidence_mismatch", f"{label}: SDK call[{i}] is_error mismatch", {"expected": expected_status != 200, "actual": c.get("is_error")})
    require(sum_call_http_req == http["request_body_bytes"] and sum_call_http_resp == http["response_body_bytes"], "bytes_mismatch", f"{label}: SDK call HTTP bytes do not sum to task HTTP totals", {"call_req": sum_call_http_req, "http_req": http["request_body_bytes"], "call_resp": sum_call_http_resp, "http_resp": http["response_body_bytes"]})
    require(sum_call_proto_req == proto_req and sum_call_proto_resp == proto_resp, "bytes_mismatch", f"{label}: SDK call protocol bytes do not sum to task protocol totals", {"call_req": sum_call_proto_req, "proto_req": proto_req, "call_resp": sum_call_proto_resp, "proto_resp": proto_resp})
    require(approx(sum_call_duration, sum_call_ms, tol=0.05), "timing_mismatch", f"{label}: sum_sdk_call_ms does not match per-call durations")
    require(task_ms + 1.0 >= sum_call_ms, "timing_mismatch", f"{label}: task_ms smaller than sum of SDK call durations", {"task_ms": task_ms, "sum_call_ms": sum_call_ms})
    validation = require_dict(m.get("validation_http"), "http_count_mismatch", f"{label}.validation_http")
    va = validate_http_exchanges(validation.get("a"), f"{label}.validation_http.a")
    vb = validate_http_exchanges(validation.get("b"), f"{label}.validation_http.b")
    require(va["requests"] == EXPECTED_VALIDATION_REQUESTS[task_id]["a"] and vb["requests"] == EXPECTED_VALIDATION_REQUESTS[task_id]["b"], "http_count_mismatch", f"{label}: direct HTTP validation count mismatch", {"expected": EXPECTED_VALIDATION_REQUESTS[task_id], "actual": {"a": va["requests"], "b": vb["requests"]}})
    validate_route_sequence(va["exchanges"], VALIDATION_ROUTES[task_id]["a"], VALIDATION_STATUSES[task_id]["a"], f"{label}.validation_http.a")
    validate_route_sequence(vb["exchanges"], VALIDATION_ROUTES[task_id]["b"], VALIDATION_STATUSES[task_id]["b"], f"{label}.validation_http.b")
    direct_offset = 0
    for side, direct_exchanges in (("a", va["exchanges"]), ("b", vb["exchanges"])):
        for index, direct_ex in enumerate(direct_exchanges):
            call_index = direct_offset + index
            require(call_index < len(sdk_calls), "count_mismatch", f"{label}: direct validation has more exchanges than SDK calls")
            call = sdk_calls[call_index]
            validate_exchange_matches_arguments(direct_ex, call["arguments"], f"{label}.validation_http.{side}", index)
            require(
                direct_ex["request_body_bytes"] == call["http_request_body_bytes"] and direct_ex["response_body_bytes"] == call["http_response_body_bytes"],
                "bytes_mismatch",
                f"{label}: direct validation exchange[{side}:{index}] body bytes do not match SDK call[{call_index}]",
                {"direct": direct_ex, "call": {"request": call["http_request_body_bytes"], "response": call["http_response_body_bytes"]}},
            )
        direct_offset += len(direct_exchanges)
    require(direct_offset == len(sdk_calls), "count_mismatch", f"{label}: direct validation exchange count must mirror SDK calls one-to-one")
    require(va["requests"] > 0, "http_count_mismatch", f"{label}: expected direct HTTP validation on A")
    return {
        "task_ms": task_ms,
        "sum_sdk_call_ms": sum_call_ms,
        "http": http,
        "protocol": {"request_bytes": proto_req, "response_bytes": proto_resp},
        "effective_data_bytes": require_int(m.get("effective_data_bytes"), "bytes_mismatch", "effective_data_bytes", minimum=0),
        "validation_http": {
            "requests": va["requests"] + vb["requests"],
            "request_body_bytes": va["request_body_bytes"] + vb["request_body_bytes"],
            "response_body_bytes": va["response_body_bytes"] + vb["response_body_bytes"],
        },
        "sdk_calls": sdk_calls,
    }


def sdk_call_names(calls: list[dict[str, Any]]) -> list[str]:
    return [c["name"] for c in calls]


def validate_all_pin_args(calls: list[dict[str, Any]], pin: str, label: str, allow_pins: set[str] | None = None) -> None:
    allowed = allow_pins or {pin}
    for i, call in enumerate(calls):
        args = call.get("arguments") if isinstance(call, dict) else None
        require(isinstance(args, dict), "pin_mismatch", f"{label}: SDK call {i} arguments missing")
        require("snapshot_id" in args, "pin_mismatch", f"{label}: SDK call {i} {call.get('name')} missing explicit snapshot_id")
        require(args["snapshot_id"] in allowed, "pin_mismatch", f"{label}: SDK call {i} {call.get('name')} arguments snapshot_id mismatch", args.get("snapshot_id"))


def require_call_arguments(call: dict[str, Any], expected: dict[str, Any], label: str, index: int) -> None:
    require(call.get("arguments") == expected, "evidence_mismatch", f"{label}: SDK call[{index}] {call.get('name')} arguments mismatch", {"expected": expected, "actual": call.get("arguments")})


def validate_w1(obs: dict[str, Any], truth: dict[str, Any], pin_a: str, pin_b: str, calls: list[dict[str, Any]]) -> None:
    require(obs.get("pin") == pin_a, "pin_mismatch", "W1 observed pin mismatch")
    require(obs.get("auto_selected") is False, "evidence_mismatch", "W1 auto_selected must be false")
    require(obs.get("candidate_identity") == truth["candidate_identity"], "evidence_mismatch", "W1 candidate identity mismatch")
    require_int(obs.get("selected_symbol_id"), "evidence_mismatch", "W1 selected_symbol_id", minimum=1)
    loc = require_dict(obs.get("location"), "evidence_mismatch", "W1 location")
    tloc = truth["location"]
    for key in ("status", "path", "raw_line1", "raw_col1", "raw_end_line1", "raw_end_col1", "role", "start_byte", "end_byte"):
        require(loc.get(key) == tloc[key], "evidence_mismatch", f"W1 location.{key} mismatch", {"expected": tloc[key], "actual": loc.get(key)})
    u = require_dict(loc.get("utf16"), "evidence_mismatch", "W1 utf16")
    for key in ("line0", "line1", "start_character", "end_character", "start_byte", "end_byte", "line_text", "line_sha256"):
        require(u.get(key) == tloc["utf16"][key], "evidence_mismatch", f"W1 utf16.{key} mismatch")
    fw = require_dict(obs.get("file_window"), "evidence_mismatch", "W1 file_window")
    tfw = truth["file_window"]
    require(fw.get("path") == tfw["path"] and fw.get("start_line") == tfw["returned_start_line"] and fw.get("end_line") == tfw["returned_end_line"] and fw.get("total_lines") == tfw["total_lines"] and fw.get("lines") == tfw["lines"], "evidence_mismatch", "W1 file_window content/window mismatch", fw)
    require(fw.get("complete") == tfw["limits"]["complete"] and fw.get("truncated") == tfw["limits"]["truncated"], "evidence_mismatch", "W1 file_window completeness mismatch", fw)
    refs = require_dict(obs.get("refs"), "evidence_mismatch", "W1 refs")
    require(refs.get("limit") == 1 and len(refs.get("pages", [])) == 2, "evidence_mismatch", "W1 refs pages mismatch")
    p1, p2 = refs["pages"]
    tp1, tp2 = truth["refs"]["page1"], truth["refs"]["page2"]
    for key in ("complete", "evidence_complete", "next_offset", "next_cursor_present", "returned_references"):
        require(p1.get(key) == tp1[key], "evidence_mismatch", f"W1 refs.page1.{key} mismatch")
    require(isinstance(p1.get("next_cursor"), str) and len(p1["next_cursor"]) > 0, "evidence_mismatch", "W1 refs.page1.next_cursor must record the actual non-empty cursor", p1)
    for key in ("complete", "evidence_complete", "next_cursor", "next_offset", "returned_references"):
        require(p2.get(key) == tp2[key], "evidence_mismatch", f"W1 refs.page2.{key} mismatch")
    expected_refs = [expected_ref_from_truth(r) for r in truth["refs"]["refs"]]
    require(refs.get("references") == expected_refs, "evidence_mismatch", "W1 refs mismatch frozen truth", refs.get("references"))
    cb = require_dict(obs.get("context_batch"), "evidence_mismatch", "W1 context_batch")
    tcb = truth["context_batch"]
    expected_cb_items = [
        {"kind": "file", "path": tcb["items"][0]["path"], "start_line": tcb["items"][0]["start_line"], "end_line": tcb["items"][0]["end_line"]},
        {"kind": "refs", "symbol_id": obs["selected_symbol_id"], "limit": tcb["refs_limit"]},
    ]
    require(cb.get("items") == expected_cb_items, "evidence_mismatch", "W1 context batch input items mismatch", cb.get("items"))
    require(cb.get("item_kinds") == tcb["expected_item_kinds"], "evidence_mismatch", "W1 context batch item kinds mismatch")
    require(cb.get("items_ok") == tcb["expected_items_ok"], "evidence_mismatch", "W1 context batch item ok flags mismatch")
    require(cb.get("complete") is True, "evidence_mismatch", "W1 context batch complete must be true")
    cb_limits = require_dict(cb.get("limits"), "evidence_mismatch", "W1 context batch limits")
    for key in ("complete", "successful_items", "failed_items", "items_requested", "items_processed", "skipped_items"):
        require(cb_limits.get(key) == tcb["limits"][key], "evidence_mismatch", f"W1 context batch limits.{key} mismatch")
    cbi = require_list(cb.get("items_response"), "evidence_mismatch", "W1 context batch items_response")
    require(len(cbi) == 2, "evidence_mismatch", "W1 context batch items_response count mismatch")
    cbfile = require_dict(cbi[0], "evidence_mismatch", "W1 context file item")
    require(cbfile.get("kind") == "file" and cbfile.get("ok") is True and cbfile.get("path") == tfw["path"] and cbfile.get("start_line") == tfw["returned_start_line"] and cbfile.get("end_line") == tfw["returned_end_line"] and cbfile.get("total_lines") == tfw["total_lines"] and cbfile.get("lines") == tfw["lines"], "evidence_mismatch", "W1 context file item evidence mismatch", cbfile)
    cbrefs = require_dict(cbi[1], "evidence_mismatch", "W1 context refs item")
    require(cbrefs.get("kind") == "refs" and cbrefs.get("ok") is True and cbrefs.get("complete") == tcb["expected_refs_complete"] and cbrefs.get("evidence_complete") == tcb["expected_refs_evidence_complete"] and cbrefs.get("next_cursor") is None and cbrefs.get("next_offset") is None, "evidence_mismatch", "W1 context refs item shape mismatch", cbrefs)
    require(cbrefs.get("references") == expected_refs, "evidence_mismatch", "W1 context refs item references mismatch frozen truth", cbrefs.get("references"))
    require(cb.get("matches_individual_and_direct") is True, "evidence_mismatch", "W1 context batch standalone/direct parity flag missing")
    require(obs.get("http_parity_ok") is True, "evidence_mismatch", "W1 direct HTTP parity flag missing")
    require(sdk_call_names(calls) == ["openxref_symbols_prefix", "openxref_symbols_location", "openxref_file", "openxref_refs", "openxref_refs", "openxref_refs", "openxref_context"], "evidence_mismatch", "W1 SDK call sequence mismatch", sdk_call_names(calls))
    require(all(not c["is_error"] for c in calls), "evidence_mismatch", "W1 unexpected SDK error")
    validate_all_pin_args(calls, pin_a, "W1")
    selected_id = obs["selected_symbol_id"]
    expected_calls = [
        {"snapshot_id": pin_a, "prefix": truth["prefix"]},
        {"snapshot_id": pin_a, "symbol_id": selected_id},
        {"snapshot_id": pin_a, "path": tloc["path"], "start_line": tfw["requested_start_line"], "end_line": tfw["requested_end_line"]},
        {"snapshot_id": pin_a, "symbol_id": selected_id, "limit": 1},
        {"snapshot_id": pin_a, "symbol_id": selected_id, "limit": 1, "cursor": p1["next_cursor"]},
        {"snapshot_id": pin_a, "symbol_id": selected_id, "limit": tcb["refs_limit"]},
        {"snapshot_id": pin_a, "items": expected_cb_items},
    ]
    for index, expected_args in enumerate(expected_calls):
        require_call_arguments(calls[index], expected_args, "W1", index)


def validate_w2(obs: dict[str, Any], truth: dict[str, Any], pin_a: str, pin_b: str, calls: list[dict[str, Any]]) -> None:
    require(obs.get("pin") == pin_a, "pin_mismatch", "W2 observed pin mismatch")
    require(obs.get("auto_selected") is False and obs.get("candidate_count") == 2, "evidence_mismatch", "W2 ambiguity classification shape mismatch")
    require(obs.get("candidate_identity") == truth["candidate_identity"], "evidence_mismatch", "W2 candidate identity mismatch")
    expected_locs = sorted([{k: loc[k] for k in ("path", "raw_line1", "raw_col1", "raw_end_line1", "raw_end_col1", "role", "start_byte", "end_byte")} for loc in truth["locations"]], key=lambda x: (x["path"], x["raw_line1"]))
    got_locs = require_list(obs.get("locations"), "evidence_mismatch", "W2 locations")
    stripped = [{k: loc.get(k) for k in ("path", "raw_line1", "raw_col1", "raw_end_line1", "raw_end_col1", "role", "start_byte", "end_byte")} for loc in got_locs]
    require(stripped == expected_locs, "evidence_mismatch", "W2 locations mismatch frozen truth", stripped)
    xr = require_dict(obs.get("xref_call"), "evidence_mismatch", "W2 xref_call")
    tx = truth["xref_call"]
    require(xr.get("path") == tx["path"] and xr.get("line0") == tx["line0"] and xr.get("character") == tx["character"], "evidence_mismatch", "W2 xref call point mismatch")
    require(xr.get("status") == "ambiguous" and xr.get("primary_symbol_id") is None and xr.get("candidate_count") == 2, "evidence_mismatch", "W2 xref ambiguous shape mismatch")
    require(xr.get("target_definitions") == sorted(tx["target_definitions"], key=lambda x: x["start_line0"]), "evidence_mismatch", "W2 xref target definitions mismatch")
    require(obs.get("classification") == "partial_ambiguous_l1", "evidence_mismatch", "W2 partial classification missing")
    require(obs.get("http_parity_ok") is True, "evidence_mismatch", "W2 HTTP parity flag missing")
    require(sdk_call_names(calls) == ["openxref_symbols_prefix", "openxref_symbols_location", "openxref_symbols_location", "openxref_xref"], "evidence_mismatch", "W2 SDK call sequence mismatch", sdk_call_names(calls))
    require(all(not c["is_error"] for c in calls), "evidence_mismatch", "W2 unexpected SDK error")
    validate_all_pin_args(calls, pin_a, "W2")
    require_call_arguments(calls[0], {"snapshot_id": pin_a, "prefix": truth["prefix"]}, "W2", 0)
    observed_loc_ids = []
    for index, loc in enumerate(got_locs):
        sid = require_int(loc.get("symbol_id"), "evidence_mismatch", f"W2 locations[{index}].symbol_id", minimum=1)
        observed_loc_ids.append(sid)
    require(len(set(observed_loc_ids)) == 2, "evidence_mismatch", "W2 observed location symbol_ids must be distinct", observed_loc_ids)
    for index in (1, 2):
        args = calls[index].get("arguments")
        require(isinstance(args, dict) and set(args.keys()) == {"snapshot_id", "symbol_id"} and args.get("snapshot_id") == pin_a and args.get("symbol_id") in observed_loc_ids, "evidence_mismatch", f"W2 SDK call[{index}] location arguments mismatch", args)
    require(calls[1]["arguments"]["symbol_id"] != calls[2]["arguments"]["symbol_id"], "evidence_mismatch", "W2 location calls must target two distinct selected symbol_ids")
    require_call_arguments(calls[3], {"snapshot_id": pin_a, "path": tx["path"], "line": tx["line0"], "character": tx["character"]}, "W2", 3)


def validate_w3(obs: dict[str, Any], truth: dict[str, Any], pin_a: str, pin_b: str, calls: list[dict[str, Any]]) -> None:
    require(obs.get("pin") == pin_a, "pin_mismatch", "W3 observed pin mismatch")
    search = require_dict(obs.get("search"), "evidence_mismatch", "W3 search")
    ts = truth["search"]
    require(search.get("q") == ts["q"] and search.get("limit") == ts["limit"], "evidence_mismatch", "W3 search query/limit mismatch")
    require(search.get("complete") is True and search.get("truncated") is False and search.get("next_offset") is None, "evidence_mismatch", "W3 search completeness mismatch")
    require(search.get("hits") == ts["hits"], "evidence_mismatch", "W3 search hits mismatch raw-git oracle")
    require(search.get("hits_sha256") == ts["hits_sha256"] and sha256_json(search.get("hits")) == ts["hits_sha256"], "evidence_mismatch", "W3 search hits sha mismatch")
    ctx = require_dict(obs.get("context"), "evidence_mismatch", "W3 context")
    tc = truth["context"]
    expected_inputs = [
        {"kind": "file", "path": tc["items"][0]["path"], "start_line": tc["items"][0]["start_line"], "end_line": tc["items"][0]["end_line"]},
        {"kind": "xref", "path": tc["items"][1]["path"], "line": tc["items"][1]["line"], "character": tc["items"][1]["character"]},
    ]
    require(ctx.get("items") == expected_inputs, "evidence_mismatch", "W3 context input items mismatch", ctx.get("items"))
    limits = require_dict(ctx.get("limits"), "evidence_mismatch", "W3 context limits")
    for key in ("complete", "successful_items", "failed_items", "items_requested", "items_processed", "skipped_items"):
        require(limits.get(key) == tc["limits"][key], "evidence_mismatch", f"W3 context limits.{key} mismatch")
    ir = require_list(ctx.get("items_response"), "evidence_mismatch", "W3 context items_response")
    require(len(ir) == 2, "evidence_mismatch", "W3 context items_response count mismatch")
    require(ir[0].get("kind") == "file" and ir[0].get("ok") is True, "evidence_mismatch", "W3 context file item shape mismatch")
    file_data = require_dict(ir[0].get("data"), "evidence_mismatch", "W3 context file data")
    require(file_data.get("lines") == tc["items"][0]["expected_lines"] and file_data.get("total_lines") == tc["items"][0]["expected_total_lines"], "evidence_mismatch", "W3 context file data mismatch")
    require(ir[1].get("kind") == "xref" and ir[1].get("ok") is True, "evidence_mismatch", "W3 context xref item shape mismatch")
    xref_data = require_dict(ir[1].get("data"), "evidence_mismatch", "W3 context xref data")
    require(xref_data.get("status") == tc["items"][1]["expected_status"] and xref_data.get("via_reference") == tc["items"][1]["expected_via_reference"], "evidence_mismatch", "W3 context xref status mismatch")
    d = require_dict(xref_data.get("targets", [{}])[0].get("definition"), "evidence_mismatch", "W3 context xref definition")
    ed = tc["items"][1]["expected_definition"]
    require(d.get("path") == ed["path"] and d.get("start_line") == ed["start_line0"] and d.get("start_character") == ed["start_character"] and d.get("end_character") == ed["end_character"] and d.get("start_byte") == ed["start_byte"] and d.get("end_byte") == ed["end_byte"] and d.get("role") == ed["role"] and d.get("origins") == ed["origins"], "evidence_mismatch", "W3 context xref definition mismatch", d)
    require(ctx.get("matches_individual_and_direct") is True and obs.get("http_parity_ok") is True, "evidence_mismatch", "W3 individual/direct parity flags missing")
    require(sdk_call_names(calls) == ["openxref_search", "openxref_file", "openxref_xref", "openxref_context"], "evidence_mismatch", "W3 SDK call sequence mismatch", sdk_call_names(calls))
    require(all(not c["is_error"] for c in calls), "evidence_mismatch", "W3 unexpected SDK error")
    validate_all_pin_args(calls, pin_a, "W3")
    expected_calls = [
        {"snapshot_id": pin_a, "q": ts["q"], "limit": ts["limit"]},
        {"snapshot_id": pin_a, "path": tc["items"][0]["path"], "start_line": tc["items"][0]["start_line"], "end_line": tc["items"][0]["end_line"]},
        {"snapshot_id": pin_a, "path": tc["items"][1]["path"], "line": tc["items"][1]["line"], "character": tc["items"][1]["character"]},
        {"snapshot_id": pin_a, "items": expected_inputs},
    ]
    for index, expected_args in enumerate(expected_calls):
        require_call_arguments(calls[index], expected_args, "W3", index)


def validate_w4(obs: dict[str, Any], truth: dict[str, Any], pin_a: str, pin_b: str, calls: list[dict[str, Any]]) -> None:
    require(obs.get("pin") == pin_a, "pin_mismatch", "W4 observed pin mismatch")
    require(obs.get("target_symbol") == truth["target_symbol"] and obs.get("direction") == "outgoing" and obs.get("limit") == 20, "evidence_mismatch", "W4 relationship request identity mismatch")
    require_int(obs.get("selected_symbol_id"), "evidence_mismatch", "W4 selected_symbol_id", minimum=1)
    require(obs.get("edges") == [] and obs.get("truncated") is False and obs.get("complete") is True, "evidence_mismatch", "W4 stored relationships must be empty/complete on L1-only slice")
    require(obs.get("coverage") == truth["coverage"], "evidence_mismatch", "W4 L1-only coverage mismatch")
    require(obs.get("semantic_relationships_scope") == "unknown_l1_only_no_scip_not_claimed", "evidence_mismatch", "W4 semantic relationship unknown scope must be explicit and unclaimed")
    require(obs.get("context_relationships_item_matches") is True and obs.get("http_parity_ok") is True, "evidence_mismatch", "W4 context/HTTP parity flags missing")
    require(sdk_call_names(calls) == ["openxref_symbols_prefix", "openxref_relationships", "openxref_context"], "evidence_mismatch", "W4 SDK call sequence mismatch", sdk_call_names(calls))
    require(all(not c["is_error"] for c in calls), "evidence_mismatch", "W4 unexpected SDK error")
    validate_all_pin_args(calls, pin_a, "W4")
    selected_id = obs["selected_symbol_id"]
    require_call_arguments(calls[0], {"snapshot_id": pin_a, "prefix": truth["target_symbol"]}, "W4", 0)
    require_call_arguments(calls[1], {"snapshot_id": pin_a, "symbol_id": selected_id, "direction": truth["direction"], "limit": truth["limit"]}, "W4", 1)
    require_call_arguments(calls[2], {"snapshot_id": pin_a, "items": [{"kind": "relationships", "symbol_id": selected_id, "direction": truth["direction"], "limit": truth["limit"]}]}, "W4", 2)


def validate_w5(obs: dict[str, Any], truth: dict[str, Any], pin_a: str, pin_b: str, calls: list[dict[str, Any]]) -> None:
    require(obs.get("pin") == pin_a, "pin_mismatch", "W5 observed pin mismatch")
    search = require_dict(obs.get("search"), "evidence_mismatch", "W5 search")
    require(search == {"q": truth["search"]["q"], "limit": truth["search"]["limit"], "hits": [], "complete": True, "truncated": False, "next_offset": None}, "evidence_mismatch", "W5 no-hit search mismatch", search)
    prefix = require_dict(obs.get("prefix"), "evidence_mismatch", "W5 prefix")
    require(prefix == {"prefix": truth["prefix"]["prefix"], "limit": truth["prefix"]["limit"], "entries": [], "truncated": False}, "evidence_mismatch", "W5 empty prefix mismatch", prefix)
    xr = require_dict(obs.get("xref_unresolved"), "evidence_mismatch", "W5 xref_unresolved")
    tx = truth["xref_unresolved"]
    require(xr == {"path": tx["path"], "line0": tx["line0"], "character": tx["character"], "status": "unresolved", "primary_symbol_id": None, "targets": [], "via_reference": False}, "evidence_mismatch", "W5 unresolved xref mismatch", xr)
    require(obs.get("http_parity_ok") is True, "evidence_mismatch", "W5 HTTP parity flag missing")
    require(sdk_call_names(calls) == ["openxref_search", "openxref_symbols_prefix", "openxref_xref"], "evidence_mismatch", "W5 SDK call sequence mismatch", sdk_call_names(calls))
    require(all(not c["is_error"] for c in calls), "evidence_mismatch", "W5 unexpected SDK error")
    validate_all_pin_args(calls, pin_a, "W5")
    require_call_arguments(calls[0], {"snapshot_id": pin_a, "q": truth["search"]["q"], "limit": truth["search"]["limit"]}, "W5", 0)
    require_call_arguments(calls[1], {"snapshot_id": pin_a, "prefix": truth["prefix"]["prefix"], "limit": truth["prefix"]["limit"]}, "W5", 1)
    require_call_arguments(calls[2], {"snapshot_id": pin_a, "path": tx["path"], "line": tx["line0"], "character": tx["character"]}, "W5", 2)


def validate_w6(obs: dict[str, Any], truth: dict[str, Any], pin_a: str, pin_b: str, calls: list[dict[str, Any]]) -> None:
    require(obs.get("pin") == pin_a, "pin_mismatch", "W6 observed pin mismatch")
    require(obs.get("auto_selected") is False and obs.get("candidate_count") == 2, "evidence_mismatch", "W6 candidate shape mismatch")
    expected_locs = sorted([{k: loc[k] for k in ("path", "raw_line1", "raw_col1", "raw_end_line1", "raw_end_col1", "role", "start_byte", "end_byte")} for loc in truth["locations"]], key=lambda x: (x["path"], x["raw_line1"]))
    got = require_list(obs.get("locations"), "evidence_mismatch", "W6 locations")
    stripped = [{k: loc.get(k) for k in ("path", "raw_line1", "raw_col1", "raw_end_line1", "raw_end_col1", "role", "start_byte", "end_byte")} for loc in got]
    require(stripped == expected_locs, "evidence_mismatch", "W6 locations mismatch", stripped)
    refs = require_dict(obs.get("refs_by_role"), "evidence_mismatch", "W6 refs_by_role")
    exp_def = truth["refs_by_role"]["definition"]
    exp_decl = truth["refs_by_role"]["declaration"]
    require(refs.get("definition") == {"complete": exp_def["complete"], "references": exp_def["references"]}, "evidence_mismatch", "W6 definition refs must be empty complete", refs.get("definition"))
    exp_decl_refs = [expected_ref_from_truth(r) for r in exp_decl["references"]]
    require(refs.get("declaration") == {"complete": exp_decl["complete"], "references": exp_decl_refs}, "evidence_mismatch", "W6 declaration refs mismatch", refs.get("declaration"))
    xr = require_dict(obs.get("xref_call"), "evidence_mismatch", "W6 xref_call")
    tx = truth["xref_call"]
    require(xr.get("path") == tx["path"] and xr.get("line0") == tx["line0"] and xr.get("character") == tx["character"], "evidence_mismatch", "W6 xref call point mismatch")
    require(xr.get("status") == tx["status"] and xr.get("via_reference") == tx["via_reference"] and xr.get("definition_is_null") is True, "evidence_mismatch", "W6 xref declaration-only shape mismatch")
    target = require_dict(xr.get("target"), "evidence_mismatch", "W6 xref target")
    tt = tx["target"]
    require(target.get("path") == tt["path"] and target.get("start_line") == tt["start_line0"] and target.get("start_character") == tt["start_character"] and target.get("end_line") == tt["end_line0"] and target.get("end_character") == tt["end_character"] and target.get("start_byte") == tt["start_byte"] and target.get("end_byte") == tt["end_byte"] and target.get("role") == tt["role"] and target.get("origins") == tt["origins"], "evidence_mismatch", "W6 xref target mismatch", target)
    require(obs.get("classification") == "partial_declaration_definition_l1_gap", "evidence_mismatch", "W6 partial classification missing")
    require(obs.get("http_parity_ok") is True, "evidence_mismatch", "W6 HTTP parity flag missing")
    require(sdk_call_names(calls) == ["openxref_symbols_prefix", "openxref_symbols_location", "openxref_refs", "openxref_symbols_location", "openxref_refs", "openxref_xref"], "evidence_mismatch", "W6 SDK call sequence mismatch", sdk_call_names(calls))
    require(all(not c["is_error"] for c in calls), "evidence_mismatch", "W6 unexpected SDK error")
    validate_all_pin_args(calls, pin_a, "W6")
    require_call_arguments(calls[0], {"snapshot_id": pin_a, "prefix": truth["prefix"]}, "W6", 0)
    loc_by_sid = {}
    for index, loc in enumerate(got):
        sid = require_int(loc.get("symbol_id"), "evidence_mismatch", f"W6 locations[{index}].symbol_id", minimum=1)
        require(sid not in loc_by_sid, "evidence_mismatch", "W6 duplicate location symbol_id", sid)
        loc_by_sid[sid] = loc
    require(len(loc_by_sid) == 2, "evidence_mismatch", "W6 observed location symbol_ids must be two distinct entries", sorted(loc_by_sid))
    refs_call_pairs = [(1, 2), (3, 4)]
    used_sids = []
    for loc_index, refs_index in refs_call_pairs:
        loc_args = calls[loc_index].get("arguments")
        require(isinstance(loc_args, dict) and set(loc_args.keys()) == {"snapshot_id", "symbol_id"} and loc_args.get("snapshot_id") == pin_a and loc_args.get("symbol_id") in loc_by_sid, "evidence_mismatch", f"W6 SDK call[{loc_index}] location arguments mismatch", loc_args)
        sid = loc_args["symbol_id"]
        used_sids.append(sid)
        refs_args = calls[refs_index].get("arguments")
        require(isinstance(refs_args, dict) and set(refs_args.keys()) == {"snapshot_id", "symbol_id", "limit"} and refs_args.get("snapshot_id") == pin_a and refs_args.get("symbol_id") == sid and refs_args.get("limit") == 20, "evidence_mismatch", f"W6 SDK call[{refs_index}] refs arguments mismatch", refs_args)
    require(len(set(used_sids)) == 2, "evidence_mismatch", "W6 location calls must target two distinct selected symbol_ids", used_sids)
    require(set(refs.keys()) == {loc_by_sid[sid]["role"] for sid in used_sids}, "evidence_mismatch", "W6 refs_by_role keys must match observed location roles", list(refs.keys()))
    require_call_arguments(calls[5], {"snapshot_id": pin_a, "path": tx["path"], "line": tx["line0"], "character": tx["character"]}, "W6", 5)


def validate_w7(obs: dict[str, Any], truth: dict[str, Any], pin_a: str, pin_b: str, calls: list[dict[str, Any]]) -> None:
    require(obs.get("pin_a") == pin_a and obs.get("pin_b") == pin_b and pin_a != pin_b, "pin_mismatch", "W7 generation pins mismatch")
    wrong_calls = require_list(obs.get("wrong_pin_calls"), "evidence_mismatch", "W7 wrong_pin_calls")
    require(len(wrong_calls) == len(truth["wrong_pin_calls"]), "evidence_mismatch", "W7 wrong-pin call count mismatch")
    for i, spec in enumerate(truth["wrong_pin_calls"]):
        wc = require_dict(wrong_calls[i], "evidence_mismatch", f"W7 wrong_pin_calls[{i}]")
        require(wc.get("tool") == spec["tool"] and wc.get("arguments") == spec["arguments"], "evidence_mismatch", "W7 wrong-pin call identity mismatch", wc)
        require(wc.get("code") == truth["wrong_pin_error"]["code"] and wc.get("retryable") is False and wc.get("http_status") == 409 and wc.get("has_response_data") is False, "evidence_mismatch", "W7 wrong-pin typed error mismatch", wc)
        require(isinstance(wc.get("hint"), str) and "re-pin" in wc["hint"], "evidence_mismatch", "W7 wrong-pin re-pin hint missing")
    dirty = require_dict(obs.get("dirty_fair_window"), "evidence_mismatch", "W7 dirty_fair_window")
    tdfw = truth["dirty_fair_window"]
    require(dirty.get("path") == "kernel/sched/fair.c" and dirty.get("start_line") == tdfw["requested_start_line"] and dirty.get("end_line") == tdfw["requested_end_line"], "evidence_mismatch", "W7 dirty fair window bounds mismatch", dirty)
    for key in ("total_lines", "lines", "complete", "truncated"):
        require(dirty.get(key) == tdfw[key], "evidence_mismatch", f"W7 dirty_fair_window.{key} mismatch")
    require(dirty.get("dirty_marker_absent") is True, "evidence_mismatch", "W7 dirty_fair_window.dirty_marker_absent must be true")
    require(truth["dirty_literal"] not in "\n".join(dirty.get("lines", [])), "evidence_mismatch", "W7 dirty marker leaked into pinned fair window")
    ds = require_dict(obs.get("dirty_search"), "evidence_mismatch", "W7 dirty_search")
    require(ds == {"q": truth["dirty_search"]["q"], "limit": truth["dirty_search"]["limit"], "hits": [], "complete": True, "truncated": False}, "evidence_mismatch", "W7 dirty search mismatch", ds)
    df = require_dict(obs.get("dirty_untracked_file"), "evidence_mismatch", "W7 dirty untracked file")
    require(df.get("path") == truth["dirty_untracked_path"] and df.get("code") == "not_found" and df.get("http_status") == 404 and df.get("retryable") is False, "evidence_mismatch", "W7 dirty untracked file mismatch", df)
    gb = require_dict(obs.get("generation_b"), "evidence_mismatch", "W7 generation_b")
    tgb = truth["generation_b"]
    require(gb.get("pin_a") == pin_a and gb.get("pin_b") == pin_b and gb.get("pins_differ") is True, "pin_mismatch", "W7 generation B pins mismatch")
    require(gb.get("search") == {"q": tgb["search"]["q"], "limit": tgb["search"]["limit"], "hits": tgb["search"]["hits"], "complete": True, "truncated": False}, "evidence_mismatch", "W7 generation B search mismatch")
    fw = require_dict(gb.get("file_window"), "evidence_mismatch", "W7 generation B file window")
    for key in ("path", "start_line", "end_line", "total_lines", "lines"):
        require(fw.get(key) == tgb["file_window"][key], "evidence_mismatch", f"W7 generation B file_window.{key} mismatch")
    require(gb.get("a_search_rt_hits") == 0 and gb.get("a_file_rt_error_code") == "not_found" and gb.get("b_pin_on_a_code") == "snapshot_mismatch" and gb.get("a_pin_on_b_code") == "snapshot_mismatch", "evidence_mismatch", "W7 generation isolation negative controls mismatch", gb)
    require(obs.get("http_parity_ok") is True, "evidence_mismatch", "W7 HTTP parity flag missing")
    require(len(calls) == 11, "evidence_mismatch", "W7 SDK call count mismatch")
    expected_call_sequence = [
        "openxref_search",
        "openxref_refs",
        "openxref_file",
        "openxref_search",
        "openxref_file",
        "openxref_search",
        "openxref_file",
        "openxref_file",
        "openxref_search",
        "openxref_file",
        "openxref_search",
    ]
    require(sdk_call_names(calls) == expected_call_sequence, "evidence_mismatch", "W7 SDK call sequence mismatch", sdk_call_names(calls))
    # All calls must carry an explicit pin in arguments (no implicit pin fill).
    for c in calls:
        require("snapshot_id" in c["arguments"], "pin_mismatch", "W7 SDK call missing explicit snapshot_id", c["name"])
    expected_pins = {pin_a, pin_b, truth["wrong_pin"]}
    validate_all_pin_args(calls, pin_a, "W7", allow_pins=expected_pins)
    expected_calls = [
        truth["wrong_pin_calls"][0]["arguments"],
        truth["wrong_pin_calls"][1]["arguments"],
        {"snapshot_id": pin_a, "path": "kernel/sched/fair.c", "start_line": tdfw["requested_start_line"], "end_line": tdfw["requested_end_line"]},
        {"snapshot_id": pin_a, "q": truth["dirty_search"]["q"], "limit": truth["dirty_search"]["limit"]},
        {"snapshot_id": pin_a, "path": truth["dirty_untracked_path"]},
        {"snapshot_id": pin_a, "q": tgb["search"]["q"], "limit": tgb["search"]["limit"]},
        {"snapshot_id": pin_a, "path": tgb["extra_real_file"]["path"]},
        {"snapshot_id": pin_b, "path": "kernel/sched/fair.c", "start_line": 0, "end_line": 5},
        {"snapshot_id": pin_b, "q": tgb["search"]["q"], "limit": tgb["search"]["limit"]},
        {"snapshot_id": pin_b, "path": tgb["file_window"]["path"], "start_line": tgb["file_window"]["start_line"], "end_line": tgb["file_window"]["end_line"]},
        {"snapshot_id": pin_a, "q": "detach_tasks", "limit": 10},
    ]
    for index, expected_args in enumerate(expected_calls):
        require_call_arguments(calls[index], expected_args, "W7", index)
    # Wrong-pin calls on A are exactly the two frozen wrong-pin calls with 409 metadata.
    wrong_pin_sdk = [c for c in calls if c["arguments"].get("snapshot_id") == truth["wrong_pin"]]
    require(len(wrong_pin_sdk) == 2 and all(c["is_error"] and c["http_status"] == 409 and c["error_code"] == "snapshot_mismatch" for c in wrong_pin_sdk), "evidence_mismatch", "W7 wrong-pin SDK calls mismatch", wrong_pin_sdk)
    # Error call under genB pin on server A / genA pin on server B.
    b_pin_on_a = [c for c in calls if c["arguments"].get("snapshot_id") == pin_b and c["name"] == "openxref_file" and c["is_error"]]
    require(len(b_pin_on_a) == 1 and b_pin_on_a[0]["http_status"] == 409 and b_pin_on_a[0]["error_code"] == "snapshot_mismatch", "evidence_mismatch", "W7 B-pin-on-A SDK call mismatch", b_pin_on_a)
    b_pin_on_b = [c for c in calls[8:] if c["arguments"].get("snapshot_id") == pin_b]
    require(len(b_pin_on_b) == 2 and all(not c["is_error"] for c in b_pin_on_b), "evidence_mismatch", "W7 generation B SDK calls mismatch", b_pin_on_b)
    a_pin_on_b = [c for c in calls if c["name"] == "openxref_search" and c["arguments"].get("snapshot_id") == pin_a and c["arguments"].get("q") == "detach_tasks"]
    require(len(a_pin_on_b) == 1 and a_pin_on_b[0]["is_error"] and a_pin_on_b[0]["http_status"] == 409 and a_pin_on_b[0]["error_code"] == "snapshot_mismatch", "evidence_mismatch", "W7 A-pin-on-B SDK call mismatch", a_pin_on_b)


TASK_VALIDATORS = {
    "prefix_location_file_refs_chain": validate_w1,
    "ambiguous_conditional_definitions": validate_w2,
    "full_text_search_and_context_batch": validate_w3,
    "stored_relationships_l1_absence": validate_w4,
    "no_hit_unresolved_and_prefix_empty": validate_w5,
    "declaration_definition_l1_gap": validate_w6,
    "wrong_pin_dirty_and_generation_isolation": validate_w7,
}


def verify_report(report: Any, tasks_doc: dict[str, Any], corpus_manifest: dict[str, Any]) -> dict[str, Any]:
    validate_manifest(tasks_doc, corpus_manifest)
    report = require_dict(report, "schema_error", "report")
    require(report.get("schema") == REPORT_SCHEMA, "schema_error", "unexpected report schema", report.get("schema"))
    require(report.get("ok") is True and report.get("status") == "success", "report_not_success", "report is not a successful benchmark run", {"ok": report.get("ok"), "status": report.get("status"), "error": report.get("error")})
    bench = require_dict(report.get("benchmark"), "schema_error", "benchmark")
    require(bench.get("script") == "tools/bench-mcp-real-project.py", "schema_error", "unexpected benchmark script")
    require(bench.get("tasks_manifest") == "tools/real-project-mcp-workflow.tasks.json", "schema_error", "unexpected tasks_manifest path")
    require(isinstance(bench.get("transport"), str) and "official MCP Python SDK" in bench["transport"] and "stdio_client" in bench["transport"], "schema_error", "transport must be official MCP Python SDK stdio")
    repeats = require_int(bench.get("repeats"), "aggregate_mismatch", "benchmark.repeats", minimum=3)
    warmup = require_int(bench.get("warmup"), "aggregate_mismatch", "benchmark.warmup", minimum=0)
    require(isinstance(bench.get("python"), str) and isinstance(bench.get("platform"), str), "schema_error", "benchmark python/platform missing")
    lat = bench.get("latency_definition")
    require(
        isinstance(lat, str)
        and "official SDK/stdio transport overhead" in lat
        and "excludes direct HTTP validation" in lat
        and "Diagnostic only" in lat
        and "not production SLO" in lat,
        "schema_error",
        "latency definition must state SDK/stdio inclusion, direct HTTP exclusion and non-SLO diagnostic scope",
    )
    metric_defs = require_dict(bench.get("metric_definitions"), "schema_error", "benchmark.metric_definitions")
    for key in ("sdk_call_count", "http", "mcp_protocol_bytes", "effective_data_bytes", "validation_http"):
        require(isinstance(metric_defs.get(key), str) and metric_defs[key], "schema_error", f"metric definition missing: {key}")
    require("not a token count" in metric_defs["effective_data_bytes"], "schema_error", "effective_data_bytes must state it is not a token count")
    require("excluded from task HTTP totals" in metric_defs["http"] and "excluded from task_ms" in metric_defs["validation_http"], "schema_error", "HTTP/validation accounting boundary missing")
    require("excludes initialize/initialized handshake" in metric_defs["mcp_protocol_bytes"], "schema_error", "protocol byte boundary missing")
    taxonomy = require_dict(bench.get("classification_taxonomy"), "schema_error", "benchmark.classification_taxonomy")
    for key in ("correct", "partial", "missing", "extra", "unknown"):
        require(isinstance(taxonomy.get(key), str) and taxonomy[key], "schema_error", f"classification taxonomy missing: {key}")
    sdk = require_dict(report.get("sdk"), "sdk_mismatch", "report.sdk")
    require(sdk.get("distribution") == "mcp" and sdk.get("version") == "1.27.0" and sdk.get("expected_version") == "1.27.0", "sdk_mismatch", "official MCP SDK 1.27.0 required", sdk)
    require(isinstance(sdk.get("requirements_sha256"), str) and len(sdk["requirements_sha256"]) == 64, "sdk_mismatch", "SDK requirements lock hash missing")
    require(isinstance(sdk.get("negotiated_protocol_version"), str) and sdk["negotiated_protocol_version"], "sdk_mismatch", "SDK negotiated protocol version missing")
    require(isinstance(sdk.get("stdio_wrapper"), str) and "stdio-tee" in sdk["stdio_wrapper"], "sdk_mismatch", "stdio protocol byte wrapper missing")
    locked = require_dict(sdk.get("locked_dependencies"), "sdk_mismatch", "sdk.locked_dependencies")
    require(locked.get("mcp") == "1.27.0", "sdk_mismatch", "locked mcp dependency mismatch")
    # A single fixed binary serves both SDK sessions: A/B must expose the same
    # exact inventory, and that inventory is bound to the binary build commit:
    # the known frozen #160/#161 baseline binary 8dfdec5 exposes ten tools;
    # the #163 baseline 73e9e06 exposes eleven (adds openxref_file_find);
    # the #165 baseline 2ebdf92 exposes twelve (adds openxref_file_blame);
    # the #167 baseline 904bed8 (and its implementation commit c52a390)
    # exposes thirteen (adds openxref_file_history);
    # the #170 baseline d9ad404 (and its implementation commit cf28c0f)
    # exposes fourteen (adds openxref_file_diff);
    # the #174 implementation commit 27f9d01 exposes fifteen
    # (adds openxref_directory_history);
    # both #176 implementation/fix commits 333fcda and 5773a8c expose sixteen
    # (adds openxref_file_history_pages);
    # the #178 implementation commit 3a1bd3f exposes seventeen
    # (adds openxref_directory_history_pages);
    # the six known #245 implementation/fix/final commits (0d87b5e, 97e6166,
    # 5d04209, 57087a6, 1675d6f, c93ee32) expose eighteen
    # (adds openxref_search_ast only);
    # the four known #247 commits (1357a56, f37cc1a, b8a0a7d, 1c1ce90) expose
    # nineteen (adds openxref_include only);
    # the nine known #249/#248/#250 commits expose twenty
    # (adds openxref_file_symbols only);
    # the five known #251/#252 commits (b53e0c8, 00fce2e, b6c4160, 39ea334,
    # c68ce93) expose twenty-one (adds openxref_symbols_substring only);
    # the known #253 22-tool clean commits expose twenty-two
    # (adds openxref_files_basename only; no openxref_symbol_details);
    # the known #289/#293/#294/#295 23-tool clean commits expose twenty-three
    # (adds openxref_symbol_details only; no openxref_relationship_neighborhood);
    # the known #296 clean commits expose twenty-four
    # (adds openxref_relationship_neighborhood only; no openxref_mount_file_diff);
    # the known #297/#298 clean commits expose twenty-five
    # (adds openxref_mount_file_diff only; no openxref_mount_file_blame);
    # the known #299/#300 clean commits expose twenty-six
    # (adds openxref_mount_file_blame only; no openxref_mount_file_history);
    # the known #301..#315 clean commits expose twenty-seven
    # (adds openxref_mount_file_history only; no openxref_search_literal);
    # the known #316..#319 clean commits expose twenty-eight
    # (adds openxref_search_literal only; no openxref_symbols_prefix_pages);
    # every other current clean binary exposes twenty-nine
    # (adds openxref_symbols_prefix_pages).
    early_binary = require_dict(report.get("binary"), "binary_invalid", "report.binary")
    early_build = require_dict(early_binary.get("build_info"), "binary_invalid", "binary.build_info")
    binary_build_commit = early_build.get("commit")
    require(
        isinstance(binary_build_commit, str)
        and re.fullmatch(r"[0-9a-f]{40}", binary_build_commit) is not None,
        "binary_invalid",
        "binary build commit must be 40 hex",
    )
    if binary_build_commit == HISTORICAL_BASELINE_COMMIT:
        expected_inventory = HISTORICAL_TOOL_NAMES
    elif binary_build_commit == ELEVEN_TOOL_BASELINE_COMMIT:
        expected_inventory = ELEVEN_TOOL_NAMES
    elif binary_build_commit == TWELVE_TOOL_BASELINE_COMMIT:
        expected_inventory = TWELVE_TOOL_NAMES
    elif binary_build_commit in (
        THIRTEEN_TOOL_BASELINE_COMMIT,
        EARLY_THIRTEEN_TOOL_BASELINE_COMMIT,
    ):
        expected_inventory = THIRTEEN_TOOL_NAMES
    elif binary_build_commit in (
        FOURTEEN_TOOL_BASELINE_COMMIT,
        EARLY_FOURTEEN_TOOL_BASELINE_COMMIT,
    ):
        expected_inventory = FOURTEEN_TOOL_NAMES
    elif binary_build_commit == FIFTEEN_TOOL_BASELINE_COMMIT:
        expected_inventory = FIFTEEN_TOOL_NAMES
    elif binary_build_commit in SIXTEEN_TOOL_BASELINE_COMMITS:
        expected_inventory = SIXTEEN_TOOL_NAMES
    elif binary_build_commit in SEVENTEEN_TOOL_BASELINE_COMMITS:
        expected_inventory = SEVENTEEN_TOOL_NAMES
    elif binary_build_commit in EIGHTEEN_TOOL_BASELINE_COMMITS:
        expected_inventory = EIGHTEEN_TOOL_NAMES
    elif binary_build_commit in NINETEEN_TOOL_BASELINE_COMMITS:
        expected_inventory = NINETEEN_TOOL_NAMES
    elif binary_build_commit in TWENTY_TOOL_BASELINE_COMMITS:
        expected_inventory = TWENTY_TOOL_NAMES
    elif binary_build_commit in TWENTY_ONE_TOOL_BASELINE_COMMITS:
        expected_inventory = TWENTY_ONE_TOOL_NAMES
    elif binary_build_commit in TWENTY_TWO_TOOL_BASELINE_COMMITS:
        expected_inventory = TWENTY_TWO_TOOL_NAMES
    elif binary_build_commit in TWENTY_THREE_TOOL_BASELINE_COMMITS:
        expected_inventory = TWENTY_THREE_TOOL_NAMES
    elif binary_build_commit in TWENTY_FOUR_TOOL_BASELINE_COMMITS:
        expected_inventory = TWENTY_FOUR_TOOL_NAMES
    elif binary_build_commit in TWENTY_FIVE_TOOL_BASELINE_COMMITS:
        expected_inventory = TWENTY_FIVE_TOOL_NAMES
    elif binary_build_commit in TWENTY_SIX_TOOL_BASELINE_COMMITS:
        expected_inventory = TWENTY_SIX_TOOL_NAMES
    elif binary_build_commit in TWENTY_SEVEN_TOOL_BASELINE_COMMITS:
        expected_inventory = TWENTY_SEVEN_TOOL_NAMES
    elif binary_build_commit in TWENTY_EIGHT_TOOL_BASELINE_COMMITS:
        expected_inventory = TWENTY_EIGHT_TOOL_NAMES
    else:
        expected_inventory = CURRENT_TOOL_NAMES
    expected_inventory_count = len(expected_inventory)
    inventory_profile = {
        10: "historical ten (#160/#161 baseline)",
        11: "historical eleven (#163 baseline)",
        12: "historical twelve (#165 baseline)",
        13: "historical thirteen (#167 baseline)",
        14: "historical fourteen (#170 baseline)",
        15: "historical fifteen (#174 baseline)",
        16: "historical sixteen (#176 baseline)",
        17: "historical seventeen (#178 baseline)",
        18: "historical eighteen (#245 baseline)",
        19: "historical nineteen (#247 baseline)",
        20: "historical twenty (#249 baseline)",
        21: "historical twenty-one (#251 baseline)",
        22: "historical twenty-two (#253 baseline)",
        23: "historical twenty-three (#289 baseline)",
        24: "historical twenty-four (#296 baseline)",
        25: "historical twenty-five (#297/#298 baseline)",
        26: "historical twenty-six (#299 baseline)",
        27: "historical twenty-seven (#301..#315 baseline)",
        28: "historical twenty-eight (#316..#319 baseline)",
        29: "current twenty-nine (#320)",
    }[expected_inventory_count]
    setup = require_dict(sdk.get("session_setup"), "sdk_mismatch", "sdk.session_setup")
    inventories: dict[str, list[str]] = {}
    for side in ("a", "b"):
        ss = require_dict(setup.get(side), "sdk_mismatch", f"sdk.session_setup.{side}")
        listed_tools = ss.get("tools_listed")
        listed_names = ss.get("tool_names")
        require(
            listed_tools == expected_inventory_count and listed_names == expected_inventory,
            "sdk_mismatch",
            f"sdk.session_setup.{side}: fixed binary build commit requires the exact {inventory_profile} OpenXref tool inventory",
            {
                "binary_build_commit": binary_build_commit,
                "expected_tools_listed": expected_inventory_count,
                "tools_listed": listed_tools,
                "tool_names": listed_names,
            },
        )
        require(isinstance(listed_names, list), "sdk_mismatch", f"sdk.session_setup.{side}: tool_names invalid")
        inventories[side] = list(listed_names)
        require(ss.get("http_requests") == 0 and ss.get("excluded_from_task_metrics") is True, "sdk_mismatch", f"sdk.session_setup.{side}: setup must issue no backend HTTP and be excluded from task metrics")
        for key in ("initialize_protocol_request_bytes", "initialize_protocol_response_bytes", "tools_list_protocol_request_bytes", "tools_list_protocol_response_bytes"):
            require_int(ss.get(key), "sdk_mismatch", f"sdk.session_setup.{side}.{key}", minimum=1)
        require(isinstance(ss.get("note"), str) and "excluded from per-task" in ss["note"], "sdk_mismatch", f"sdk.session_setup.{side}: exclusion note missing")
    require(
        inventories["a"] == inventories["b"]
        and setup["a"].get("tools_listed") == setup["b"].get("tools_listed"),
        "sdk_mismatch",
        "same fixed binary SDK sessions A/B must expose the same exact tool inventory",
        {"a": setup["a"].get("tool_names"), "b": setup["b"].get("tool_names")},
    )

    corpus = require_dict(report.get("corpus"), "corpus_mismatch", "report.corpus")
    for key in ("repository", "upstream_url", "tag", "commit", "digest_sha256", "file_count", "total_bytes"):
        require(corpus.get(key) == tasks_doc["corpus"].get(key), "corpus_mismatch", f"report corpus.{key} mismatch")
    require(corpus.get("slice_paths") == [e["path"] for e in corpus_manifest["corpus"]["files"]], "corpus_mismatch", "report slice paths mismatch")
    require(corpus.get("language_coverage") == tasks_doc["corpus"]["language_coverage"], "corpus_mismatch", "report language coverage mismatch")
    require(corpus.get("source_manifest") == tasks_doc["corpus"]["source_manifest"], "corpus_mismatch", "report source manifest reference mismatch")
    require(corpus.get("generation_b_extra_file") == tasks_doc["corpus"]["generation_b_extra_file"], "corpus_mismatch", "report generation B rt.c metadata mismatch")
    require(corpus.get("truth_method") == tasks_doc["corpus"]["truth_method"] and corpus.get("boundary") == tasks_doc["corpus"]["boundary"], "corpus_mismatch", "report truth method/boundary mismatch")
    capture = require_dict(corpus.get("capture"), "corpus_mismatch", "report corpus.capture")
    for gen in ("generation_a", "generation_b"):
        g = require_dict(capture.get(gen), "corpus_mismatch", f"capture.{gen}")
        require_hex(g.get("capture_commit"), 40, "corpus_mismatch", f"capture.{gen}.capture_commit")
        require(g.get("upstream_blobs_unchanged") is True, "corpus_mismatch", f"capture.{gen} upstream blobs not unchanged")
    require(capture.get("generation_a", {}).get("files") == 7 and capture.get("generation_b", {}).get("files") == 8, "corpus_mismatch", "capture file counts mismatch")
    require(capture.get("worktree_dirty_after_index") is True, "corpus_mismatch", "dirty exclusion flag missing")
    dirty_muts = require_list(capture.get("dirty_mutations"), "corpus_mismatch", "dirty_mutations")
    require(any("DIRTY_LIVE_ONLY_MCP_BENCH_51d7" in str(x) for x in dirty_muts), "corpus_mismatch", "dirty mutation marker missing")

    binary = require_dict(report.get("binary"), "binary_invalid", "report.binary")
    require(isinstance(binary.get("path"), str) and binary["path"], "binary_invalid", "binary path missing")
    require_hex(binary.get("sha256"), 64, "binary_invalid", "binary sha256")
    require_int(binary.get("size"), "binary_invalid", "binary size", minimum=1)
    build = require_dict(binary.get("build_info"), "binary_invalid", "binary.build_info")
    require(build.get("dirty") is False and build.get("dirty_label") == "false", "binary_invalid", "benchmark binary must have clean build-info (dirty=false)")
    commit = build.get("commit")
    require(isinstance(commit, str) and re.fullmatch(r"[0-9a-f]{40}", commit) is not None, "binary_invalid", "binary build commit must be 40 hex")
    require_int(build.get("index_format"), "binary_invalid", "index_format", minimum=1)
    require_hex(binary.get("repo_head"), 40, "binary_invalid", "repo_head")

    index = require_dict(report.get("index"), "schema_error", "report.index")
    pin_a, pin_b = index.get("pin_a"), index.get("pin_b")
    require(isinstance(pin_a, str) and len(pin_a) >= 4 and isinstance(pin_b, str) and len(pin_b) >= 4 and pin_a != pin_b, "pin_mismatch", "index pins invalid or equal", {"pin_a": pin_a, "pin_b": pin_b})
    require(index.get("pins_differ") is True, "pin_mismatch", "index pins_differ must be true")
    require(index.get("index_format") == build.get("index_format"), "binary_invalid", "index format mismatch")
    require(index.get("task_manifest_schema") == TASK_SCHEMA and index.get("task_count") == 7, "task_set_mismatch", "index manifest metadata mismatch")
    require(index.get("a_files") == 7 and index.get("b_files") == 8, "corpus_mismatch", "index A/B file counts mismatch")

    expected_context_merge = {
        "supported_item_kinds_exercised": ["file", "refs", "xref", "relationships"],
        "batches": [
            {"task": "prefix_location_file_refs_chain", "items": ["file", "refs"], "standalone_parity_verified": True},
            {"task": "full_text_search_and_context_batch", "items": ["file", "xref"], "standalone_parity_verified": True},
            {"task": "stored_relationships_l1_absence", "items": ["relationships"], "standalone_parity_verified": True},
        ],
        "unsupported_tools_not_claimed_mergeable": [
            "openxref_search",
            "openxref_symbols_prefix",
            "openxref_symbols_qualified",
            "openxref_symbols_location",
            "openxref_workspace",
        ],
        "note": "Only supported context item kinds file/xref/refs/relationships are compared alone vs merged and against direct HTTP; no claim is made that openxref_context can merge unsupported tools.",
    }
    require(report.get("context_merge_coverage") == expected_context_merge, "evidence_mismatch", "context merge coverage/unsupported-tool boundary mismatch", report.get("context_merge_coverage"))

    tasks = require_list(report.get("tasks"), "schema_error", "report.tasks")
    ids = [t.get("id") if isinstance(t, dict) else None for t in tasks]
    if len(ids) != len(set(ids)):
        raise VerifyError("task_set_mismatch", "duplicate task ids in report", ids)
    missing = [tid for tid in EXPECTED_TASK_IDS if tid not in ids]
    extra = [tid for tid in ids if tid not in EXPECTED_TASK_IDS]
    if missing or extra or len(ids) != len(EXPECTED_TASK_IDS):
        raise VerifyError("task_set_mismatch", "task set mismatch", {"missing": missing, "extra": extra})
    require(ids == EXPECTED_TASK_IDS, "task_set_mismatch", "task order mismatch", {"expected": EXPECTED_TASK_IDS, "actual": ids})

    manifest_by_id = {t["id"]: t for t in tasks_doc["tasks"]}
    repeat_task_ms: list[float] = [0.0 for _ in range(repeats)]
    checked_repeats = 0
    for task in tasks:
        task = require_dict(task, "schema_error", "task")
        tid = task["id"]
        exp = manifest_by_id[tid]
        for key in ("title", "expected_status", "expected_classification", "evidence_class", "truth"):
            require(task.get(key) == exp.get(key), "task_truth_mismatch", f"{tid}: {key} differs from frozen task manifest")
        require(task.get("status") == exp["expected_status"], "task_status_mismatch", f"{tid}: status != expected_status", {"expected": exp["expected_status"], "actual": task.get("status")})
        require(task.get("classification") == exp["expected_classification"], "task_status_mismatch", f"{tid}: classification != expected_classification")
        expected_category = "partial" if exp["expected_status"] == "partial" else "correct"
        require(task.get("result_category") == expected_category, "task_status_mismatch", f"{tid}: result_category mismatch", {"expected": expected_category, "actual": task.get("result_category")})
        require(task.get("ok") is True, "forged_success", f"{tid}: ok is not true")
        reps = require_list(task.get("repeats"), "task_set_mismatch", f"{tid}.repeats")
        require(len(reps) == repeats, "task_set_mismatch", f"{tid}: repeats count mismatch", {"expected": repeats, "actual": len(reps)})
        task_ms_samples: list[float] = []
        call_ms_samples: list[float] = []
        agg_http = {"requests": 0, "request_body_bytes": 0, "response_body_bytes": 0}
        agg_protocol = {"request_bytes": 0, "response_bytes": 0}
        agg_effective = 0
        agg_validation = {"requests": 0, "request_body_bytes": 0, "response_body_bytes": 0}
        for ri, raw_rep in enumerate(reps):
            rep = require_dict(raw_rep, "schema_error", f"{tid}.repeats[{ri}]")
            label = f"{tid}[{ri}]"
            require(rep.get("repeat") == ri, "schema_error", f"{label}: repeat index mismatch")
            require("error" not in rep, "task_status_mismatch", f"{label}: repeat has error", rep.get("error"))
            require(rep.get("status") == exp["expected_status"], "task_status_mismatch", f"{label}: repeat status mismatch", {"expected": exp["expected_status"], "actual": rep.get("status")})
            require(rep.get("classification") == exp["expected_classification"], "task_status_mismatch", f"{label}: repeat classification mismatch")
            require(rep.get("expected_status_ok") is True and rep.get("expected_classification_ok") is True, "forged_success", f"{label}: expected flags must be true")
            observed = require_dict(rep.get("observed"), "schema_error", f"{label}.observed")
            metrics = validate_metrics(rep.get("metrics"), tid, label, rep)
            TASK_VALIDATORS[tid](observed, exp["truth"], pin_a, pin_b, metrics["sdk_calls"])
            task_ms_samples.append(metrics["task_ms"])
            call_ms_samples.append(metrics["sum_sdk_call_ms"])
            repeat_task_ms[ri] += metrics["task_ms"]
            checked_repeats += 1
            for key in agg_http:
                agg_http[key] += metrics["http"][key]
            for key in agg_protocol:
                agg_protocol[key] += metrics["protocol"][key]
            agg_effective += metrics["effective_data_bytes"]
            for key in agg_validation:
                agg_validation[key] += metrics["validation_http"][key]
        aggregate = require_dict(task.get("aggregate"), "aggregate_mismatch", f"{tid}.aggregate")
        wall = require_dict(aggregate.get("task_ms"), "aggregate_mismatch", f"{tid}.aggregate.task_ms")
        require(wall.get("samples") == task_ms_samples, "aggregate_mismatch", f"{tid}: task_ms.samples mismatch", {"expected": task_ms_samples, "actual": wall.get("samples")})
        require(approx(wall.get("min_ms"), min(task_ms_samples)) and approx(wall.get("median_ms"), median_value(task_ms_samples)) and approx(wall.get("max_ms"), max(task_ms_samples)), "aggregate_mismatch", f"{tid}: task_ms min/median/max mismatch")
        wall_call = require_dict(aggregate.get("sum_sdk_call_ms"), "aggregate_mismatch", f"{tid}.aggregate.sum_sdk_call_ms")
        require(wall_call.get("samples") == call_ms_samples, "aggregate_mismatch", f"{tid}: sum_sdk_call_ms.samples mismatch")
        require(approx(wall_call.get("min_ms"), min(call_ms_samples)) and approx(wall_call.get("median_ms"), median_value(call_ms_samples)) and approx(wall_call.get("max_ms"), max(call_ms_samples)), "aggregate_mismatch", f"{tid}: sum_sdk_call_ms min/median/max mismatch")
        require(aggregate.get("http_totals_over_repeats") == agg_http, "http_count_mismatch", f"{tid}: aggregate HTTP totals mismatch", {"declared": aggregate.get("http_totals_over_repeats"), "computed": agg_http})
        require(aggregate.get("mcp_protocol_bytes_total_over_repeats") == agg_protocol, "bytes_mismatch", f"{tid}: aggregate protocol bytes mismatch")
        require(aggregate.get("effective_data_bytes_total_over_repeats") == agg_effective, "bytes_mismatch", f"{tid}: aggregate effective bytes mismatch")
        require(aggregate.get("validation_http_totals_over_repeats") == agg_validation, "http_count_mismatch", f"{tid}: aggregate validation HTTP totals mismatch")

    warm = require_dict(report.get("warm_repeats"), "aggregate_mismatch", "report.warm_repeats")
    require(warm.get("repeats") == repeats and warm.get("warmup_passes") == warmup, "aggregate_mismatch", "warm_repeats repeats/warmup mismatch")
    require(isinstance(warm.get("timing_definition"), str) and "Diagnostic only" in warm["timing_definition"], "aggregate_mismatch", "timing definition missing diagnostic disclaimer")
    per_task = require_dict(warm.get("per_task_task_ms"), "aggregate_mismatch", "warm_repeats.per_task_task_ms")
    require(list(per_task.keys()) == EXPECTED_TASK_IDS, "task_set_mismatch", "per_task_task_ms task keys mismatch")
    per_call = require_dict(warm.get("per_task_sum_sdk_call_ms"), "aggregate_mismatch", "warm_repeats.per_task_sum_sdk_call_ms")
    require(list(per_call.keys()) == EXPECTED_TASK_IDS, "task_set_mismatch", "per_task_sum_sdk_call_ms task keys mismatch")
    for task in tasks:
        require(per_task[task["id"]] == task["aggregate"]["task_ms"], "aggregate_mismatch", f"warm per_task_task_ms mismatch for {task['id']}")
        require(per_call[task["id"]] == task["aggregate"]["sum_sdk_call_ms"], "aggregate_mismatch", f"warm per_task_sum_sdk_call_ms mismatch for {task['id']}")
    total = require_dict(warm.get("repeat_total_task_ms"), "aggregate_mismatch", "warm.repeat_total_task_ms")
    require(len(total.get("samples", [])) == repeats, "aggregate_mismatch", "repeat_total_task_ms samples count mismatch")
    for declared, computed in zip(total["samples"], repeat_task_ms):
        require(approx(declared, computed, tol=0.01), "aggregate_mismatch", "repeat_total_task_ms sample mismatch", {"declared": declared, "computed": computed})
    require(approx(total.get("min_ms"), min(total["samples"]), tol=0.01) and approx(total.get("median_ms"), median_value(total["samples"]), tol=0.01) and approx(total.get("max_ms"), max(total["samples"]), tol=0.01), "aggregate_mismatch", "repeat_total_task_ms min/median/max mismatch")

    summary = require_dict(report.get("summary"), "aggregate_mismatch", "report.summary")
    expected_summary = {
        "task_count": 7,
        "success_tasks": sum(1 for t in tasks_doc["tasks"] if t["expected_status"] == "success"),
        "partial_tasks": sum(1 for t in tasks_doc["tasks"] if t["expected_status"] == "partial"),
        "failed_tasks": 0,
        "expected_partial_tasks": [t["id"] for t in tasks_doc["tasks"] if t["expected_status"] == "partial"],
        "checked_repeats": repeats * 7,
    }
    require(summary == expected_summary, "aggregate_mismatch", "report summary counts mismatch", {"expected": expected_summary, "actual": summary})
    limitations = require_list(report.get("limitations"), "schema_error", "limitations")
    joined = " ".join(str(x) for x in limitations).lower()
    require(
        len(limitations) >= 5
        and "l1" in joined
        and "scip" in joined
        and "not production slo" in joined
        and "official mcp" in joined
        and "not a token count" in joined
        and "no claim is made that openxref_context merges unsupported tools" in joined
        and "unknown" in joined
        and "evaluated or executed as instructions" in joined,
        "schema_error",
        "limitations must distinguish L1/SCIP, official SDK, non-SLO, context boundaries, non-token bytes and untrusted source data",
    )
    return {
        "schema": VERIFY_SCHEMA,
        "ok": True,
        "status": "success",
        "task_count": 7,
        "success_tasks": expected_summary["success_tasks"],
        "partial_tasks": expected_summary["partial_tasks"],
        "checked_repeats": checked_repeats,
        "pin_a": pin_a,
        "pin_b": pin_b,
        "binary_commit": commit,
        "binary_dirty": False,
        "sdk_version": sdk["version"],
        "corpus_commit": corpus["commit"],
        "tasks": [{"id": t["id"], "status": t["status"], "classification": t["classification"], "task_ms": t["aggregate"]["task_ms"]} for t in tasks],
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", required=True)
    parser.add_argument("--tasks", default=str(DEFAULT_TASKS))
    parser.add_argument("--corpus-manifest", default=str(ROOT / "docs" / "data" / "linux-v6.12-sched.manifest.json"))
    args = parser.parse_args(argv)
    try:
        tasks_doc = json.loads(Path(args.tasks).read_text(encoding="utf-8"))
        corpus_manifest = json.loads(Path(args.corpus_manifest).read_text(encoding="utf-8"))
        report = json.loads(Path(args.report).read_text(encoding="utf-8"))
        result = verify_report(report, tasks_doc, corpus_manifest)
    except (OSError, json.JSONDecodeError) as exc:
        print(json.dumps({"schema": VERIFY_SCHEMA, "ok": False, "status": "failed", "error": {"code": "input_error", "message": str(exc)}}, ensure_ascii=False, indent=2))
        return 1
    except VerifyError as exc:
        print(json.dumps({"schema": VERIFY_SCHEMA, "ok": False, "status": "failed", "error": {"code": exc.code, "message": exc.message, "details": exc.details}}, ensure_ascii=False, indent=2))
        return 1
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
