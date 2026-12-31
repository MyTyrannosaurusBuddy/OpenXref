#!/usr/bin/env python3
"""Generate an OpenXref BLAKE3 source manifest for the C++ fixture.

Requires the `blake3` Python package (or a `BLAKE3` interpreter command is not
used on purpose; the algorithm must be exactly the one xref imports).
"""

import argparse
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

try:
    import blake3
except ImportError as exc:  # pragma: no cover - explicit user-facing error
    raise SystemExit(
        "missing Python package 'blake3'; install it with "
        "`python3 -m pip install --user blake3` (or use b3sum to verify manually)"
    ) from exc

parser = argparse.ArgumentParser()
parser.add_argument("root", type=Path)
parser.add_argument("--output", type=Path)
parser.add_argument("--revision", required=True)
parser.add_argument("--build-inputs", required=True)
args = parser.parse_args()

root = args.root.resolve()
documents = {}
for base in (root / "include", root / "src"):
    for path in sorted(base.rglob("*")):
        if path.is_file() and path.suffix in {".hpp", ".h", ".cpp", ".cc"}:
            rel = path.relative_to(root).as_posix()
            documents[rel] = blake3.blake3(path.read_bytes()).hexdigest()

manifest = {
    "format": 1,
    "algorithm": "blake3",
    "revision": args.revision,
    "build_inputs": args.build_inputs,
    "documents": documents,
}
output = args.output or (root / "index.scip.source.json")
output.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
print(f"wrote {output} ({len(documents)} documents)")
