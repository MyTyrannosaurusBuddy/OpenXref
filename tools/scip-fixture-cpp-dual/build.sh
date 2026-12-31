#!/usr/bin/env bash
# Compile the dual-configuration fixture and write both real compile databases.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
cxx="${CXX:-clang++}"

for config in alpha beta; do
  if [ "$config" = alpha ]; then
    define="-DUSE_ALPHA"
  else
    define="-DUSE_BETA"
  fi
  build="$root/.build/$config"
  mkdir -p "$build"
  common=(-std=c++20 -I"$root/include" "$define")
  "$cxx" "${common[@]}" -c "$root/src/impl.cpp" -o "$build/impl.o"
  "$cxx" "${common[@]}" -c "$root/src/entry.cpp" -o "$build/entry.o"
  python3 "$root/gen-compdb.py" "$root" "$cxx" "$config"
done
