#!/usr/bin/env bash
# Invalid direct package.sh entry points must fail before rm/copy.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
expect_fail() {
    local why="$1"
    shift
    if bash "$root/package.sh" "$@" >/dev/null 2>&1; then
        echo "expected package.sh rejection: $why" >&2
        exit 1
    fi
}

expect_fail "bad version" "not-a-version" linux
expect_fail "bad ci label" "ci-XYZ" linux
expect_fail "slash os label" v0.1.0 "bad/os"
expect_fail "empty os label" v0.1.0 ""
expect_fail "root output" v0.1.0 linux "/"
expect_fail "dot output" v0.1.0 linux "."
expect_fail "parent traversal output" v0.1.0 linux "tmp/../escape"
echo "package args ok"
