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

if [ -n "${OPENXREF_BUILD_COMMIT:-}" ] || [ -n "${OPENXREF_BUILD_DIRTY:-}" ]; then
    echo "external OPENXREF_BUILD_COMMIT/OPENXREF_BUILD_DIRTY overrides are not accepted in release packaging" >&2
    exit 1
fi

script_dir="$(cd "$(dirname "$0")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"

if [ -n "${PYTHON:-}" ]; then
    py="$PYTHON"
elif command -v python3 >/dev/null 2>&1; then
    py=python3
else
    py=python
fi

# External git evidence is authoritative for package identity. A source
# bundle without git metadata is unverified and cannot enter a verified
# package. git status --porcelain includes untracked files.
if ! git -C "$repo_root" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    echo "release packaging requires external git evidence (no git checkout at $repo_root); source-bundle builds are unverified" >&2
    exit 1
fi
external_commit="$(git -C "$repo_root" rev-parse HEAD 2>/dev/null || true)"
if ! printf '%s' "$external_commit" | grep -Eq '^[0-9a-f]{40}$'; then
    echo "release packaging requires a full 40-hex git HEAD, got '$external_commit'" >&2
    exit 1
fi
if ! external_status="$(git -C "$repo_root" status --porcelain 2>/dev/null)"; then
    echo "cannot read git status from $repo_root; source tree is unverified" >&2
    exit 1
fi
if [ -n "$external_status" ]; then
    echo "refusing to package a dirty working tree (git status --porcelain includes untracked files):" >&2
    printf '%s\n' "$external_status" | head -20 >&2
    exit 1
fi

if [ -n "${XREF_BIN:-}" ]; then
    candidate="$XREF_BIN"
elif [ -f target/release/xref.exe ]; then
    # Prefer the real Windows cargo artifact: Git Bash/MSYS `test -f
    # target/release/xref` also resolves to xref.exe, which would otherwise
    # hand Python a nonexistent no-suffix path and fail provenance validation.
    candidate=target/release/xref.exe
elif [ -f target/release/xref ]; then
    candidate=target/release/xref
else
    echo "missing target/release/xref (or xref.exe); set XREF_BIN to a cargo release artifact" >&2
    exit 1
fi
"$py" - "$repo_root" "$candidate" <<'PY'
import sys
from pathlib import Path

repo = Path(sys.argv[1]).resolve()
candidate = Path(sys.argv[2])
if not candidate.is_file():
    raise SystemExit(f"XREF_BIN artifact does not exist: {candidate}")
resolved = candidate.resolve()
try:
    rel = resolved.relative_to(repo / "target")
except ValueError:
    raise SystemExit(
        f"XREF_BIN must resolve to a cargo release artifact under {repo / 'target'}: {resolved}"
    )
parts = rel.parts
if not parts or parts[-1] not in ("xref", "xref.exe"):
    raise SystemExit(f"XREF_BIN has unexpected artifact name: {resolved}")
if not ((len(parts) == 2 and parts[0] == "release") or (len(parts) == 3 and parts[1] == "release")):
    raise SystemExit(
        f"XREF_BIN must be target/release/xref(.exe) or target/<triple>/release/xref(.exe): {resolved}"
    )
PY
bin="$candidate"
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

# Release identity is derived from the locally built binary (never from an
# external archive during verification) and embedded in the archive so the
# external SHA-256 manifest can bind build SHA/platform/version without
# executing binaries from an archive.
if ! build_info="$("$bin" build-info 2>/dev/null)"; then
    echo "failed to read build-info from $bin for release identity" >&2
    exit 1
fi
export OPENXREF_BUILD_INFO="$build_info"
"$py" - "$root" "$version" "$os_label" "$external_commit" <<'PY'
import hashlib
import json
import os
import re
import sys
from pathlib import Path

root = Path(sys.argv[1])
version = sys.argv[2]
platform = sys.argv[3]
external_commit = sys.argv[4]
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
if not re.fullmatch(r"[0-9a-f]{40}", external_commit):
    raise SystemExit(f"invalid external git commit: {external_commit!r}")
if not re.fullmatch(r"[0-9a-f]{40}", build_sha):
    raise SystemExit(f"invalid build commit from xref build-info: {build_sha!r}")
if build_sha != external_commit:
    raise SystemExit(
        f"binary build-info commit {build_sha!r} does not match external git HEAD {external_commit!r}; refusing unverified/mismatched binary"
    )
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
    "build_sha": external_commit,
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
