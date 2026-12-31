#!/usr/bin/env bash
# Smoke an extracted release bundle from a clean temp directory.
# Usage: install-smoke.sh <install-root> [port] [expected-commit]
# An omitted/empty/0 port selects a free loopback port dynamically.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
if [ -n "${PYTHON:-}" ]; then
    py="$PYTHON"
elif command -v python3 >/dev/null 2>&1; then
    py=python3
elif command -v python >/dev/null 2>&1; then
    py=python
else
    echo "install smoke error: python3/python is required" >&2
    exit 1
fi
exec "$py" "$root/install-smoke.py" "$@"
