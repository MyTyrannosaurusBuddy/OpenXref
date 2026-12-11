#!/usr/bin/env bash
# Write a deterministic artifact manifest for the current deployment.
# Distinguishes source-metadata match, running-binary bytes, disk web hashes,
# and actually served web resources. No timestamps/credentials are recorded.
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
BIN_INFO="$("$BIN" build-info)"
BIN_COMMIT="$(printf '%s\n' "$BIN_INFO" | awk '/^commit: /{print $2}')"
BIN_VERSION="$(printf '%s\n' "$BIN_INFO" | awk '/^version: /{print $2}')"
BIN_DIRTY="$(printf '%s\n' "$BIN_INFO" | awk '/^dirty: /{print $2}')"
BIN_FORMAT="$(printf '%s\n' "$BIN_INFO" | awk '/^index_format: /{print $2}')"
WEB_ENTRY="$(grep -o 'assets/index-[^\"]*\.js' "$WEB/index.html" | head -1)"
if [ -z "$WEB_ENTRY" ]; then
  echo "no hashed web entry in $WEB/index.html" >&2
  exit 1
fi
WEB_SHA="$(sha256sum "$WEB/$WEB_ENTRY" | awk '{print $1}')"
WEB_INFO_SHA="$(sha256sum "$WEB/build-info.json" | awk '{print $1}')"
WEB_COMMIT="$(python3 -c "import json,sys;d=json.load(open(sys.argv[1]));print(d.get('commit','unknown'))" "$WEB/build-info.json")"
INDEX_MANIFEST="$INDEX/generations/$GEN/manifest.json"
FORMAT="$(python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['format'])" "$INDEX_MANIFEST")"
BUILDER="$(python3 -c "import json,sys; b=(json.load(open(sys.argv[1])).get('builder') or {}); print(b.get('commit','unknown'), b.get('version','unknown'), b.get('dirty','unknown'))" "$INDEX_MANIFEST")"
set -- $BUILDER
BUILDER_COMMIT="$1"
BUILDER_VERSION="$2"
BUILDER_DIRTY="$3"
SOURCE="$(cat "$BASE/deploy/SOURCE_COMMIT" 2>/dev/null || echo unknown)"
WAR_SHA=""
if [ -f "$WAR" ]; then
  WAR_SHA="$(sha256sum "$WAR" | awk '{print $1}')"
fi

# Running backend metadata vs disk binary.
LIVE_JSON="$(curl -fsS "http://127.0.0.1:$PORT/api/v1/stats")"
LIVE_COMMIT="$(printf '%s' "$LIVE_JSON" | python3 -c "import json,sys;b=(json.load(sys.stdin).get('build') or {});print(b.get('commit','unknown'))")"
LIVE_VERSION="$(printf '%s' "$LIVE_JSON" | python3 -c "import json,sys;b=(json.load(sys.stdin).get('build') or {});print(b.get('version','unknown'))")"
LIVE_DIRTY="$(printf '%s' "$LIVE_JSON" | python3 -c "import json,sys;b=(json.load(sys.stdin).get('build') or {});print(b.get('dirty','unknown'))")"
LIVE_FORMAT="$(printf '%s' "$LIVE_JSON" | python3 -c "import json,sys;b=(json.load(sys.stdin).get('build') or {});print(b.get('index_format','unknown'))")"
LIVE_SNAPSHOT="$(printf '%s' "$LIVE_JSON" | python3 -c "import json,sys;print(json.load(sys.stdin).get('snapshot_id','unknown'))")"
if [ "$FORMAT" != "$BIN_FORMAT" ] || [ "$FORMAT" != "$LIVE_FORMAT" ]; then
  echo "index format mismatch: manifest=$FORMAT binary=$BIN_FORMAT live=$LIVE_FORMAT" >&2
  exit 1
fi
if [ "$GEN" != "$LIVE_SNAPSHOT" ]; then
  echo "CURRENT ($GEN) != live snapshot ($LIVE_SNAPSHOT)" >&2
  exit 1
fi
if [ "$BIN_COMMIT" != "$LIVE_COMMIT" ] || [ "$BIN_VERSION" != "$LIVE_VERSION" ]; then
  echo "binary/live metadata mismatch: $BIN_COMMIT/$BIN_VERSION vs $LIVE_COMMIT/$LIVE_VERSION" >&2
  exit 1
fi

# Running binary bytes: /proc/<pid>/exe is the actual mapped executable.
RUN_PID="unknown"
RUN_PATH="unknown"
RUN_SHA="unknown"
RUN_MATCH=false
if [ -f "$BASE/run/serve.pid" ]; then
  RUN_PID="$(cat "$BASE/run/serve.pid" 2>/dev/null || echo unknown)"
  if [ "$RUN_PID" != "unknown" ] && [ -e "/proc/$RUN_PID/exe" ]; then
    RUN_PATH="$(readlink -f "/proc/$RUN_PID/exe" 2>/dev/null || echo unknown)"
    RUN_SHA="$(sha256sum "/proc/$RUN_PID/exe" 2>/dev/null | awk '{print $1}')"
    if [ "$RUN_SHA" = "$BIN_SHA" ] && [ "$RUN_PATH" = "$(readlink -f "$BIN")" ]; then
      RUN_MATCH=true
    fi
  fi
fi

# Web bytes actually served by the Rust static server (root mount).
WEB_SERVED_ENTRY="unknown"
WEB_SERVED_COMMIT="unknown"
WEB_SERVED_SHA="unknown"
WEB_SERVED_MATCH=false
SERVED_INDEX="$(curl -fsS "http://127.0.0.1:$PORT/index.html" 2>/dev/null || true)"
if [ -n "$SERVED_INDEX" ]; then
  WEB_SERVED_ENTRY="$(printf '%s' "$SERVED_INDEX" | grep -o 'assets/index-[^\"]*\.js' | head -1 || true)"
  WEB_SERVED_COMMIT="$(curl -fsS "http://127.0.0.1:$PORT/build-info.json" 2>/dev/null | python3 -c "import json,sys;print(json.load(sys.stdin).get('commit','unknown'))" 2>/dev/null || echo unknown)"
  if [ -n "$WEB_SERVED_ENTRY" ]; then
    WEB_SERVED_SHA="$(curl -fsS "http://127.0.0.1:$PORT/$WEB_SERVED_ENTRY" 2>/dev/null | sha256sum | awk '{print $1}')"
  fi
  if [ "$WEB_SERVED_ENTRY" = "$WEB_ENTRY" ] && [ "$WEB_SERVED_COMMIT" = "$WEB_COMMIT" ] && [ "$WEB_SERVED_SHA" = "$WEB_SHA" ]; then
    WEB_SERVED_MATCH=true
  fi
fi

SOURCE_MATCH=false
if [ "$BIN_COMMIT" != "unknown" ] && [ "$BIN_DIRTY" = "false" ] && [ "$BIN_DIRTY" = "$LIVE_DIRTY" ]; then
  SOURCE_MATCH=true
fi
BUILDER_COMPATIBLE=false
if [ "$BUILDER_COMMIT" = "$BIN_COMMIT" ] || [ "$BUILDER_COMMIT" = "unknown" ]; then
  BUILDER_COMPATIBLE=true
fi

python3 - "$OUT" "$SOURCE" "$BIN_COMMIT" "$BIN_VERSION" "$BIN_DIRTY" "$BIN_SHA" \
  "$WEB_COMMIT" "$WEB_ENTRY" "$WEB_SHA" "$WEB_INFO_SHA" "$GEN" "$FORMAT" \
  "$BUILDER_COMMIT" "$BUILDER_VERSION" "$BUILDER_DIRTY" "$BUILDER_COMPATIBLE" \
  "$LIVE_COMMIT" "$LIVE_VERSION" "$LIVE_DIRTY" "$LIVE_SNAPSHOT" "$LIVE_FORMAT" \
  "$RUN_PID" "$RUN_PATH" "$RUN_SHA" "$RUN_MATCH" \
  "$WEB_SERVED_ENTRY" "$WEB_SERVED_COMMIT" "$WEB_SERVED_SHA" "$WEB_SERVED_MATCH" \
  "$WAR_SHA" "$SOURCE_MATCH" <<'PY'
import json, sys
(a, source, bin_commit, bin_version, bin_dirty, bin_sha,
 web_commit, web_entry, web_sha, web_info_sha, gen, fmt,
 builder_commit, builder_version, builder_dirty, builder_compatible,
 live_commit, live_version, live_dirty, live_snapshot, live_format,
 run_pid, run_path, run_sha, run_match,
 served_entry, served_commit, served_sha, served_match,
 war_sha, source_match) = sys.argv[1:]
to_bool = lambda s: s == "true"
artifact_verified = to_bool(run_match)
web_served_verified = to_bool(served_match)
source_metadata_match = to_bool(source_match)
with open(a, "w", encoding="utf-8") as f:
    json.dump({
        "source_commit": source,
        "binary": {
            "commit": bin_commit, "version": bin_version, "dirty": bin_dirty,
            "sha256": bin_sha,
        },
        "web": {
            "commit": web_commit, "entry": web_entry, "sha256": web_sha,
            "build_info_sha256": web_info_sha,
        },
        "index": {
            "generation": gen, "format": int(fmt),
            "builder_commit": builder_commit,
            "builder_version": builder_version,
            "builder_dirty": builder_dirty,
            "builder_compatible": to_bool(builder_compatible),
        },
        "live_backend": {
            "commit": live_commit, "version": live_version, "dirty": live_dirty,
            "snapshot_id": live_snapshot, "index_format": int(live_format),
        },
        "running_binary": {
            "pid": run_pid, "path": run_path, "sha256": run_sha,
            "matches_disk": artifact_verified,
        },
        "web_served": {
            "entry": served_entry, "commit": served_commit, "sha256": served_sha,
            "matches_disk": web_served_verified,
        },
        "war_sha256": war_sha or None,
        "war_verified": False,
        "source_metadata_match": source_metadata_match,
        "artifact_bytes_verified": artifact_verified,
        "web_served_verified": web_served_verified,
        "disk_live_consistent": source_metadata_match and artifact_verified and web_served_verified,
    }, f, indent=2, sort_keys=True)
    f.write("\n")
PY

cat "$OUT"
