#!/usr/bin/env bash
# Write a deterministic artifact manifest for the current deployment.
# Distinguishes source-metadata match, running-binary bytes, disk web hashes,
# and actually served web resources. No timestamps/credentials are recorded.
set -euo pipefail

BASE="${OPENXREF_HOME:-$HOME/openxref}"
PROJECT="${OPENXREF_PROJECT:-xnu}"
INDEX="${OPENXREF_INDEX_DIR:-$BASE/index/$PROJECT}"
WEB="${OPENXREF_WEB:-$BASE/web}"
BIN="${OPENXREF_BIN:-$BASE/bin/xref}"
OUT="${OPENXREF_MANIFEST:-$BASE/deploy/artifact-manifest.json}"
PORT="${OPENXREF_PORT:-7891}"
WAR="${OPENXREF_WAR:-$BASE/deploy/openxref.war}"
PIDFILE="${OPENXREF_PIDFILE:-$BASE/run/serve.pid}"
SOURCE_FILE="${OPENXREF_SOURCE_COMMIT_FILE:-$BASE/deploy/SOURCE_COMMIT}"
SOURCE_DIRTY_FILE="${OPENXREF_SOURCE_DIRTY_FILE:-$BASE/deploy/SOURCE_DIRTY}"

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
SOURCE="$(cat "$SOURCE_FILE" 2>/dev/null | tr -d '[:space:]' || true)"
[ -n "$SOURCE" ] || SOURCE=unknown
# External git evidence is authoritative, not the binary's self-reported
# build-info. It can come from a git checkout path, explicit env commit/dirty,
# or deployment-side SOURCE_COMMIT/SOURCE_DIRTY files (written by the deployer
# from git). Missing/unknown dirty never matches.
EXTERNAL_COMMIT="unknown"
EXTERNAL_DIRTY="unknown"
if [ -n "${OPENXREF_SOURCE_GIT_DIR:-}" ]; then
  if git -C "$OPENXREF_SOURCE_GIT_DIR" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    EXTERNAL_COMMIT="$(git -C "$OPENXREF_SOURCE_GIT_DIR" rev-parse HEAD 2>/dev/null || echo unknown)"
    if EXTERNAL_STATUS="$(git -C "$OPENXREF_SOURCE_GIT_DIR" status --porcelain 2>/dev/null)"; then
      if [ -n "$EXTERNAL_STATUS" ]; then EXTERNAL_DIRTY=true; else EXTERNAL_DIRTY=false; fi
    else
      EXTERNAL_DIRTY=unknown
    fi
  fi
elif [ -n "${OPENXREF_EXTERNAL_GIT_COMMIT:-}" ]; then
  EXTERNAL_COMMIT="$OPENXREF_EXTERNAL_GIT_COMMIT"
  if [ -n "${OPENXREF_EXTERNAL_GIT_DIRTY:-}" ]; then
    EXTERNAL_DIRTY="$OPENXREF_EXTERNAL_GIT_DIRTY"
  fi
else
  EXTERNAL_COMMIT="$SOURCE"
  if [ -n "${OPENXREF_EXTERNAL_GIT_DIRTY:-}" ]; then
    EXTERNAL_DIRTY="$OPENXREF_EXTERNAL_GIT_DIRTY"
  elif [ -f "$SOURCE_DIRTY_FILE" ]; then
    EXTERNAL_DIRTY="$(tr -d '[:space:]' < "$SOURCE_DIRTY_FILE")"
  fi
fi
if ! printf '%s' "$EXTERNAL_COMMIT" | grep -Eq '^[0-9a-f]{40}$'; then
  EXTERNAL_COMMIT_INVALID=true
fi
if [ "${EXTERNAL_COMMIT_INVALID:-false}" = "true" ]; then
  EXTERNAL_MATCH_COMMIT=unknown
else
  EXTERNAL_MATCH_COMMIT="$EXTERNAL_COMMIT"
fi
SOURCE_MATCHES_EXTERNAL=false
if [ "$SOURCE" != "unknown" ] && [ "$EXTERNAL_MATCH_COMMIT" != "unknown" ] \
   && printf '%s' "$SOURCE" | grep -Eq '^[0-9a-f]{7,40}$' \
   && [[ "$EXTERNAL_MATCH_COMMIT" == "$SOURCE"* ]]; then
  SOURCE_MATCHES_EXTERNAL=true
fi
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
PIDFILE_EXE_MATCH=false
if [ -f "$PIDFILE" ]; then
  RUN_PID="$(cat "$PIDFILE" 2>/dev/null || echo unknown)"
  if [ "$RUN_PID" != "unknown" ] && [ -e "/proc/$RUN_PID/exe" ]; then
    RUN_PATH="$(readlink -f "/proc/$RUN_PID/exe" 2>/dev/null || echo unknown)"
    RUN_SHA="$(sha256sum "/proc/$RUN_PID/exe" 2>/dev/null | awk '{print $1}')"
    if [ "$RUN_SHA" = "$BIN_SHA" ] && [ "$RUN_PATH" = "$(readlink -f "$BIN")" ]; then
      PIDFILE_EXE_MATCH=true
    fi
  fi
fi

# Bind the pidfile PID to the process actually listening on PORT.
LISTEN_PID=""
if command -v ss >/dev/null 2>&1; then
  LISTEN_PID="$(ss -ltnp "sport = :$PORT" 2>/dev/null \
    | grep -o 'pid=[0-9]*' | head -1 | cut -d= -f2 || true)"
fi
if [ -z "$LISTEN_PID" ] && [ "$RUN_PID" != "unknown" ]; then
  PORT_HEX="$(printf '%04X' "$PORT")"
  for table in /proc/net/tcp /proc/net/tcp6; do
    [ -f "$table" ] || continue
    while read -r inode; do
      [ -n "$inode" ] || continue
      if ls -l "/proc/$RUN_PID/fd" 2>/dev/null | grep -q "socket:\[$inode\]"; then
        LISTEN_PID="$RUN_PID"
        break 2
      fi
    done < <(awk -v p=":$PORT_HEX" '$4=="0A" && index($2,p)>0 {print $10}' "$table")
  done
fi
RUNTIME_SERVICE_VERIFIED=false
if [ "$PIDFILE_EXE_MATCH" = "true" ] && [ -n "$LISTEN_PID" ] && [ "$LISTEN_PID" = "$RUN_PID" ]; then
  RUNTIME_SERVICE_VERIFIED=true
fi
ARTIFACT_MATCH=false
if [ "$PIDFILE_EXE_MATCH" = "true" ] && [ "$RUNTIME_SERVICE_VERIFIED" = "true" ]; then
  ARTIFACT_MATCH=true
fi

# Web bytes actually served by the Rust static server (root mount).
WEB_SERVED_ENTRY="unknown"
WEB_SERVED_COMMIT="unknown"
WEB_SERVED_SHA="unknown"
WEB_SERVED_INDEX_SHA="unknown"
WEB_SERVED_INFO_SHA="unknown"
INDEX_HTML_MATCH=false
INFO_JSON_MATCH=false
WEB_SERVED_MATCH=false
DISK_INDEX_SHA="$(sha256sum "$WEB/index.html" | awk '{print $1}')"
TMP_WEB="$(mktemp -d)"
trap 'rm -rf "$TMP_WEB"' EXIT
if curl -fsS -o "$TMP_WEB/index.html" "http://127.0.0.1:$PORT/index.html" 2>/dev/null; then
  WEB_SERVED_INDEX_SHA="$(sha256sum "$TMP_WEB/index.html" | awk '{print $1}')"
  WEB_SERVED_ENTRY="$(grep -o 'assets/index-[^\"]*\.js' "$TMP_WEB/index.html" | head -1 || true)"
  if curl -fsS -o "$TMP_WEB/build-info.json" "http://127.0.0.1:$PORT/build-info.json" 2>/dev/null; then
    WEB_SERVED_INFO_SHA="$(sha256sum "$TMP_WEB/build-info.json" | awk '{print $1}')"
    WEB_SERVED_COMMIT="$(python3 -c "import json,sys;print(json.load(open(sys.argv[1])).get('commit','unknown'))" "$TMP_WEB/build-info.json" 2>/dev/null || echo unknown)"
  fi
  if [ -n "$WEB_SERVED_ENTRY" ]; then
    if curl -fsS -o "$TMP_WEB/entry.js" "http://127.0.0.1:$PORT/$WEB_SERVED_ENTRY" 2>/dev/null; then
      WEB_SERVED_SHA="$(sha256sum "$TMP_WEB/entry.js" | awk '{print $1}')"
    fi
  fi
  [ "$WEB_SERVED_INDEX_SHA" = "$DISK_INDEX_SHA" ] && INDEX_HTML_MATCH=true
  [ "$WEB_SERVED_INFO_SHA" = "$WEB_INFO_SHA" ] && INFO_JSON_MATCH=true
  if [ "$WEB_SERVED_ENTRY" = "$WEB_ENTRY" ] \
    && [ "$WEB_SERVED_COMMIT" = "$WEB_COMMIT" ] \
    && [ "$WEB_SERVED_SHA" = "$WEB_SHA" ] \
    && [ "$INDEX_HTML_MATCH" = "true" ] \
    && [ "$INFO_JSON_MATCH" = "true" ]; then
    WEB_SERVED_MATCH=true
  fi
fi

SOURCE_MATCH="$(bash "$(dirname "$0")/source-match.sh" \
  "$EXTERNAL_MATCH_COMMIT" "$BIN_COMMIT" "$LIVE_COMMIT" "$BIN_DIRTY" "$LIVE_DIRTY" "$EXTERNAL_DIRTY")"
if [ "$SOURCE" != "unknown" ] && [ "$SOURCE_MATCHES_EXTERNAL" != "true" ]; then
  SOURCE_MATCH=false
fi
# Compatibility is the already-checked index format, not builder commit.
INDEX_FORMAT_COMPATIBLE=true
if [ "$BUILDER_COMMIT" = "unknown" ]; then
  BUILDER_COMMIT_MATCHES="null"
elif [ "$BUILDER_COMMIT" = "$BIN_COMMIT" ]; then
  BUILDER_COMMIT_MATCHES=true
else
  BUILDER_COMMIT_MATCHES=false
fi

python3 - "$OUT" "$PROJECT" "$SOURCE" "$BIN_COMMIT" "$BIN_VERSION" "$BIN_DIRTY" "$BIN_SHA" \
  "$WEB_COMMIT" "$WEB_ENTRY" "$WEB_SHA" "$WEB_INFO_SHA" "$GEN" "$FORMAT" \
  "$BUILDER_COMMIT" "$BUILDER_VERSION" "$BUILDER_DIRTY" "$INDEX_FORMAT_COMPATIBLE" "$BUILDER_COMMIT_MATCHES" \
  "$LIVE_COMMIT" "$LIVE_VERSION" "$LIVE_DIRTY" "$LIVE_SNAPSHOT" "$LIVE_FORMAT" \
  "$RUN_PID" "$RUN_PATH" "$RUN_SHA" "$PIDFILE_EXE_MATCH" "$LISTEN_PID" "$RUNTIME_SERVICE_VERIFIED" "$ARTIFACT_MATCH" \
  "$WEB_SERVED_ENTRY" "$WEB_SERVED_COMMIT" "$WEB_SERVED_SHA" "$WEB_SERVED_INDEX_SHA" "$WEB_SERVED_INFO_SHA" \
  "$INDEX_HTML_MATCH" "$INFO_JSON_MATCH" "$WEB_SERVED_MATCH" \
  "$WAR_SHA" "$SOURCE_MATCH" "$EXTERNAL_COMMIT" "$EXTERNAL_DIRTY" "$SOURCE_MATCHES_EXTERNAL" <<'PY'
import json, sys
(a, project, source, bin_commit, bin_version, bin_dirty, bin_sha,
 web_commit, web_entry, web_sha, web_info_sha, gen, fmt,
 builder_commit, builder_version, builder_dirty, format_compatible, builder_matches,
 live_commit, live_version, live_dirty, live_snapshot, live_format,
 run_pid, run_path, run_sha, pidfile_match, listen_pid, service_verified, artifact_match,
 served_entry, served_commit, served_sha, served_index_sha, served_info_sha,
 index_html_match, info_json_match, served_match,
 war_sha, source_match, external_git_commit, external_git_dirty, source_matches_external) = sys.argv[1:]
to_bool = lambda s: s == "true"
artifact_verified = to_bool(artifact_match)
web_served_verified = to_bool(served_match)
source_metadata_match = to_bool(source_match)

def source_matches(expected, observed):
    return (
        expected != "unknown"
        and len(expected) >= 7
        and all(c in "0123456789abcdef" for c in expected)
        and observed.startswith(expected)
    )
with open(a, "w", encoding="utf-8") as f:
    json.dump({
        "project": project,
        "source_commit": source,
        "source_metadata": {
            "expected_source_commit": source,
            "external_git_commit": external_git_commit,
            "external_git_dirty": external_git_dirty,
            "source_file_matches_external": to_bool(source_matches_external),
            "observed_binary_commit": bin_commit,
            "observed_live_commit": live_commit,
            "expected_matches_binary": source_matches(external_git_commit, bin_commit),
            "expected_matches_live": source_matches(external_git_commit, live_commit),
            "binary_clean": bin_dirty == "false",
            "live_clean": live_dirty == "false",
            "external_clean": external_git_dirty == "false",
            "match": source_metadata_match,
        },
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
            "index_format_compatible": to_bool(format_compatible),
            "builder_commit": builder_commit,
            "builder_version": builder_version,
            "builder_dirty": builder_dirty,
            "builder_commit_matches_binary": (
                None if builder_matches == "null" else to_bool(builder_matches)
            ),
        },
        "live_backend": {
            "commit": live_commit, "version": live_version, "dirty": live_dirty,
            "snapshot_id": live_snapshot, "index_format": int(live_format),
        },
        "running_binary": {
            "pid": run_pid, "path": run_path, "sha256": run_sha,
            "pidfile_exe_matches_disk": to_bool(pidfile_match),
            "listening_pid": listen_pid or None,
            "runtime_service_verified": to_bool(service_verified),
            "matches_disk": artifact_verified,
        },
        "web_served": {
            "entry": served_entry, "commit": served_commit, "sha256": served_sha,
            "index_html_sha256": served_index_sha,
            "build_info_sha256": served_info_sha,
            "index_html_sha_match": to_bool(index_html_match),
            "build_info_sha_match": to_bool(info_json_match),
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
