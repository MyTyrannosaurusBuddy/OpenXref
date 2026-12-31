#!/usr/bin/env bash
# Hermetic external-git provenance tests for package.sh.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
repo_src="$(cd "$root/../.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

if [ -n "${PYTHON:-}" ]; then
    py="$PYTHON"
elif command -v python3 >/dev/null 2>&1; then
    py=python3
else
    py=python
fi

repo="$tmp/repo"
mkdir -p "$repo/deploy/release" "$repo/docs" "$repo/web/dist" "$repo/target/release"
cp "$repo_src/README.md" "$repo_src/LICENSE" "$repo_src/THIRD-PARTY.md" "$repo/"
cp "$repo_src/docs/api-v1.md" "$repo_src/docs/compatibility.md" "$repo/docs/"
cp "$root/package.sh" "$root/validate-package-version.sh" "$root/validate-os-label.sh" "$repo/deploy/release/"
printf '<html></html>\n' > "$repo/web/dist/index.html"
cat > "$repo/target/release/xref" <<'SH'
#!/usr/bin/env bash
printf 'version: 0.1.0\ncommit: %s\ndirty: %s\nindex_format: 21\n' "${FAKE_COMMIT:-unknown}" "${FAKE_DIRTY:-unknown}"
SH
chmod +x "$repo/target/release/xref"

git -C "$repo" init -q
git -C "$repo" config user.email test@example.invalid
git -C "$repo" config user.name "Provenance Test"
git -C "$repo" add .
git -C "$repo" commit -q -m "fixture"
commit="$(git -C "$repo" rev-parse HEAD)"
version="ci-${commit:0:7}"
out="$tmp/out"

run_pkg() {
    (cd "$repo" && FAKE_COMMIT="${FAKE_COMMIT-$commit}" FAKE_DIRTY="${FAKE_DIRTY-false}" \
        bash deploy/release/package.sh "$version" linux "$out")
}

expect_fail() {
    local why="$1"
    shift
    if "$@" >/dev/null 2>&1; then
        echo "expected package rejection: $why" >&2
        exit 1
    fi
}

tarball="$(run_pkg)"
[ -f "$tarball" ]
"$py" - "$tarball" "$commit" <<'PY'
import json
import sys
import tarfile
from pathlib import Path

tarball, commit = sys.argv[1], sys.argv[2]
root = Path(tarball).name[: -len(".tar.gz")]
with tarfile.open(tarball, "r:gz") as tar:
    info = json.load(tar.extractfile(f"{root}/RELEASE-INFO.json"))
assert info["build_sha"] == commit, info
assert info["dirty"] is False, info
PY

# External stale/forged binary identity must be rejected.
expect_fail "forged clean" env FAKE_DIRTY=true bash -c "cd '$repo' && bash deploy/release/package.sh '$version' linux '$out'"
expect_fail "forged commit" env FAKE_COMMIT=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb FAKE_DIRTY=false \
    bash -c "cd '$repo' && bash deploy/release/package.sh '$version' linux '$out'"

# Release/packaging must reject external identity overrides outright.
expect_fail "override env" env OPENXREF_BUILD_COMMIT="$commit" FAKE_COMMIT="$commit" FAKE_DIRTY=false \
    bash -c "cd '$repo' && bash deploy/release/package.sh '$version' linux '$out'"
expect_fail "dirty override env" env OPENXREF_BUILD_DIRTY=false FAKE_COMMIT="$commit" FAKE_DIRTY=false \
    bash -c "cd '$repo' && bash deploy/release/package.sh '$version' linux '$out'"

# Untracked source files make the checkout dirty (not ignored by --untracked-files=no).
printf 'int untracked(void) { return 0; }\n' > "$repo/untracked.c"
expect_fail "untracked source file" bash -c "cd '$repo' && FAKE_COMMIT='$commit' FAKE_DIRTY=false bash deploy/release/package.sh '$version' linux '$out'"
rm "$repo/untracked.c"

# Modified tracked files are dirty as well.
printf '\nmodified\n' >> "$repo/README.md"
expect_fail "modified tracked file" bash -c "cd '$repo' && FAKE_COMMIT='$commit' FAKE_DIRTY=false bash deploy/release/package.sh '$version' linux '$out'"
git -C "$repo" checkout -q -- README.md

# XREF_BIN must resolve to a cargo release artifact under this repo's target/.
outside="$tmp/outside-xref"
cp "$repo/target/release/xref" "$outside"
chmod +x "$outside"
expect_fail "outside XREF_BIN" env XREF_BIN="$outside" FAKE_COMMIT="$commit" FAKE_DIRTY=false \
    bash -c "cd '$repo' && bash deploy/release/package.sh '$version' linux '$out'"

# A source bundle without .git is unverified and cannot be packaged.
nogit="$tmp/nogit"
cp -a "$repo" "$nogit"
rm -rf "$nogit/.git"
expect_fail "no git metadata" env FAKE_COMMIT="$commit" FAKE_DIRTY=false \
    bash -c "cd '$nogit' && bash deploy/release/package.sh '$version' linux '$out'"

# Windows-only cargo artifact: Git Bash's `test -f target/release/xref`
# resolves to xref.exe via MSYS semantics, so packaging must select the real
# xref.exe path rather than handing Python a nonexistent suffixless path.
win_repo="$tmp/win-repo"
cp -a "$repo" "$win_repo"
rm -rf "$win_repo/.git" "$win_repo/target/release/xref"
cat > "$win_repo/target/release/xref.exe" <<'SH'
#!/usr/bin/env bash
printf 'version: 0.1.0\ncommit: %s\ndirty: %s\nindex_format: 22\n' "${FAKE_COMMIT:-unknown}" "${FAKE_DIRTY:-unknown}"
SH
chmod +x "$win_repo/target/release/xref.exe"
git -C "$win_repo" init -q
git -C "$win_repo" config user.email test@example.invalid
git -C "$win_repo" config user.name "Provenance Test"
git -C "$win_repo" add .
git -C "$win_repo" commit -q -m "windows exe fixture"
win_commit="$(git -C "$win_repo" rev-parse HEAD)"
win_out="$tmp/win-out"
win_tarball="$(cd "$win_repo" && FAKE_COMMIT="$win_commit" FAKE_DIRTY=false \
    bash deploy/release/package.sh "ci-${win_commit:0:7}" windows "$win_out")"
[ -f "$win_tarball" ]
"$py" - "$win_tarball" "$win_commit" <<'PY'
import json
import sys
import tarfile
from pathlib import Path

tarball, commit = sys.argv[1], sys.argv[2]
root = Path(tarball).name[: -len(".tar.gz")]
with tarfile.open(tarball, "r:gz") as tar:
    names = set(tar.getnames())
    assert f"{root}/xref.exe" in names, sorted(names)
    assert f"{root}/xref" not in names, sorted(names)
    info = json.load(tar.extractfile(f"{root}/RELEASE-INFO.json"))
assert info["binary"] == "xref.exe", info
assert info["build_sha"] == commit, info
assert info["dirty"] is False, info
assert info["platform"] == "windows", info
PY

echo "package provenance ok"
