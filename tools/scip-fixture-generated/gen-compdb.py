#!/usr/bin/env python3
"""Write a real compile_commands.json for one generated-header variant."""

import json
import shlex
import sys
from pathlib import Path

if len(sys.argv) != 4:
    raise SystemExit("usage: gen-compdb.py <fixture-root> <variant> <cxx>")

root = Path(sys.argv[1]).resolve()
variant = sys.argv[2]
cxx = sys.argv[3]
file = root / "src/main.cpp"
out = root / f".build/main-{variant}.o"
command = [cxx, "-std=c++20", f"-I{root / 'include'}", "-c", str(file), "-o", str(out)]
entries = [
    {
        "directory": str(root),
        "file": str(file),
        "output": str(out),
        "command": " ".join(shlex.quote(arg) for arg in command),
    }
]
(root / f"compile_commands.{variant}.json").write_text(
    json.dumps(entries, indent=2) + "\n", encoding="utf-8"
)
print(f"wrote {root / f'compile_commands.{variant}.json'} (1 TU)")
