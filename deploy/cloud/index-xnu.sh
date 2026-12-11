#!/usr/bin/env bash
# Build (or incrementally refresh) the xnu index. The source is never written:
# it is reached through $BASE/src/xnu, a symlink to the read-only checkout.
set -euo pipefail

BASE="${OPENXREF_HOME:-$HOME/openxref}"
SRC="$BASE/src/xnu"
OUT="$BASE/index/xnu"
THREADS="${RAYON_NUM_THREADS:-128}"

if [ ! -L "$SRC" ]; then
  echo "refusing to index: $SRC is not a symlink" >&2
  exit 1
fi
if [ ! -f "$BASE/bin/xref" ]; then
  echo "missing binary: $BASE/bin/xref" >&2
  exit 1
fi

mkdir -p "$BASE/logs" "$BASE/run" "$(dirname "$OUT")"
cd "$BASE"
echo "indexing $SRC -> $OUT with RAYON_NUM_THREADS=$THREADS"
/usr/bin/time -v env RAYON_NUM_THREADS="$THREADS" XREF_TIMING=1 \
  "$BASE/bin/xref" index "$SRC" -o "$OUT"
