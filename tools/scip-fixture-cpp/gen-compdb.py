#!/usr/bin/env python3
"""Write a real compile_commands.json for the scip-clang fixture."""

import json
import shlex
import sys
from pathlib import Path

if len(sys.argv) != 3:
    raise SystemExit("usage: gen-compdb.py <fixture-root> <cxx>")

root = Path(sys.argv[1]).resolve()
cxx = sys.argv[2]
common = ["-std=c++20", f"-I{root / 'include'}"]

entries = []
for source, out, extra in [
    ("src/math_ops.cpp", ".build/math_ops.o", ["-DENABLE_EXTRA"]),
    ("src/main.cpp", ".build/main.o", []),
    ("src/extra.cpp", ".build/extra.o", ["-DENABLE_EXTRA"]),
]:
    file = root / source
    command = [cxx, *common, *extra, "-c", str(file), "-o", str(root / out)]
    entries.append(
        {
            "directory": str(root),
            "file": str(file),
            "output": str(root / out),
            "command": " ".join(shlex.quote(arg) for arg in command),
        }
    )

(root / "compile_commands.json").write_text(
    json.dumps(entries, indent=2) + "\n", encoding="utf-8"
)
print(f"wrote {root / 'compile_commands.json'} ({len(entries)} TUs)")
