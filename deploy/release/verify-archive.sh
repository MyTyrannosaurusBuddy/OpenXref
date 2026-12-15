#!/usr/bin/env bash
# Extract a release tarball into a clean directory, require every packaged
# file, and verify SHA256SUMS portably. Prints the extracted root path.
# Usage: verify-archive.sh <tarball> <output-dir>
set -euo pipefail

tarball="${1:?usage: $0 <tarball> <output-dir>}"
out="${2:?usage: $0 <tarball> <output-dir>}"
name="$(basename "$tarball" .tar.gz)"
out="$out"
if command -v cygpath >/dev/null 2>&1; then
    out="$(cygpath -u "$out")"
fi
root="$out/$name"

rm -rf "$root"
mkdir -p "$out"
tar -xzf "$tarball" -C "$out"

for required in README.md LICENSE THIRD-PARTY.md SHA256SUMS api-v1.md compatibility.md web/index.html; do
    if [ ! -f "$root/$required" ]; then
        echo "missing $required in $name" >&2
        exit 1
    fi
done
if [ ! -f "$root/xref" ] && [ ! -f "$root/xref.exe" ]; then
    echo "missing xref/xref.exe in $name" >&2
    exit 1
fi

if [ -n "${PYTHON:-}" ]; then
    py="$PYTHON"
elif command -v python3 >/dev/null 2>&1; then
    py=python3
else
    py=python
fi
py_root="$root"
if command -v cygpath >/dev/null 2>&1; then
    py_root="$(cygpath -w "$root")"
fi
"$py" - "$py_root" <<'PY'
import hashlib
import sys
from pathlib import Path

root = Path(sys.argv[1])
sums = (root / "SHA256SUMS").read_text(encoding="utf-8")
for line in sums.splitlines():
    if not line.strip():
        continue
    digest, rel = line.split("  ", 1)
    path = root / rel
    actual = hashlib.sha256(path.read_bytes()).hexdigest()
    if actual != digest:
        raise SystemExit(f"checksum mismatch for {rel}")
PY

echo "$root"
