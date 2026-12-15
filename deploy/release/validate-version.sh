#!/usr/bin/env bash
# Validate a release version label as one safe line. Prints the label on
# success. Usage: validate-version.sh <label>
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
if not re.fullmatch(r"v[0-9A-Za-z][0-9A-Za-z._-]{0,63}", value):
    print(
        "invalid version label: expected a single line matching "
        "v[0-9A-Za-z][0-9A-Za-z._-]{0,63}",
        file=sys.stderr,
    )
    raise SystemExit(1)
print(value)
PY
