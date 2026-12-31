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
import sys
from collections import Counter, defaultdict
from pathlib import Path


def generation_dir(index_dir: Path) -> tuple[str, Path, dict]:
    current = index_dir / "CURRENT"
    if current.exists():
        gen = current.read_text(encoding="utf-8").strip()
        path = index_dir / "generations" / gen
    else:
        # Also accept a generation directory directly (useful for retained
        # production generations).
        path = index_dir
        gen = path.name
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


def status_counts(refs: Counter) -> Counter:
    """Ref counts by status, preserving Counter multiplicity.

    `Counter(k[5] for k in refs)` iterates distinct keys only; a key that
    occurs N times must contribute N.
    """
    out = Counter()
    for key, count in refs.items():
        out[key[5]] += count
    return out


def field_kind_distribution(
    removed_keys,
    old_symbols: dict,
    old_locations: dict,
    new_symbols: dict,
    new_locations: dict,
    new_by_path_name: dict,
    require_range_role_match: bool,
) -> Counter:
    """Kind distribution for removed fields, optionally only real overlaps.

    Candidate mode follows same path+name only, so it must not be read as
    provenance. Confirmed mode requires path/start/end/role equality with at
    least one new location.
    """
    out = Counter()
    for key in removed_keys:
        sym = old_symbols[key]
        if sym["kind"] != "field":
            continue
        old_locs = {
            (loc["path"], loc["start"], loc["end"], loc["role"])
            for loc in old_locations.get(key, [])
        }
        same_path_keys = {
            other
            for path in {loc["path"] for loc in old_locations.get(key, [])}
            for other in new_by_path_name.get((path, sym["name"]), ())
        }
        kinds = set()
        for other in same_path_keys:
            if require_range_role_match:
                matched = any(
                    (loc["path"], loc["start"], loc["end"], loc["role"]) in old_locs
                    for loc in new_locations.get(other, [])
                )
                if not matched:
                    continue
            kinds.add(new_symbols[other]["kind"])
        for kind in kinds:
            out[kind] += 1
    return out


def stable_counter_dict(counter: Counter) -> dict:
    """JSON-stable count map: sorted keys, never hash/insertion tie order."""
    return {str(key): counter[key] for key in sorted(counter, key=str)}


def classify_removed_identity(
    key: tuple[str, str],
    old_symbols: dict,
    new_symbols: dict,
    old_locations: dict,
    new_locations: dict,
    old_paths: dict,
    new_by_path_name: dict,
    new_by_name_kind: dict,
    new_by_name: dict,
    source: "SourceLines",
) -> tuple[str, bool]:
    sym = old_symbols[key]
    same_path_keys = {
        other
        for path in old_paths.get(key, ())
        for other in new_by_path_name.get((path, sym["name"]), ())
    }
    if same_path_keys:
        old_locations_for_key = old_locations.get(key, [])
        # Confirm each old location at most once. Multiple new identities/origins
        # at the same span must not produce "2 of 1 old locations".
        old_range_roles = {
            (loc["path"], loc["start"], loc["end"], loc["role"])
            for loc in old_locations_for_key
        }
        new_range_roles = {
            (loc["path"], loc["start"], loc["end"], loc["role"])
            for other in same_path_keys
            for loc in new_locations.get(other, [])
        }
        matched_old = old_range_roles & new_range_roles
        if matched_old:
            return (
                "confirmed: same path/name/range and role "
                f"({len(matched_old)} of {len(old_range_roles)} old locations)",
                True,
            )
        any_same_range = any(
            (new_loc["path"], new_loc["start"], new_loc["end"])
            == (old_loc["path"], old_loc["start"], old_loc["end"])
            for other in same_path_keys
            for new_loc in new_locations.get(other, [])
            for old_loc in old_locations_for_key
        )
        if any_same_range:
            return "candidate: same path/name/range but role changed", False
        return "candidate: same path/name at a different range", False
    if new_by_name_kind.get((sym["name"], sym["kind"])):
        return "candidate: same name/kind elsewhere (scope/merge)", False
    if new_by_name.get(sym["name"]):
        return "candidate: same name under another kind", False
    locations = old_locations.get(key, [])
    text = " | ".join(source.line(loc["path"], loc["line"]) for loc in locations)
    if sym["kind"] == "field" and re.search(
        rf"\b(?:struct|union|enum|class)\s+{re.escape(sym['name'])}\s*;", text
    ):
        return "candidate: forward-tag-like line (whole-line regex)", False
    if re.search(rf"(?:^|[;{{}}])\s*{re.escape(sym['name'])}\s*\(", text):
        return "candidate: macro invocation field removed (phantom)", False
    if re.search(rf"\b{re.escape(sym['name'])}\b", text):
        return "candidate: name present, not extracted", False
    return "candidate: other missing identity", False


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

    classification = {
        key: classify_removed_identity(
            key,
            old_symbols,
            new_symbols,
            old_locations,
            new_locations,
            old_paths,
            new_by_path_name,
            new_by_name_kind,
            new_by_name,
            source,
        )
        for key in removed
    }
    corpus_match = old_digest == new_digest and old_files == new_files
    if not corpus_match:
        classification = {
            key: (
                label.replace("confirmed:", "candidate (corpus mismatch):"),
                False,
            )
            if confirmed
            else (label, False)
            for key, (label, confirmed) in classification.items()
        }
    removed_by_class = Counter(label for label, _ in classification.values())
    removed_field_by_class = Counter(
        label
        for key, (label, _) in classification.items()
        if old_symbols[key]["kind"] == "field"
    )
    removed_struct_by_class = Counter(
        label
        for key, (label, _) in classification.items()
        if old_symbols[key]["kind"] == "struct"
    )
    confirmed_by_class = Counter(
        label for label, confirmed in classification.values() if confirmed
    )
    removed_keys_by_class = defaultdict(list)
    for key, (label, _) in classification.items():
        removed_keys_by_class[label].append(key)
    missing_field_candidates = sorted(
        [
            {
                "scheme": key[0],
                "key": key[1],
                "name": old_symbols[key]["name"],
                "lang": old_symbols[key]["lang"],
                "scope": old_symbols[key]["scope"],
                "locations": old_locations.get(key, []),
            }
            for key, (label, _) in classification.items()
            if label == "candidate: name present, not extracted"
            and old_symbols[key]["kind"] == "field"
        ],
        key=lambda item: item["key"],
    )
    candidate_field_kind_distribution = field_kind_distribution(
        removed,
        old_symbols,
        old_locations,
        new_symbols,
        new_locations,
        new_by_path_name,
        False,
    )
    # A confirmed kind/range overlap is only evidence on the same corpus; a
    # mismatched file hash must not leave a non-empty confirmed distribution.
    confirmed_field_kind_distribution = (
        field_kind_distribution(
            removed,
            old_symbols,
            old_locations,
            new_symbols,
            new_locations,
            new_by_path_name,
            True,
        )
        if corpus_match
        else Counter()
    )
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
            "match": corpus_match,
            "warning": None
            if corpus_match
            else "corpus mismatch: counts/refs below are not same-corpus evidence",
            "locations_measure": "final symbol_locations rows, not raw parser symbol/def positions",
            "raw_parse_counts": "not retained in the published index",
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
            "changed_breakdown": stable_counter_dict(changed_breakdown),
            "local_changes": stable_counter_dict(local_changes),
            "old_by_kind": stable_counter_dict(Counter(v["kind"] for v in old_symbols.values())),
            "new_by_kind": stable_counter_dict(Counter(v["kind"] for v in new_symbols.values())),
            "removed_by_kind": stable_counter_dict(removed_by_kind),
            "added_by_kind": stable_counter_dict(added_by_kind),
            "removed_by_class": stable_counter_dict(removed_by_class),
            "removed_field_by_class": stable_counter_dict(removed_field_by_class),
            "removed_struct_by_class": stable_counter_dict(removed_struct_by_class),
            "confirmed_by_class": stable_counter_dict(confirmed_by_class),
            "candidate_field_kind_distribution": stable_counter_dict(
                candidate_field_kind_distribution
            ),
            "confirmed_field_kind_distribution": stable_counter_dict(
                confirmed_field_kind_distribution
            ),
            "missing_field_candidates": missing_field_candidates,
            "old_by_identity": stable_counter_dict(identity_counter(old_symbols)),
            "new_by_identity": stable_counter_dict(identity_counter(new_symbols)),
            "removed_samples": sample(removed, args.samples),
            "added_samples": sample(added, args.samples),
            "removed_samples_by_class": {
                label: sample(keys, min(5, args.samples))
                for label, keys in removed_keys_by_class.items()
            },
            "changed_samples": sample(changed, min(5, args.samples)),
        },
        "locations": {
            "old_by_role": stable_counter_dict(location_roles(old_locations)),
            "new_by_role": stable_counter_dict(location_roles(new_locations)),
        },
        "refs": {
            "old_by_status": stable_counter_dict(status_counts(old_refs)),
            "new_by_status": stable_counter_dict(status_counts(new_refs)),
            "only_old": sum((old_refs - new_refs).values()),
            "only_new": sum((new_refs - old_refs).values()),
        },
    }
    if not report["corpus"]["match"]:
        print(
            "WARNING: corpus digest/count mismatch; symbol/ref deltas are not same-corpus evidence",
            file=sys.stderr,
        )
    print(json.dumps(report, indent=2, ensure_ascii=False, sort_keys=True))
    if args.json:
        Path(args.json).write_text(
            json.dumps(report, indent=2, ensure_ascii=False, sort_keys=True) + "\n", encoding="utf-8"
        )


if __name__ == "__main__":
    main()
