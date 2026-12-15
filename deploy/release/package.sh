#!/usr/bin/env bash
# Build one release bundle from an already-built CLI and web dist.
# Usage: package.sh <version> <os-label> [output-dir]
set -euo pipefail

if [ "$#" -lt 2 ]; then
    echo "usage: $0 <version> <os-label> [output-dir]" >&2
    exit 2
fi

version="$1"
os_label="$2"
out_dir="${3:-dist}"

root_dir="$(cd "$(dirname "$0")" && pwd)"
if printf '%s' "$version" | grep -Eq '^ci-[0-9a-f]{7,40}$'; then
    :
elif ! bash "$root_dir/validate-version.sh" "$version" >/dev/null; then
    echo "invalid version label: $version" >&2
    exit 1
fi
if ! printf '%s' "$os_label" | grep -Eq '^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$'; then
    echo "invalid os label: $os_label" >&2
    exit 1
fi
case "$out_dir" in
    "" | "/" | "." | ".." | *".."*)
        echo "invalid output directory: $out_dir" >&2
        exit 1
        ;;
esac
name="openxref-${version}-${os_label}"
root="${out_dir}/${name}"

if [ -n "${XREF_BIN:-}" ]; then
    bin="$XREF_BIN"
elif [ -f target/release/xref ]; then
    bin=target/release/xref
elif [ -f target/release/xref.exe ]; then
    bin=target/release/xref.exe
else
    echo "missing target/release/xref (or xref.exe); set XREF_BIN to override" >&2
    exit 1
fi
if [ ! -f web/dist/index.html ]; then
    echo "missing web/dist/index.html; run npm run build in web/" >&2
    exit 1
fi

rm -rf "$root"
mkdir -p "$root/web"
cp "$bin" "$root/"
cp -R web/dist/. "$root/web/"
cp README.md LICENSE THIRD-PARTY.md "$root/"
cp docs/api-v1.md docs/compatibility.md "$root/"

if [ -n "${PYTHON:-}" ]; then
    py="$PYTHON"
elif command -v python3 >/dev/null 2>&1; then
    py=python3
else
    py=python
fi

"$py" - "$root" <<'PY'
import hashlib
import sys
from pathlib import Path

root = Path(sys.argv[1])
lines = []
for path in sorted(root.rglob("*")):
    rel = path.relative_to(root).as_posix()
    if path.is_file() and rel != "SHA256SUMS":
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        lines.append(f"{digest}  {rel}")
(root / "SHA256SUMS").write_text("\n".join(lines) + "\n", encoding="utf-8")
PY

tar -czf "${out_dir}/${name}.tar.gz" -C "$out_dir" "$name"
echo "${out_dir}/${name}.tar.gz"
