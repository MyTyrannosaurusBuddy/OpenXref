#!/usr/bin/env bash
# Stage the fixed fixture outside the OpenXref checkout and run scip-clang.
# A staged copy makes the SCIP project_root exactly the fixture root, which is
# what the importer's source-root containment check expects.
set -euo pipefail

src="$(cd "$(dirname "$0")" && pwd)"
stage="${1:?usage: stage-and-run.sh <absent-stage-dir>}"
if [ -e "$stage" ]; then
  echo "refusing to reuse existing stage: $stage" >&2
  exit 1
fi
mkdir -p "$stage"
cp -a "$src/include" "$src/src" "$stage/"
cp "$src/build.sh" "$src/gen-compdb.py" "$src/gen-source-manifest.py" "$src/run.sh" "$stage/"
cd "$stage"
SCIP_CLANG="${SCIP_CLANG:-scip-clang}" \
SCIP_CLANG_VERSION="${SCIP_CLANG_VERSION:-0.4.3}" \
SOURCE_REVISION="${SOURCE_REVISION:-unknown}" \
  bash run.sh
