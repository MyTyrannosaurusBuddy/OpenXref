#!/usr/bin/env bash
# Write a deterministic artifact manifest for the current deployment.
# Records binary/web/index/live identities and fails on disk-vs-live mismatch.
# No timestamps, credentials or internal addresses are recorded.
set -euo pipefail

BASE="${OPENXREF_HOME:-$HOME/openxref}"
INDEX="$BASE/index/xnu"
WEB="$BASE/web"
BIN="$BASE/bin/xref"
OUT="$BASE/deploy/artifact-manifest.json"
PORT="${OPENXREF_PORT:-7891}"
WAR="${OPENXREF_WAR:-$BASE/deploy/openxref.war}"

for required in "$INDEX/CURRENT" "$BIN" "$WEB/index.html" "$WEB/build-info.json"; do
  if [ ! -f "$required" ]; then
    echo "missing artifact: $required" >&2
    exit 1
  fi
done

GEN="$(cat "$INDEX/CURRENT")"
BIN_SHA="$(sha256sum "$BIN" | awk '{print $1}')"
BIN_COMMIT="$("$BIN" build-info | awk '/^commit: /{print $2}')"
BIN_FORMAT="$("$BIN" build-info | awk '/^index_format: /{print $2}')"
WEB_ENTRY="$(grep -o 'assets/index-[^\"]*\.js' "$WEB/index.html" | head -1)"
if [ -z "$WEB_ENTRY" ]; then
  echo "no hashed web entry in $WEB/index.html" >&2
  exit 1
fi
WEB_SHA="$(sha256sum "$WEB/$WEB_ENTRY" | awk '{print $1}')"
WEB_COMMIT="$(python3 -c "import json,sys;d=json.load(open(sys.argv[1]));print(d.get('commit','unknown'))" "$WEB/build-info.json")"
INDEX_MANIFEST="$INDEX/generations/$GEN/manifest.json"
FORMAT="$(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['format'])" "$INDEX_MANIFEST")"
BUILDER_COMMIT="$(python3 -c "import json,sys; print((json.load(open(sys.argv[1])).get('builder') or {}).get('commit','unknown'))" "$INDEX_MANIFEST")"
SOURCE="$(cat "$BASE/deploy/SOURCE_COMMIT" 2>/dev/null || echo unknown)"
WAR_SHA=""
if [ -f "$WAR" ]; then
  WAR_SHA="$(sha256sum "$WAR" | awk '{print $1}')"
fi

# The running backend must match the binary and the CURRENT index, not just
# what happens to be on disk.
LIVE_JSON="$(curl -fsS "http://127.0.0.1:$PORT/api/v1/stats")"
LIVE_COMMIT="$(printf '%s' "$LIVE_JSON" | python3 -c "import json,sys;print((json.load(sys.stdin).get('build') or {}).get('commit','unknown'))")"
LIVE_FORMAT="$(printf '%s' "$LIVE_JSON" | python3 -c "import json,sys;print((json.load(sys.stdin).get('build') or {}).get('index_format','unknown'))")"
LIVE_SNAPSHOT="$(printf '%s' "$LIVE_JSON" | python3 -c "import json,sys;print(json.load(sys.stdin).get('snapshot_id','unknown'))")"

if [ "$BIN_COMMIT" != "$LIVE_COMMIT" ]; then
  echo "binary commit ($BIN_COMMIT) != live backend commit ($LIVE_COMMIT)" >&2
  exit 1
fi
if [ "$FORMAT" != "$BIN_FORMAT" ] || [ "$FORMAT" != "$LIVE_FORMAT" ]; then
  echo "index format mismatch: manifest=$FORMAT binary=$BIN_FORMAT live=$LIVE_FORMAT" >&2
  exit 1
fi
if [ "$GEN" != "$LIVE_SNAPSHOT" ]; then
  echo "CURRENT ($GEN) != live snapshot ($LIVE_SNAPSHOT)" >&2
  exit 1
fi
if [ "$BUILDER_COMMIT" != "unknown" ] && [ "$BUILDER_COMMIT" != "$BIN_COMMIT" ]; then
  echo "index builder ($BUILDER_COMMIT) != binary commit ($BIN_COMMIT)" >&2
  exit 1
fi

python3 - "$OUT" "$SOURCE" "$BIN_COMMIT" "$BIN_SHA" "$WEB_COMMIT" "$WEB_ENTRY" \
  "$WEB_SHA" "$GEN" "$FORMAT" "$BUILDER_COMMIT" "$LIVE_COMMIT" \
  "$LIVE_SNAPSHOT" "$LIVE_FORMAT" "$WAR_SHA" <<'PY'
import json, sys
(out, source, bin_commit, bin_sha, web_commit, web_entry, web_sha,
 gen, fmt, builder_commit, live_commit, live_snapshot, live_format,
 war_sha) = sys.argv[1:]
with open(out, "w", encoding="utf-8") as f:
    json.dump({
        "source_commit": source,
        "binary_commit": bin_commit,
        "binary_sha256": bin_sha,
        "web_commit": web_commit,
        "web_entry": web_entry,
        "web_sha256": web_sha,
        "index_generation": gen,
        "index_format": int(fmt),
        "index_builder_commit": builder_commit,
        "live_backend": {
            "commit": live_commit,
            "snapshot_id": live_snapshot,
            "index_format": int(live_format),
        },
        "war_sha256": war_sha or None,
        "disk_live_consistent": True,
    }, f, indent=2, sort_keys=True)
    f.write("\n")
PY

cat "$OUT"
