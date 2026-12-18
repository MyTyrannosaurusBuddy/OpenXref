#!/usr/bin/env python3
"""Write a real compile_commands.json for one dual-configuration variant."""

import json
import shlex
import sys
from pathlib import Path

if len(sys.argv) != 4:
    raise SystemExit("usage: gen-compdb.py <fixture-root> <cxx> <alpha|beta>")

root = Path(sys.argv[1]).resolve()
cxx = sys.argv[2]
config = sys.argv[3]
if config == "alpha":
    define = "-DUSE_ALPHA"
elif config == "beta":
    define = "-DUSE_BETA"
else:
    raise SystemExit(f"unknown config: {config}")

common = ["-std=c++20", f"-I{root / 'include'}", define]
entries = []
for source in ["src/impl.cpp", "src/entry.cpp"]:
    output = root / ".build" / config / (Path(source).stem + ".o")
    command = [cxx, *common, "-c", str(root / source), "-o", str(output)]
    entries.append(
        {
            "directory": str(root),
            "file": str(root / source),
            "output": str(output),
            "command": " ".join(shlex.quote(arg) for arg in command),
        }
    )

out = root / f"compile_commands.{config}.json"
out.write_text(json.dumps(entries, indent=2) + "\n", encoding="utf-8")
print(f"wrote {out} ({len(entries)} TUs, {define})")
