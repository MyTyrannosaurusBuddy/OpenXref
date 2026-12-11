#!/usr/bin/env bash
# Write a deterministic artifact manifest for the current deployment.
# No timestamps, credentials or internal addresses are recorded.
set -euo pipefail

BASE="${OPENXREF_HOME:-$HOME/openxref}"
INDEX="$BASE/index/xnu"
WEB="$BASE/web"
BIN="$BASE/bin/xref"
OUT="$BASE/deploy/artifact-manifest.json"

if [ ! -f "$INDEX/CURRENT" ]; then
  echo "missing index: $INDEX/CURRENT" >&2
  exit 1
fi
if [ ! -f "$BIN" ]; then
  echo "missing binary: $BIN" >&2
  exit 1
fi
if [ ! -f "$WEB/index.html" ]; then
  echo "missing web build: $WEB/index.html" >&2
  exit 1
fi

GEN="$(cat "$INDEX/CURRENT")"
BIN_SHA="$(sha256sum "$BIN" | awk '{print $1}')"
WEB_ENTRY="$(grep -o 'assets/index-[^\"]*\.js' "$WEB/index.html" | head -1)"
if [ -z "$WEB_ENTRY" ]; then
  echo "no hashed web entry in $WEB/index.html" >&2
  exit 1
fi
WEB_SHA="$(sha256sum "$WEB/$WEB_ENTRY" | awk '{print $1}')"
FORMAT="$(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['format'])" \
  "$INDEX/generations/$GEN/manifest.json")"
SOURCE="$(cat "$BASE/deploy/SOURCE_COMMIT" 2>/dev/null || echo unknown)"

python3 - "$OUT" "$SOURCE" "$BIN_SHA" "$WEB_ENTRY" "$WEB_SHA" "$GEN" "$FORMAT" <<'PY'
import json, sys
out, source, bin_sha, web_entry, web_sha, gen, fmt = sys.argv[1:]
with open(out, "w", encoding="utf-8") as f:
    json.dump({
        "source_commit": source,
        "binary_sha256": bin_sha,
        "web_entry": web_entry,
        "web_sha256": web_sha,
        "index_generation": gen,
        "index_format": int(fmt),
    }, f, indent=2, sort_keys=True)
    f.write("\n")
PY

cat "$OUT"
