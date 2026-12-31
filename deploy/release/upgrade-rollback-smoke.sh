#!/usr/bin/env bash
# Local release-bundle upgrade/rollback compatibility gate.
# Usage:
#   upgrade-rollback-smoke.sh [--dry-run] <old-tarball> <new-tarball>
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
if [ -n "${PYTHON:-}" ]; then
    py="$PYTHON"
elif command -v python3 >/dev/null 2>&1; then
    py=python3
else
    py=python
fi
exec "$py" "$root/upgrade-rollback-smoke.py" "$@"
