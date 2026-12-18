#!/usr/bin/env bash
# Reproducible release/deploy build entry. Build provenance is derived by
# build.rs from the actual checkout (HEAD + git status including untracked
# files); caller-supplied OPENXREF_BUILD_* identity overrides are rejected.
set -euo pipefail
cd "$(dirname "$0")/.."

if [ -n "${OPENXREF_BUILD_COMMIT:-}" ] || [ -n "${OPENXREF_BUILD_DIRTY:-}" ]; then
  echo "OPENXREF_BUILD_COMMIT/OPENXREF_BUILD_DIRTY overrides are not accepted in release builds" >&2
  exit 1
fi

if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  echo "warning: git metadata unavailable; building unverified binary (commit=unknown dirty=unknown); release packaging will reject it" >&2
fi

exec cargo build --release --target x86_64-unknown-linux-musl "$@"
