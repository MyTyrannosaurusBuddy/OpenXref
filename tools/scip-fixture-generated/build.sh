#!/usr/bin/env bash
# Compile the fixed C++ fixture against the currently generated header.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
variant="${1:?usage: build.sh <variant>}"
cxx="${CXX:-clang++}"
build="$root/.build"
mkdir -p "$build"
"$cxx" -std=c++20 -I"$root/include" -c "$root/src/main.cpp" -o "$build/main-$variant.o"
python3 "$root/gen-compdb.py" "$root" "$variant" "$cxx"
