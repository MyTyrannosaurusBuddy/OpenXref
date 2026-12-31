#!/usr/bin/env bash
# Positive/negative cases for verify-archive.sh using tiny fake packages.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

py() {
    if [ -n "${PYTHON:-}" ]; then
        "$PYTHON" "$@"
    elif command -v python3 >/dev/null 2>&1; then
        python3 "$@"
    else
        python "$@"
    fi
}

write_identity() {
    local dir="$1"
    py - "$dir" <<'PY'
import hashlib
import json
import sys
from pathlib import Path

root = Path(sys.argv[1])
binary = root / "xref"
identity = {
    "schema_version": 1,
    "kind": "openxref-release-identity",
    "version": "v0.1.0",
    "platform": "linux",
    "build_sha": "a" * 40,
    "build_version": "0.1.0",
    "index_format": 21,
    "binary": "xref",
    "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
    "dirty": False,
}
(root / "RELEASE-INFO.json").write_text(
    json.dumps(identity, indent=2, sort_keys=True) + "\n", encoding="utf-8"
)
PY
}

make_pkg() {
    local dir="$tmp/$1"
    rm -rf "$dir"
    mkdir -p "$dir/web"
    printf 'bin' > "$dir/xref"
    printf 'readme' > "$dir/README.md"
    printf 'license' > "$dir/LICENSE"
    printf 'notice' > "$dir/THIRD-PARTY.md"
    printf 'api' > "$dir/api-v1.md"
    printf 'compat' > "$dir/compatibility.md"
    printf 'html' > "$dir/web/index.html"
    write_identity "$dir"
    echo "$dir"
}

write_sums() {
    local dir="$1"
    shift
    local -a files=("$@")
    py - "$dir" "${files[@]}" <<'PY'
import hashlib
import sys
from pathlib import Path

root = Path(sys.argv[1])
lines = []
for rel in sys.argv[2:]:
    path = root / rel
    lines.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {rel}")
(root / "SHA256SUMS").write_text("\n".join(lines) + "\n", encoding="utf-8")
PY
}

pack() {
    local dir="$1"
    tar -czf "$dir.tar.gz" -C "$tmp" "$(basename "$dir")"
}

expect_ok() {
    local tarball="$1"
    bash "$root/verify-archive.sh" "$tarball" "$tmp/out" >/dev/null
}

expect_fail() {
    local tarball="$1" why="$2"
    if bash "$root/verify-archive.sh" "$tarball" "$tmp/out" >/dev/null 2>&1; then
        echo "expected archive rejection: $why" >&2
        exit 1
    fi
}

expect_members_ok() {
    local tarball="$1" root_name="$2"
    py "$root/verify-archive-members.py" "$tarball" "$root_name" >/dev/null
}

expect_members_fail() {
    local tarball="$1" root_name="$2" why="$3"
    local out
    if out="$(py "$root/verify-archive-members.py" "$tarball" "$root_name" 2>&1)"; then
        echo "expected member precheck rejection: $why" >&2
        exit 1
    fi
    case "$out" in
        *"$why"*) ;;
        *)
            echo "unexpected member precheck reason for $why: $out" >&2
            exit 1
            ;;
    esac
}

all_files=(README.md LICENSE THIRD-PARTY.md RELEASE-INFO.json api-v1.md compatibility.md web/index.html xref)

pkg="$(make_pkg openxref-test-ok)"
write_sums "$pkg" "${all_files[@]}"
pack "$pkg"
expect_ok "$pkg.tar.gz"
expect_members_ok "$pkg.tar.gz" "$(basename "$pkg")"

pkg="$(make_pkg openxref-test-empty)"
: > "$pkg/SHA256SUMS"
pack "$pkg"
expect_fail "$pkg.tar.gz" "empty SHA256SUMS"

pkg="$(make_pkg openxref-test-truncated)"
write_sums "$pkg" README.md
pack "$pkg"
expect_fail "$pkg.tar.gz" "manifest lists only README.md"

pkg="$(make_pkg openxref-test-duplicate)"
write_sums "$pkg" "${all_files[@]}"
head -n 1 "$pkg/SHA256SUMS" >> "$pkg/SHA256SUMS"
pack "$pkg"
expect_fail "$pkg.tar.gz" "duplicate manifest path"

pkg="$(make_pkg openxref-test-traversal)"
write_sums "$pkg" "${all_files[@]}"
printf '%s  ../escape\n' "$(printf '0%.0s' $(seq 1 64))" >> "$pkg/SHA256SUMS"
pack "$pkg"
expect_fail "$pkg.tar.gz" "path escapes archive root"

# Only the root manifest is excluded from coverage; a nested file with the
# same name must be listed and hashed like any other file.
pkg="$(make_pkg openxref-test-nested-unlisted)"
write_sums "$pkg" "${all_files[@]}"
printf 'nested' > "$pkg/web/SHA256SUMS"
pack "$pkg"
expect_fail "$pkg.tar.gz" "nested unlisted SHA256SUMS"

pkg="$(make_pkg openxref-test-nested-listed)"
printf 'nested' > "$pkg/web/SHA256SUMS"
write_sums "$pkg" "${all_files[@]}" web/SHA256SUMS
pack "$pkg"
expect_ok "$pkg.tar.gz"

pkg="$(make_pkg openxref-test-symlink)"
write_sums "$pkg" "${all_files[@]}"
ln -s /etc/passwd "$pkg/link"
pack "$pkg"
expect_fail "$pkg.tar.gz" "symlink member"

pkg="$(make_pkg openxref-test-hardlink)"
write_sums "$pkg" "${all_files[@]}"
ln "$pkg/README.md" "$pkg/hard"
pack "$pkg"
expect_fail "$pkg.tar.gz" "hardlink member"

pkg="$(make_pkg openxref-test-extra-root)"
write_sums "$pkg" "${all_files[@]}"
mkdir -p "$tmp/extra-root"
printf 'extra' > "$tmp/extra-root/file"
tar -czf "$pkg.tar.gz" -C "$tmp" "$(basename "$pkg")" extra-root
expect_fail "$pkg.tar.gz" "extra top-level directory"

# RELEASE-INFO.json is mandatory and must bind the packaged binary bytes.
pkg="$(make_pkg openxref-test-missing-identity)"
rm "$pkg/RELEASE-INFO.json"
write_sums "$pkg" README.md LICENSE THIRD-PARTY.md api-v1.md compatibility.md web/index.html xref
pack "$pkg"
expect_fail "$pkg.tar.gz" "missing RELEASE-INFO.json"

pkg="$(make_pkg openxref-test-bad-identity-hash)"
py - "$pkg/RELEASE-INFO.json" <<'PY'
import json
import sys
from pathlib import Path
path = Path(sys.argv[1])
identity = json.loads(path.read_text(encoding="utf-8"))
identity["binary_sha256"] = "b" * 64
path.write_text(json.dumps(identity, indent=2, sort_keys=True) + "\n", encoding="utf-8")
PY
write_sums "$pkg" "${all_files[@]}"
pack "$pkg"
expect_fail "$pkg.tar.gz" "packaged binary sha256 mismatch"

pkg="$(make_pkg openxref-test-dirty-identity)"
py - "$pkg/RELEASE-INFO.json" <<'PY'
import json
import sys
from pathlib import Path
path = Path(sys.argv[1])
identity = json.loads(path.read_text(encoding="utf-8"))
identity["dirty"] = True
path.write_text(json.dumps(identity, indent=2, sort_keys=True) + "\n", encoding="utf-8")
PY
write_sums "$pkg" "${all_files[@]}"
pack "$pkg"
expect_fail "$pkg.tar.gz" "RELEASE-INFO must record dirty=false"

# verify-manifest.py run standalone must reject symlinks instead of following
# them during file discovery or hashing.
pkg="$(make_pkg openxref-test-manifest-symlink)"
write_sums "$pkg" "${all_files[@]}"
ln -s /etc/passwd "$pkg/extra-link"
if py "$root/verify-manifest.py" "$pkg" >/dev/null 2>&1; then
    echo "expected standalone manifest rejection: symlink in tree" >&2
    exit 1
fi
rm "$pkg/extra-link"
py "$root/verify-manifest.py" "$pkg" >/dev/null

make_custom_tar() {
    local tarball="$1" root_name="$2"
    shift 2
    py - "$tarball" "$root_name" "$@" <<'PY'
import io
import sys
import tarfile

tarpath, root_name, *entries = sys.argv[1:]
with tarfile.open(tarpath, "w:gz") as tar:
    root = tarfile.TarInfo(root_name)
    root.type = tarfile.DIRTYPE
    root.mode = 0o755
    tar.addfile(root)
    for spec in entries:
        name, content = spec.split("=", 1)
        info = tarfile.TarInfo(name)
        if content == "__DIR__":
            info.type = tarfile.DIRTYPE
            info.mode = 0o755
            tar.addfile(info)
            continue
        data = content.encode()
        info.size = len(data)
        info.mode = 0o644
        tar.addfile(info, io.BytesIO(data))
PY
}

# A normal archive whose parent directories are implicit (no explicit
# directory members besides the root) must pass the member precheck.
make_custom_tar "$tmp/ok-nested.tar.gz" openxref-nested \
    'openxref-nested/README.md=first' \
    'openxref-nested/src/a.c=second' \
    'openxref-nested/src/b/c.h=third'
expect_members_ok "$tmp/ok-nested.tar.gz" openxref-nested

make_custom_tar "$tmp/bad-dot.tar.gz" openxref-dot 'openxref-dot/./README.md=first'
expect_members_fail "$tmp/bad-dot.tar.gz" openxref-dot "non-canonical archive path"
make_custom_tar "$tmp/bad-slash.tar.gz" openxref-slash 'openxref-slash//README.md=first'
expect_members_fail "$tmp/bad-slash.tar.gz" openxref-slash "non-canonical archive path"
make_custom_tar "$tmp/bad-case.tar.gz" openxref-case 'openxref-case/README.md=first' 'openxref-case/readme.md=second'
expect_members_fail "$tmp/bad-case.tar.gz" openxref-case "case-colliding archive paths"
make_custom_tar "$tmp/bad-implicit-case.tar.gz" openxref-implicit-case \
    'openxref-implicit-case/Dir/a.c=first' \
    'openxref-implicit-case/dir/b.c=second'
expect_members_fail "$tmp/bad-implicit-case.tar.gz" openxref-implicit-case "case-colliding archive paths"

# Parent file -> child file, both orders. The precheck must reject before tar
# extraction would fail.
make_custom_tar "$tmp/bad-parent-first.tar.gz" openxref-parent-first \
    'openxref-parent-first/web=file' \
    'openxref-parent-first/web/index.html=second'
expect_members_fail "$tmp/bad-parent-first.tar.gz" openxref-parent-first "file/directory path conflict"
make_custom_tar "$tmp/bad-child-first.tar.gz" openxref-child-first \
    'openxref-child-first/web/index.html=second' \
    'openxref-child-first/web=file'
expect_members_fail "$tmp/bad-child-first.tar.gz" openxref-child-first "file/directory path conflict"

# Parent file -> child directory, both orders.
make_custom_tar "$tmp/bad-parent-dir-first.tar.gz" openxref-parent-dir-first \
    'openxref-parent-dir-first/web=file' \
    'openxref-parent-dir-first/web/sub=__DIR__' \
    'openxref-parent-dir-first/web/sub/index.html=second'
expect_members_fail "$tmp/bad-parent-dir-first.tar.gz" openxref-parent-dir-first "file/directory path conflict"
make_custom_tar "$tmp/bad-child-dir-first.tar.gz" openxref-child-dir-first \
    'openxref-child-dir-first/web/sub/index.html=second' \
    'openxref-child-dir-first/web=file'
expect_members_fail "$tmp/bad-child-dir-first.tar.gz" openxref-child-dir-first "file/directory path conflict"

echo "archive verification ok"
