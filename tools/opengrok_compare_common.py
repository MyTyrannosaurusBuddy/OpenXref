#!/usr/bin/env python3
"""Shared normalization/oracle helpers for #162 OpenGrok basic comparison."""

from __future__ import annotations

import hashlib
import html
import json
import re
from typing import Any


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def sha256_json(value: Any) -> str:
    return hashlib.sha256(
        json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
    ).hexdigest()


def median_value(values: list[float]) -> float:
    ordered = sorted(values)
    mid = len(ordered) // 2
    return ordered[mid] if len(ordered) % 2 == 1 else (ordered[mid - 1] + ordered[mid]) / 2.0


def min_median_max(values: list[float]) -> dict[str, Any]:
    rounded = [round(float(v), 3) for v in values]
    return {
        "samples": rounded,
        "min_ms": min(rounded),
        "median_ms": round(median_value(rounded), 3),
        "max_ms": max(rounded),
    }


def strip_opengrok_line(line: str) -> str:
    # OpenGrok escapes source HTML entities and wraps highlight tags <b>...</b>.
    without_tags = re.sub(r"</?b>", "", line)
    return html.unescape(without_tags)


def normalize_openxref_search(raw: Any) -> dict[str, Any]:
    if not isinstance(raw, dict):
        raise ValueError("OpenXref search response must be an object")
    hits_raw = raw.get("hits")
    if not isinstance(hits_raw, list):
        raise ValueError("OpenXref search response missing hits[]")
    hits = []
    for index, h in enumerate(hits_raw):
        if not isinstance(h, dict):
            raise ValueError(f"OpenXref hit[{index}] must be an object")
        for key in ("path", "start_line", "start_character", "end_character", "start_byte", "end_byte"):
            if key not in h:
                raise ValueError(f"OpenXref hit[{index}] missing {key}")
        hits.append({
            "path": h["path"],
            "line1": int(h["start_line"]) + 1,
            "start_character": int(h["start_character"]),
            "end_character": int(h["end_character"]),
            "start_byte": int(h["start_byte"]),
            "end_byte": int(h["end_byte"]),
        })
    hits.sort(key=lambda x: (x["path"], x["line1"], x["start_byte"], x["start_character"]))
    line_keys = sorted({(h["path"], h["line1"]) for h in hits})
    return {
        "kind": "openxref_hits",
        "hits": hits,
        "hit_count": len(hits),
        "line_count": len(line_keys),
        "hits_sha256": sha256_json(hits),
        "return_limits": {
            "complete": raw.get("complete"),
            "truncated": raw.get("truncated"),
            "next_offset": raw.get("next_offset"),
            "hits_returned": len(hits),
            "candidate_files": raw.get("candidate_files"),
            "scanned_files": raw.get("scanned_files"),
            "full_scan": raw.get("full_scan"),
        },
    }


def normalize_openxref_files(raw: Any) -> dict[str, Any]:
    if not isinstance(raw, dict):
        raise ValueError("OpenXref file response must be an object")
    files_raw = raw.get("files")
    if not isinstance(files_raw, list):
        raise ValueError("OpenXref file response missing files[]")
    files = []
    for index, f in enumerate(files_raw):
        if not isinstance(f, dict) or not isinstance(f.get("path"), str):
            raise ValueError(f"OpenXref files[{index}] invalid")
        files.append({
            "path": f["path"],
            "size": int(f.get("size", -1)),
            "lang": f.get("lang"),
        })
    files.sort(key=lambda x: x["path"])
    paths = [f["path"] for f in files]
    return {
        "kind": "openxref_files",
        "files": files,
        "paths": paths,
        "file_count": len(paths),
        "paths_sha256": sha256_json(paths),
        "files_sha256": sha256_json(files),
        "return_limits": {
            "limit": raw.get("limit"),
            "truncated": raw.get("truncated"),
            "file_count": len(paths),
            "complete": raw.get("complete"),
            "next_offset": raw.get("next_offset"),
        },
    }


def normalize_opengrok_search(raw: Any, kind_hint: str) -> dict[str, Any]:
    if not isinstance(raw, dict):
        raise ValueError("OpenGrok search response must be an object")
    results = raw.get("results")
    if results is None:
        results = {}
    if not isinstance(results, dict):
        raise ValueError("OpenGrok search response results must be an object")
    result_count = raw.get("resultCount")
    if kind_hint == "files":
        paths = sorted(str(key).lstrip("/") for key in results.keys())
        placeholder_entries = 0
        for path_key, value in results.items():
            if not isinstance(value, list):
                raise ValueError(f"OpenGrok path result for {path_key} must be a list")
            placeholder_entries += len(value)
        return {
            "kind": "opengrok_files",
            "paths": paths,
            "file_count": len(paths),
            "paths_sha256": sha256_json(paths),
            "return_limits": {
                "resultCount": result_count,
                "startDocument": raw.get("startDocument"),
                "endDocument": raw.get("endDocument"),
                "documents_returned": len(paths),
                "file_count": len(paths),
                "raw_placeholder_line_entries": placeholder_entries,
            },
        }
    lines = []
    docs = set()
    for path_key, entries in results.items():
        if not isinstance(entries, list):
            raise ValueError(f"OpenGrok result for {path_key} must be a list")
        path = str(path_key).lstrip("/")
        for index, entry in enumerate(entries):
            if not isinstance(entry, dict):
                raise ValueError(f"OpenGrok entry {path_key}[{index}] must be an object")
            line_number = entry.get("lineNumber")
            try:
                line1 = int(line_number)
            except (TypeError, ValueError):
                raise ValueError(f"OpenGrok entry {path_key}[{index}] has invalid lineNumber {line_number!r}")
            line_html = entry.get("line")
            if not isinstance(line_html, str):
                raise ValueError(f"OpenGrok entry {path_key}[{index}] missing line")
            lines.append({"path": path, "line1": line1, "line_text": strip_opengrok_line(line_html)})
            docs.add(path)
    lines.sort(key=lambda x: (x["path"], x["line1"]))
    return {
        "kind": "opengrok_lines",
        "lines": lines,
        "line_count": len(lines),
        "document_count": len(docs),
        "lines_sha256": sha256_json(lines),
        "return_limits": {
            "resultCount": result_count,
            "startDocument": raw.get("startDocument"),
            "endDocument": raw.get("endDocument"),
            "documents_returned": len(results),
            "line_hits_returned": len(lines),
        },
    }


def normalize_opengrok_error(status: int, body: bytes, content_type: str | None) -> dict[str, Any]:
    text = body.decode("utf-8", errors="replace")
    is_json = False
    try:
        json.loads(text)
        is_json = True
    except Exception:
        pass
    return {
        "kind": "http_error",
        "status": status,
        "content_type": content_type,
        "body_bytes": len(body),
        "body_sha256": sha256_bytes(body),
        "body_is_json": is_json,
        "body_text": text if len(body) <= 4096 else text[:4096],
        "body_truncated_for_report": len(body) > 4096,
        "return_limits": {
            "http_error_status": status,
            "body_bytes": len(body),
            "body_sha256": sha256_bytes(body),
            "resultCount": None,
            "documents_returned": None,
            "line_hits_returned": None,
        },
    }


def oracle_occurrence_hits(oracle: dict[str, Any], prefix_limit: int | None = None) -> list[dict[str, Any]]:
    hits = []
    for line in oracle["lines"]:
        for occ in line.get("occurrences", []):
            hits.append({
                "path": line["path"],
                "line1": line["line1"],
                "start_character": occ["start_character"],
                "end_character": occ["end_character"],
                "start_byte": occ["start_byte"],
                "end_byte": occ["end_byte"],
            })
    hits.sort(key=lambda x: (x["path"], x["line1"], x["start_byte"], x["start_character"]))
    if prefix_limit is not None:
        hits = hits[:prefix_limit]
    return hits


def oracle_line_projection(oracle: dict[str, Any]) -> list[dict[str, Any]]:
    return [
        {"path": line["path"], "line1": line["line1"], "line_sha256": line["line_sha256"]}
        for line in oracle["lines"]
    ]


def opengrok_line_projection(normalized: dict[str, Any]) -> list[dict[str, Any]]:
    projection = [
        {"path": line["path"], "line1": line["line1"], "line_sha256": sha256_text(line["line_text"])}
        for line in normalized["lines"]
    ]
    projection.sort(key=lambda x: (x["path"], x["line1"]))
    return projection


def oracle_file_paths(oracle: dict[str, Any]) -> list[str]:
    return sorted(oracle["paths"])


def line_set_from_openxref_hits(normalized: dict[str, Any]) -> list[tuple[str, int]]:
    return sorted({(h["path"], h["line1"]) for h in normalized["hits"]})


def line_set_from_opengrok(normalized: dict[str, Any]) -> list[tuple[str, int]]:
    return sorted({(line["path"], line["line1"]) for line in normalized["lines"]})
