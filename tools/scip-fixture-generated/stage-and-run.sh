#!/usr/bin/env bash
# Stage the generated-header fixture outside the OpenXref checkout and run
# deterministic header generation + real scip-clang for v1/v2.
set -euo pipefail

src="$(cd "$(dirname "$0")" && pwd)"
stage="${1:?usage: stage-and-run.sh <absent-stage-dir>}"
if [ -e "$stage" ]; then
  echo "refusing to reuse existing stage: $stage" >&2
  exit 1
fi
mkdir -p "$stage"
cp -a "$src/src" "$src/inputs" "$src/generated" "$stage/"
cp "$src/gen_header.py" "$src/build.sh" "$src/gen-compdb.py" \
  "$src/gen-source-manifest.py" "$src/run.sh" "$stage/"
cd "$stage"
SCIP_CLANG="${SCIP_CLANG:-scip-clang}" \
SCIP_CLANG_VERSION="${SCIP_CLANG_VERSION:-0.4.3}" \
SOURCE_REVISION="${SOURCE_REVISION:-fixture-cpp-generated-20261218}" \
  bash run.sh
