#!/usr/bin/env bash
# Show the OpenXref process and the live snapshot summary.
set -euo pipefail

BASE="${OPENXREF_HOME:-$HOME/openxref}"
PORT="${OPENXREF_PORT:-7891}"
PID_FILE="$BASE/run/serve.pid"

if [ -f "$PID_FILE" ]; then
  pid="$(cat "$PID_FILE" 2>/dev/null || true)"
  if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
    echo "pid: $pid"
    ps -o pid,etime,rss,cmd -p "$pid"
  else
    echo "pid: stale"
  fi
else
  echo "pid: not running"
fi

if [ -f "$BASE/index/xnu/CURRENT" ]; then
  echo "snapshot: $(cat "$BASE/index/xnu/CURRENT")"
fi
curl -fsS "http://127.0.0.1:$PORT/api/v1/stats" || true
echo
