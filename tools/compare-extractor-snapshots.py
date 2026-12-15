#!/usr/bin/env python3
"""Compare two OpenXref index generations on the same source corpus.

The comparison uses stable semantic keys, never numeric symbol ids:
  - symbols: (scheme, key)
  - locations: (scheme, key, path, start_byte, end_byte, role, origin)
  - refs: (path, start_byte, end_byte, name, kind, status, origin, enclosing key)

It reports corpus identity, count breakdowns and categorized samples for
symbol/location/ref differences. Usage:
  compare-extractor-snapshots.py <old-index-dir> <new-index-dir> [--json out]
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sqlite3
from collections import Counter, defaultdict
from pathlib import Path


def generation_dir(index_dir: Path) -> tuple[str, Path, dict]:
    gen = (index_dir / "CURRENT").read_text(encoding="utf-8").strip()
    path = index_dir / "generations" / gen
    manifest = json.loads((path / "manifest.json").read_text(encoding="utf-8"))
    return gen, path, manifest


def connect(index_dir: Path) -> tuple[str, dict, sqlite3.Connection]:
    gen, path, manifest = generation_dir(index_dir)
    conn = sqlite3.connect(path / "index.sqlite")
    return gen, manifest, conn


def corpus_digest(conn: sqlite3.Connection) -> tuple[int, str]:
    rows = conn.execute(
        "SELECT path, hash, lang, COALESCE(repo,''), size FROM files ORDER BY path"
    ).fetchall()
    h = hashlib.sha256()
    for row in rows:
        h.update("\x00".join(str(v) for v in row).encode("utf-8"))
        h.update(b"\n")
    return len(rows), h.hexdigest()


def load_symbols(conn: sqlite3.Connection) -> dict:
    out = {}
    rows = conn.execute(
        "SELECT scheme, key, name, kind, lang, COALESCE(container,''), "
        "COALESCE(scope,''), origin, is_local, internal_linkage FROM symbols"
    )
    for scheme, key, name, kind, lang, container, scope, origin, local, linkage in rows:
        out[(scheme, key)] = {
            "name": name,
            "kind": kind,
            "lang": lang,
            "container": container,
            "scope": scope,
            "origin": origin,
            "local": bool(local),
            "linkage": bool(linkage),
        }
    return out


def load_locations(conn: sqlite3.Connection) -> dict:
    out = {}
    rows = conn.execute(
        "SELECT s.scheme, s.key, f.path, l.start_byte, l.end_byte, l.role, l.origin, "
        "l.line, l.col, l.end_line, l.end_col "
        "FROM symbol_locations l JOIN symbols s ON s.id=l.symbol_id "
        "JOIN files f ON f.id=l.file_id"
    )
    for row in rows:
        scheme, key, path, start, end, role, origin, line, col, eline, ecol = row
        out.setdefault((scheme, key), []).append(
            {
                "path": path,
                "start": start,
                "end": end,
                "role": role,
                "origin": origin,
                "line": line,
                "col": col,
                "end_line": eline,
                "end_col": ecol,
            }
        )
    for locations in out.values():
        locations.sort(key=lambda v: (v["path"], v["start"], v["end"], v["role"], v["origin"]))
    return out


def load_refs(conn: sqlite3.Connection) -> Counter:
    out = Counter()
    rows = conn.execute(
        "SELECT f.path, r.start_byte, r.end_byte, r.name, r.kind, "
        "r.resolution_status, r.origin, COALESCE(es.scheme,''), COALESCE(es.key,''), "
        "COALESCE(r.candidate_count,-1), r.candidates_truncated "
        "FROM refs r JOIN files f ON f.id=r.file_id "
        "LEFT JOIN symbols es ON es.id=r.enclosing_symbol_id"
    )
    for path, start, end, name, kind, status, origin, scheme, key, candidates, truncated in rows:
        out[
            (
                path,
                start,
                end,
                name,
                kind,
                status,
                origin,
                scheme,
                key,
                candidates,
                int(truncated),
            )
        ] += 1
    return out


def symbol_paths(locations: dict) -> dict:
    out = {}
    for key, values in locations.items():
        out[key] = {loc["path"] for loc in values}
    return out


def identity_counter(symbols: dict) -> Counter:
    return Counter((v["kind"], v["lang"], v["origin"], v["local"]) for v in symbols.values())


def location_roles(locations: dict) -> Counter:
    return Counter(
        (loc["role"], loc["origin"])
        for values in locations.values()
        for loc in values
    )


class SourceLines:
    def __init__(self, root: Path | None):
        self.root = root
        self.cache: dict[str, list[str]] = {}

    def line(self, path: str, line1: int) -> str:
        if self.root is None or line1 <= 0:
            return ""
        if path not in self.cache:
            try:
                data = (self.root / path).read_text(encoding="utf-8", errors="replace")
                self.cache[path] = data.splitlines()
            except OSError:
                self.cache[path] = []
        lines = self.cache[path]
        return lines[line1 - 1] if line1 <= len(lines) else ""


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("old")
    ap.add_argument("new")
    ap.add_argument("--json")
    ap.add_argument("--samples", type=int, default=20)
    ap.add_argument("--source-root")
    args = ap.parse_args()

    old_dir, new_dir = Path(args.old), Path(args.new)
    old_gen, old_manifest, a = connect(old_dir)
    new_gen, new_manifest, b = connect(new_dir)
    old_files, old_digest = corpus_digest(a)
    new_files, new_digest = corpus_digest(b)

    old_symbols, new_symbols = load_symbols(a), load_symbols(b)
    old_locations, new_locations = load_locations(a), load_locations(b)
    old_refs, new_refs = load_refs(a), load_refs(b)

    old_set, new_set = set(old_symbols), set(new_symbols)
    removed = old_set - new_set
    added = new_set - old_set
    common = old_set & new_set
    changed = {
        key
        for key in common
        if old_symbols[key] != new_symbols[key]
        or old_locations.get(key, []) != new_locations.get(key, [])
    }
    old_paths = symbol_paths(old_locations)
    new_paths = symbol_paths(new_locations)
    new_by_path_name_kind = defaultdict(set)
    new_by_path_name = defaultdict(set)
    new_by_name_kind = defaultdict(set)
    new_by_name = defaultdict(set)
    for key, sym in new_symbols.items():
        new_by_name_kind[(sym["name"], sym["kind"])].add(key)
        new_by_name[sym["name"]].add(key)
        for path in new_paths.get(key, ()):
            new_by_path_name_kind[(path, sym["name"], sym["kind"])].add(key)
            new_by_path_name[(path, sym["name"])].add(key)
    source = SourceLines(Path(args.source_root) if args.source_root else None)

    def classify_removed(key: tuple[str, str]) -> str:
        sym = old_symbols[key]
        locations = old_locations.get(key, [])
        if any(new_by_path_name.get((path, sym["name"])) for path in old_paths.get(key, ())):
            return f"{sym['kind']} reclassified on the same path"
        if new_by_name_kind.get((sym["name"], sym["kind"])):
            return "same name/kind under another path (scope/merge)"
        if new_by_name.get(sym["name"]):
            return f"{sym['kind']} changed to another kind elsewhere"
        texts = [source.line(loc["path"], loc["line"]) for loc in locations]
        text = " | ".join(texts)
        if sym["kind"] == "field" and re.search(
            rf"\b(?:struct|union|enum|class)\s+{re.escape(sym['name'])}\s*;", text
        ):
            return "forward tag declaration removed"
        if re.search(rf"(?:^|[;{{}}])\s*{re.escape(sym['name'])}\s*\(", text):
            return "macro invocation field removed (phantom)"
        if re.search(rf"\b{re.escape(sym['name'])}\b", text):
            return "field name still present in source but not extracted"
        return f"other {sym['kind']} identity removed"

    removed_by_class = Counter(classify_removed(key) for key in removed)
    removed_keys_by_class = defaultdict(list)
    for key in removed:
        removed_keys_by_class[classify_removed(key)].append(key)
    removed_field_subkinds = Counter()
    for key in removed:
        if old_symbols[key]["kind"] != "field":
            continue
        same_path = new_by_path_name.get(
            (next(iter(old_paths.get(key, ())), ""), old_symbols[key]["name"])
        )
        kinds = sorted({new_symbols[other]["kind"] for other in (same_path or ())})
        for kind in kinds:
            removed_field_subkinds[kind] += 1
    removed_by_kind = Counter(old_symbols[key]["kind"] for key in removed)
    added_by_kind = Counter(new_symbols[key]["kind"] for key in added)

    changed_breakdown = Counter()
    local_changes = Counter()
    for key in changed:
        before, after = old_symbols[key], new_symbols[key]
        if before["local"] != after["local"]:
            changed_breakdown["local flag"] += 1
            local_changes[(before["local"], after["local"])] += 1
        if before["scope"] != after["scope"]:
            changed_breakdown["scope"] += 1
        if before["linkage"] != after["linkage"]:
            changed_breakdown["linkage"] += 1
        if before["kind"] != after["kind"]:
            changed_breakdown["kind"] += 1
        if old_locations.get(key) != new_locations.get(key):
            changed_breakdown["locations"] += 1

    def sample(keys, limit):
        result = []
        for key in sorted(keys)[:limit]:
            sym = old_symbols.get(key) or new_symbols.get(key)
            locations = (old_locations if key in old_symbols else new_locations).get(key, [])[:3]
            result.append(
                {
                    "scheme": key[0],
                    "key": key[1],
                    "name": sym["name"],
                    "kind": sym["kind"],
                    "lang": sym["lang"],
                    "scope": sym["scope"],
                    "local": sym["local"],
                    "locations": locations,
                }
            )
        return result

    report = {
        "corpus": {
            "old_generation": old_gen,
            "new_generation": new_gen,
            "files": {"old": old_files, "new": new_files},
            "digest": {"old": old_digest, "new": new_digest},
            "match": old_files == new_files and old_digest == new_digest,
        },
        "builders": {
            "old": old_manifest.get("builder"),
            "new": new_manifest.get("builder"),
            "extractor": {
                "old": old_manifest.get("extractor_version"),
                "new": new_manifest.get("extractor_version"),
            },
        },
        "counts": {
            "symbols": {"old": len(old_symbols), "new": len(new_symbols)},
            "locations": {
                "old": sum(len(v) for v in old_locations.values()),
                "new": sum(len(v) for v in new_locations.values()),
            },
            "refs": {"old": sum(old_refs.values()), "new": sum(new_refs.values())},
        },
        "symbols": {
            "removed": len(removed),
            "added": len(added),
            "common": len(common),
            "changed_common": len(changed),
            "changed_breakdown": dict(changed_breakdown.most_common()),
            "local_changes": {str(k): v for k, v in local_changes.most_common()},
            "old_by_kind": dict(Counter(v["kind"] for v in old_symbols.values()).most_common()),
            "new_by_kind": dict(Counter(v["kind"] for v in new_symbols.values()).most_common()),
            "removed_by_kind": dict(removed_by_kind.most_common()),
            "added_by_kind": dict(added_by_kind.most_common()),
            "removed_by_class": dict(removed_by_class.most_common()),
            "removed_field_reclassified_as": dict(removed_field_subkinds.most_common()),
            "old_by_identity": {
                str(k): v for k, v in identity_counter(old_symbols).most_common()
            },
            "new_by_identity": {
                str(k): v for k, v in identity_counter(new_symbols).most_common()
            },
            "removed_samples": sample(removed, args.samples),
            "added_samples": sample(added, args.samples),
            "removed_samples_by_class": {
                label: sample(keys, min(5, args.samples))
                for label, keys in removed_keys_by_class.items()
            },
            "changed_samples": sample(changed, min(5, args.samples)),
        },
        "locations": {
            "old_by_role": {str(k): v for k, v in location_roles(old_locations).most_common()},
            "new_by_role": {str(k): v for k, v in location_roles(new_locations).most_common()},
        },
        "refs": {
            "old_by_status": dict(Counter(k[5] for k in old_refs).most_common()),
            "new_by_status": dict(Counter(k[5] for k in new_refs).most_common()),
            "only_old": sum((old_refs - new_refs).values()),
            "only_new": sum((new_refs - old_refs).values()),
        },
    }
    print(json.dumps(report, indent=2, ensure_ascii=False))
    if args.json:
        Path(args.json).write_text(
            json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
        )


if __name__ == "__main__":
    main()
