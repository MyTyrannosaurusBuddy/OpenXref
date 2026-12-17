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
if ! bash "$root_dir/validate-package-version.sh" "$version" >/dev/null; then
    echo "invalid version label: $version" >&2
    exit 1
fi
if ! bash "$root_dir/validate-os-label.sh" "$os_label" >/dev/null; then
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

# Release identity is derived from the locally built binary (never from an
# external archive during verification) and embedded in the archive so the
# external SHA-256 manifest can bind build SHA/platform/version without
# executing binaries from an archive.
if ! build_info="$("$bin" build-info 2>/dev/null)"; then
    echo "failed to read build-info from $bin for release identity" >&2
    exit 1
fi
export OPENXREF_BUILD_INFO="$build_info"
"$py" - "$root" "$version" "$os_label" <<'PY'
import hashlib
import json
import os
import re
import sys
from pathlib import Path

root = Path(sys.argv[1])
version = sys.argv[2]
platform = sys.argv[3]
binaries = [path for path in (root / "xref", root / "xref.exe") if path.is_file()]
if len(binaries) != 1:
    raise SystemExit(
        f"expected exactly one packaged binary xref or xref.exe in {root}, found {[p.name for p in binaries]}"
    )
binary_path = binaries[0]
fields = {}
for line in os.environ["OPENXREF_BUILD_INFO"].splitlines():
    if ":" in line:
        key, value = line.split(":", 1)
        fields[key.strip()] = value.strip()
build_sha = fields.get("commit", "")
dirty = fields.get("dirty", "")
build_version = fields.get("version", "")
index_format = fields.get("index_format", "")
if not re.fullmatch(r"[0-9a-f]{40}", build_sha):
    raise SystemExit(f"invalid build commit from xref build-info: {build_sha!r}")
if dirty != "false":
    raise SystemExit(
        f"refusing to package a binary with dirty/unknown build provenance (dirty={dirty!r}); build from a clean commit"
    )
if not re.fullmatch(r"[0-9]+\d*", index_format):
    raise SystemExit(f"invalid index_format from xref build-info: {index_format!r}")
if not build_version:
    raise SystemExit("missing version from xref build-info")
binary_name = binary_path.name
if binary_name not in ("xref", "xref.exe"):
    raise SystemExit(f"unexpected packaged binary name: {binary_name!r}")
identity = {
    "schema_version": 1,
    "kind": "openxref-release-identity",
    "version": version,
    "platform": platform,
    "build_sha": build_sha,
    "build_version": build_version,
    "index_format": int(index_format),
    "binary": binary_name,
    "binary_sha256": hashlib.sha256(binary_path.read_bytes()).hexdigest(),
    "dirty": False,
}
(root / "RELEASE-INFO.json").write_text(
    json.dumps(identity, indent=2, sort_keys=True) + "\n", encoding="utf-8"
)
PY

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
