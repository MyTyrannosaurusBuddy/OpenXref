#!/usr/bin/env bash
# Regression cases for validate-version.sh. No network or runner env needed.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
valid() {
    bash "$root/validate-version.sh" "$1" >/dev/null
}
invalid() {
    if bash "$root/validate-version.sh" "$1" >/dev/null 2>&1; then
        echo "expected invalid version to be rejected: $2" >&2
        exit 1
    fi
}

valid "v0.1.0"
valid "v1"
valid "v0.1.0-dryrun4"
valid "v2026.12.15_alpha-1"
valid "v$(printf 'a%.0s' $(seq 1 64))"

invalid "" "empty"
invalid "0.1.0" "missing v"
invalid "v" "bare v"
invalid "v0.1.0 " "trailing space"
invalid " v0.1.0" "leading space"
invalid "v0.1.0/x" "slash"
invalid "v0.1.0
REVIEW_TEST=1" "newline injection"
invalid "v0.1.0"$'\r' "carriage return"
invalid "v$(printf 'a%.0s' $(seq 1 65))" "too long"
echo "version validation ok"
