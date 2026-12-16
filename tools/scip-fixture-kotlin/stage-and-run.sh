#!/usr/bin/env bash
# Stage the Kotlin fixture outside the checkout and run the real producer.
set -euo pipefail

src="$(cd "$(dirname "$0")" && pwd)"
stage="${1:?usage: stage-and-run.sh <absent-stage-dir>}"
if [ -e "$stage" ]; then
  echo "refusing to reuse existing stage: $stage" >&2
  exit 1
fi
mkdir -p "$stage"
cp -a "$src/src" "$stage/"
cp "$src/gen-source-manifest.py" "$src/run.sh" "$stage/"
cd "$stage"
bash run.sh
