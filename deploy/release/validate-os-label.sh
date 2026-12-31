#!/usr/bin/env bash
# Full-string OS label validator (single safe path component).
set -euo pipefail

value="${1-}"
if [ -n "${PYTHON:-}" ]; then
    py="$PYTHON"
elif command -v python3 >/dev/null 2>&1; then
    py=python3
else
    py=python
fi
"$py" - "$value" <<'PY'
import re
import sys

value = sys.argv[1]
if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}", value):
    print("invalid OS label", file=sys.stderr)
    raise SystemExit(1)
print(value)
PY
