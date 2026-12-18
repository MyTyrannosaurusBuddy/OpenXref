#!/usr/bin/env bash
# Extract a release tarball into a clean directory, require every packaged
# file, and verify SHA256SUMS covers the extracted tree exactly. Prints the
# extracted root path.
# Usage: verify-archive.sh <tarball> <output-dir>
set -euo pipefail

tarball="${1:?usage: $0 <tarball> <output-dir>}"
out="${2:?usage: $0 <tarball> <output-dir>}"
if command -v cygpath >/dev/null 2>&1; then
    tarball="$(cygpath -u "$tarball")"
    out="$(cygpath -u "$out")"
fi
name="$(basename "$tarball" .tar.gz)"
root="$out/$name"

if [ -n "${PYTHON:-}" ]; then
    py="$PYTHON"
elif command -v python3 >/dev/null 2>&1; then
    py=python3
else
    py=python
fi
"$py" "$(dirname "$0")/verify-archive-members.py" "$tarball" "$name"

rm -rf "$root"
mkdir -p "$out"
tar -xzf "$tarball" -C "$out"

for required in README.md LICENSE THIRD-PARTY.md SHA256SUMS RELEASE-INFO.json api-v1.md compatibility.md web/index.html; do
    if [ ! -f "$root/$required" ]; then
        echo "missing $required in $name" >&2
        exit 1
    fi
done
if [ ! -f "$root/xref" ] && [ ! -f "$root/xref.exe" ]; then
    echo "missing xref/xref.exe in $name" >&2
    exit 1
fi

py_root="$root"
if command -v cygpath >/dev/null 2>&1; then
    py_root="$(cygpath -w "$root")"
fi
"$py" "$(dirname "$0")/verify-manifest.py" "$py_root"

echo "$root"
