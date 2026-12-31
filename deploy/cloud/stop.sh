#!/usr/bin/env bash
# Stop the OpenXref HTTP server.
set -euo pipefail

BASE="${OPENXREF_HOME:-$HOME/openxref}"
PID_FILE="$BASE/run/serve.pid"

if [ ! -f "$PID_FILE" ]; then
  echo "not running: no pid file"
  exit 0
fi

pid="$(cat "$PID_FILE" 2>/dev/null || true)"
if [ -z "$pid" ] || ! kill -0 "$pid" 2>/dev/null; then
  echo "not running: stale pid file"
  rm -f "$PID_FILE"
  exit 0
fi

kill "$pid"
for _ in $(seq 1 50); do
  if ! kill -0 "$pid" 2>/dev/null; then
    rm -f "$PID_FILE"
    echo "stopped: pid $pid"
    exit 0
  fi
  sleep 0.2
done
echo "still running after SIGTERM: pid $pid" >&2
exit 1
