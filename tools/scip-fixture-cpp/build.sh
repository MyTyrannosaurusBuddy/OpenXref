#!/usr/bin/env bash
# Compile the fixed C++ fixture and write a real compile_commands.json.
# The compile database is the exact input consumed by scip-clang.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
cxx="${CXX:-clang++}"
build="$root/.build"
mkdir -p "$build"

common=(-std=c++20 -I"$root/include")
"$cxx" "${common[@]}" -DENABLE_EXTRA -c "$root/src/math_ops.cpp" -o "$build/math_ops.o"
"$cxx" "${common[@]}" -c "$root/src/main.cpp" -o "$build/main.o"
"$cxx" "${common[@]}" -DENABLE_EXTRA -c "$root/src/extra.cpp" -o "$build/extra.o"

python3 "$root/gen-compdb.py" "$root" "$cxx"
