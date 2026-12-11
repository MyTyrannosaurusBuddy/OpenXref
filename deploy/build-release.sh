#!/usr/bin/env bash
# Reproducible release/deploy build entry. Captures git identity ONCE and
# passes it to build.rs through env, so a normal same-branch commit cannot
# leave a stale SHA in an incremental build. Works from a git archive too:
# pass OPENXREF_BUILD_COMMIT/OPENXREF_BUILD_DIRTY explicitly.
set -euo pipefail
cd "$(dirname "$0")/.."

if [ -n "${OPENXREF_BUILD_COMMIT:-}" ]; then
  COMMIT="$OPENXREF_BUILD_COMMIT"
  if ! printf '%s' "$COMMIT" | grep -Eq '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64}|unknown)$'; then
    echo "OPENXREF_BUILD_COMMIT must be a full 40/64 hex SHA or unknown" >&2
    exit 1
  fi
else
  COMMIT="$(git rev-parse HEAD 2>/dev/null || echo unknown)"
fi

if [ -n "${OPENXREF_BUILD_DIRTY:-}" ]; then
  DIRTY="$OPENXREF_BUILD_DIRTY"
else
  if [ "$COMMIT" = "unknown" ]; then
    DIRTY="unknown"
  elif STATUS="$(git status --porcelain --untracked-files=no 2>/dev/null)"; then
    if [ -n "$STATUS" ]; then DIRTY="true"; else DIRTY="false"; fi
  else
    # A git status failure is not evidence of a clean worktree.
    DIRTY="unknown"
  fi
fi
case "$DIRTY" in
  true|false|unknown) ;;
  *) echo "OPENXREF_BUILD_DIRTY must be true, false or unknown" >&2; exit 1 ;;
esac

export OPENXREF_BUILD_COMMIT="$COMMIT"
export OPENXREF_BUILD_DIRTY="$DIRTY"
exec cargo build --release --target x86_64-unknown-linux-musl "$@"
