#!/usr/bin/env bash
# Run a real scip-clang producer over the fixed C++ fixture.
#
# Usage:
#   SCIP_CLANG=/path/to/scip-clang SCIP_CLANG_VERSION=0.4.3 \
#     tools/scip-fixture-cpp/run.sh [--reuse-build]
#
# Outputs (in the fixture directory):
#   compile_commands.json, index.scip, index.scip.source.json, .build/
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
scip_clang="${SCIP_CLANG:-scip-clang}"
scip_version="${SCIP_CLANG_VERSION:-$( "$scip_clang" --version | head -1 | awk '{print $2}' )}" 
cxx="${CXX:-clang++}"

if [ "${1:-}" != "--reuse-build" ]; then
  "$root/build.sh"
fi

"$scip_clang" \
  --compdb-path "$root/compile_commands.json" \
  --index-output-path "$root/index.scip" \
  --no-progress-report

clang_version="$("$cxx" --version | head -1)"
compdb_hash="$(python3 - "$root/compile_commands.json" <<'PY'
import hashlib
import sys
from pathlib import Path
print(hashlib.sha256(Path(sys.argv[1]).read_bytes()).hexdigest())
PY
)"

revision="${SOURCE_REVISION:-$(git -C "$root" rev-parse HEAD 2>/dev/null || echo unknown)}"
build_inputs="scip-clang ${scip_version}; ${clang_version}; compile_commands.json sha256 ${compdb_hash}; flags -std=c++20 -Iinclude (-DENABLE_EXTRA for math_ops/extra)"

python3 "$root/gen-source-manifest.py" "$root" \
  --revision "$revision" \
  --build-inputs "$build_inputs"

python3 - "$root/index.scip" "$root/index.scip.source.json" <<'PY'
import hashlib
import json
import sys
from pathlib import Path
for path in map(Path, sys.argv[1:]):
    print(f"{path.name}: {path.stat().st_size} bytes sha256={hashlib.sha256(path.read_bytes()).hexdigest()}")
PY
