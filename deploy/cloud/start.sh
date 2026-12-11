#!/usr/bin/env bash
# Start the OpenXref HTTP server for the xnu index.
set -euo pipefail

BASE="${OPENXREF_HOME:-$HOME/openxref}"
PORT="${OPENXREF_PORT:-7891}"
PID_FILE="$BASE/run/serve.pid"
LOG="$BASE/logs/serve.log"
INDEX="$BASE/index/xnu"
WEB="$BASE/web"

if [ ! -f "$INDEX/CURRENT" ]; then
  echo "refusing to start: $INDEX/CURRENT does not exist" >&2
  exit 1
fi

if [ -f "$PID_FILE" ]; then
  old="$(cat "$PID_FILE" 2>/dev/null || true)"
  if [ -n "$old" ] && kill -0 "$old" 2>/dev/null; then
    echo "already running: pid $old"
    exit 0
  fi
fi

mkdir -p "$BASE/run" "$BASE/logs"
cd "$BASE"
nohup env RAYON_NUM_THREADS="${RAYON_NUM_THREADS:-8}" \
  "$BASE/bin/xref" serve \
  -i "$INDEX" \
  -p "$PORT" \
  --bind 127.0.0.1 \
  --static-dir "$WEB" \
  >>"$LOG" 2>&1 </dev/null &
pid=$!
echo "$pid" >"$PID_FILE"

for _ in $(seq 1 50); do
  if curl -fsS "http://127.0.0.1:$PORT/api/v1/stats" >/dev/null 2>&1; then
    echo "started: pid $pid, http://127.0.0.1:$PORT"
    exit 0
  fi
  sleep 0.2
done
echo "started pid $pid but API did not answer yet; see $LOG" >&2
exit 1
