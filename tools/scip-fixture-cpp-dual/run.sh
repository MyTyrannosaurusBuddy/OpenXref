#!/usr/bin/env bash
# Run the real scip-clang producer over both compile databases of the fixture.
#
# Usage:
#   SCIP_CLANG=/path/to/scip-clang SCIP_CLANG_VERSION=0.4.3 \
#   SOURCE_REVISION=fixture-cpp-dual-20261218 \
#     tools/scip-fixture-cpp-dual/run.sh [--reuse-build]
#
# Outputs (in the fixture directory):
#   compile_commands.{alpha,beta}.json,
#   index-{alpha,beta}.scip,
#   index-{alpha,beta}.scip.source.json,
#   .build/{alpha,beta}/
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
scip_clang="${SCIP_CLANG:-scip-clang}"
scip_version="${SCIP_CLANG_VERSION:-$("$scip_clang" --version | head -1 | awk '{print $2}')}"
cxx="${CXX:-clang++}"

if [ "${1:-}" != "--reuse-build" ]; then
  "$root/build.sh"
fi
clang_version="$("$cxx" --version | head -1)"
revision="${SOURCE_REVISION:-fixture-cpp-dual-20261218}"

for config in alpha beta; do
  if [ "$config" = alpha ]; then
    define="USE_ALPHA"
  else
    define="USE_BETA"
  fi
  compdb="$root/compile_commands.$config.json"
  out="$root/index-$config.scip"
  "$scip_clang" \
    --compdb-path "$compdb" \
    --index-output-path "$out" \
    --no-progress-report

  compdb_hash="$(python3 - "$compdb" <<'PY'
import hashlib
import sys
from pathlib import Path
print(hashlib.sha256(Path(sys.argv[1]).read_bytes()).hexdigest())
PY
)"
  build_inputs="scip-clang ${scip_version}; ${clang_version}; compile_commands.$config.json sha256 ${compdb_hash}; flags -std=c++20 -Iinclude -D$define"
  python3 "$root/gen-source-manifest.py" "$root" \
    --output "$root/index-$config.scip.source.json" \
    --revision "$revision" \
    --build-inputs "$build_inputs"
done

python3 - "$root/index-alpha.scip" "$root/index-alpha.scip.source.json" \
  "$root/index-beta.scip" "$root/index-beta.scip.source.json" <<'PY'
import hashlib
import sys
from pathlib import Path
for path in map(Path, sys.argv[1:]):
    print(f"{path.name}: {path.stat().st_size} bytes sha256={hashlib.sha256(path.read_bytes()).hexdigest()}")
PY
