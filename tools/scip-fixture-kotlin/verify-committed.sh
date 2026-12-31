#!/usr/bin/env bash
# Verify the committed scip-java Kotlin fixture bytes (no producer download needed).
# The committed index.scip has project_root file:///tmp/scip-kotlin-stage, so
# the source fixture is staged there for strict import.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$root/../.." && pwd)"
xref="${XREF_BIN:-$repo/target/release/xref}"
stage="/tmp/scip-kotlin-stage"
work=""
stage_created=0
cleanup() {
  if [ -n "$work" ]; then
    rm -rf "$work"
  fi
  if [ "$stage_created" = "1" ]; then
    rm -rf "$stage"
  fi
}
trap cleanup EXIT

if [ ! -x "$xref" ]; then
  echo "missing xref binary: $xref (set XREF_BIN)" >&2
  exit 1
fi
expected_scip_sha="f1e40decd618116ccd3c88396e352e877826d40938e790e79743d01a3b1820cb"
actual_scip_sha="$(sha256sum "$root/index.scip" | awk '{print $1}')"
if [ "$actual_scip_sha" != "$expected_scip_sha" ]; then
  echo "index.scip sha256 mismatch: $actual_scip_sha != $expected_scip_sha" >&2
  exit 1
fi
expected_manifest_sha="0d947cd4e19e7f994cec8dd222a832394cabdf5def431d16e02fe41f7bff811a"
actual_manifest_sha="$(sha256sum "$root/index.scip.source.json" | awk '{print $1}')"
if [ "$actual_manifest_sha" != "$expected_manifest_sha" ]; then
  echo "index.scip.source.json sha256 mismatch: $actual_manifest_sha != $expected_manifest_sha" >&2
  exit 1
fi

# Exclusive creation: never take over, overwrite or remove a pre-existing path.
if ! mkdir "$stage" 2>/dev/null; then
  echo "stage path already exists: $stage; refusing to reuse or delete it" >&2
  exit 1
fi
stage_created=1
work="$(mktemp -d)"
cp -a "$root/src" "$stage/"

"$xref" index "$stage" -o "$work/index" >/dev/null
"$xref" import-scip "$root/index.scip" -i "$work/index" \
  --origin "scip-java@0.14.2+jdk21.0.13-kotlin" --trusted-indexer --strict >"$work/import.txt"
grep -q "documents:  2 (covered 2, skipped 0)" "$work/import.txt"
grep -q "matched 2, mismatched 0, unverified 0" "$work/import.txt"

probe() {
  local file="$1" line="$2" col="$3" expected="$4"
  "$xref" xref "$file" "$line" "$col" -i "$work/index" -r "$stage" >"$work/probe.txt"
  if ! grep -q "$expected" "$work/probe.txt"; then
    echo "golden probe failed: $file:$line:$col expected [$expected]" >&2
    cat "$work/probe.txt" >&2
    exit 1
  fi
}

probe "src/demo/Main.kt" 5 12 "target: method add at src/demo/MathUtil.kt:3:5"
probe "src/demo/Main.kt" 5 24 "target: method add at src/demo/MathUtil.kt:5:5"
probe "src/demo/Main.kt" 5 50 "target: method scale at src/demo/MathUtil.kt:8:9"
probe "src/demo/MathUtil.kt" 8 9 "target: method scale at src/demo/MathUtil.kt:8:9"

echo "// stale source after snapshot" >>"$stage/src/demo/Main.kt"
"$xref" index "$stage" -o "$work/stale" >/dev/null
before="$(cat "$work/stale/CURRENT")"
set +e
"$xref" import-scip "$root/index.scip" -i "$work/stale" \
  --origin "scip-java@0.14.2+jdk21.0.13-kotlin" --trusted-indexer --strict >"$work/stale.txt" 2>&1
stale_rc=$?
set -e
if [ "$stale_rc" -eq 0 ]; then
  echo "stale strict import unexpectedly succeeded" >&2
  exit 1
fi
grep -q "fingerprint mismatch for src/demo/Main.kt" "$work/stale.txt"
after="$(cat "$work/stale/CURRENT")"
if [ "$before" != "$after" ]; then
  echo "stale import changed CURRENT: $before -> $after" >&2
  exit 1
fi

echo "committed scip-kotlin fixture verified: strict import 2/2, golden probes, stale negative"
