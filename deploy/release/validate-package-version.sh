#!/usr/bin/env bash
# Full-string package version/CI label validator (no line-based grep).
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
pattern = r"(?:v[0-9A-Za-z][0-9A-Za-z._-]{0,63}|ci-[0-9a-f]{7,40})"
if not re.fullmatch(pattern, value):
    print("invalid package version label", file=sys.stderr)
    raise SystemExit(1)
print(value)
PY
