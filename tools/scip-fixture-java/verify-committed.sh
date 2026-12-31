#!/usr/bin/env bash
# Verify the committed scip-java fixture bytes (no producer download needed).
# The committed index.scip has project_root file:///tmp/scip-java-stage, so
# the source fixture is staged there for strict import.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$root/../.." && pwd)"
xref="${XREF_BIN:-$repo/target/release/xref}"
stage="/tmp/scip-java-stage"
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
expected_scip_sha="6bb02d0de53acb9dc94011b57564584cca1bac487f2d99630c5ff52b7281668b"
actual_scip_sha="$(sha256sum "$root/index.scip" | awk '{print $1}')"
if [ "$actual_scip_sha" != "$expected_scip_sha" ]; then
  echo "index.scip sha256 mismatch: $actual_scip_sha != $expected_scip_sha" >&2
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
  --origin "scip-java@0.14.2+jdk21.0.13" --trusted-indexer --strict >"$work/import.txt"
grep -q "documents:  8 (covered 8, skipped 0)" "$work/import.txt"
grep -q "fixture-java-20261217" "$work/import.txt"
grep -q "matched 8, mismatched 0, unverified 0" "$work/import.txt"

probe() {
  local file="$1" line="$2" col="$3" expected="$4"
  "$xref" xref "$file" "$line" "$col" -i "$work/index" -r "$stage" >"$work/probe.txt"
  if ! grep -q "$expected" "$work/probe.txt"; then
    echo "golden probe failed: $file:$line:$col expected [$expected]" >&2
    cat "$work/probe.txt" >&2
    exit 1
  fi
}

probe "src/demo/Main.java" 5 28 "target: method add at src/demo/MathUtil.java:4:23"
probe "src/demo/Main.java" 6 30 "target: method add at src/demo/MathUtil.java:8:23"
probe "src/demo/Main.java" 8 28 "target: method sound at src/demo/Animal.java:4:28"
probe "src/demo/Main.java" 10 28 "target: method get at src/demo/Box.java:10:14"
probe "src/demo/Speaker.java" 4 12 "target: method speak at src/demo/Speaker.java:4:12"
probe "src/demo/Cat.java" 5 19 "target: method speak at src/demo/Cat.java:5:19"
probe "src/other/Animal.java" 4 19 "target: method sound at src/other/Animal.java:4:19"

echo "// stale source after snapshot" >>"$stage/src/demo/Main.java"
"$xref" index "$stage" -o "$work/stale" >/dev/null
before="$(cat "$work/stale/CURRENT")"
set +e
"$xref" import-scip "$root/index.scip" -i "$work/stale" \
  --origin "scip-java@0.14.2+jdk21.0.13" --trusted-indexer --strict >"$work/stale.txt" 2>&1
stale_rc=$?
set -e
if [ "$stale_rc" -eq 0 ]; then
  echo "stale strict import unexpectedly succeeded" >&2
  exit 1
fi
grep -q "fingerprint mismatch for src/demo/Main.java" "$work/stale.txt"
after="$(cat "$work/stale/CURRENT")"
if [ "$before" != "$after" ]; then
  echo "stale import changed CURRENT: $before -> $after" >&2
  exit 1
fi

echo "committed scip-java fixture verified: strict import 8/8, golden probes, stale negative"
