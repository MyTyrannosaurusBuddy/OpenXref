#!/usr/bin/env bash
# Fault-injection check: a failed verify-committed.sh must clean up its stage
# and temporary work so the next run succeeds without manual cleanup.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
real_xref="${XREF_BIN:?set XREF_BIN to the xref binary}"
stage="/tmp/scip-kotlin-stage"

if [ ! -x "$real_xref" ]; then
  echo "missing xref binary: $real_xref" >&2
  exit 1
fi
if [ -e "$stage" ]; then
  echo "stage path already exists before test: $stage; refusing to touch it" >&2
  exit 1
fi

tmp="$(mktemp -d)"
cleanup() {
  rm -rf "$tmp"
}
trap cleanup EXIT

wrapper="$tmp/fake-fail-xref"
marker="$tmp/failed-once"
cat >"$wrapper" <<'EOF'
#!/usr/bin/env bash
if [ "$1" = "index" ] && [ ! -e "$XREF_FAIL_MARK" ]; then
  : >"$XREF_FAIL_MARK"
  exit 42
fi
exec "$XREF_REAL_BIN" "$@"
EOF
chmod +x "$wrapper"

set +e
XREF_BIN="$wrapper" XREF_REAL_BIN="$real_xref" XREF_FAIL_MARK="$marker" \
  bash "$root/verify-committed.sh" >"$tmp/first.txt" 2>&1
rc=$?
set -e
if [ "$rc" -ne 42 ]; then
  echo "expected injected failure exit 42, got $rc" >&2
  cat "$tmp/first.txt" >&2
  exit 1
fi
if [ ! -e "$marker" ]; then
  echo "fault injection did not trigger the first index call" >&2
  exit 1
fi
if [ -e "$stage" ]; then
  echo "failed verification left stage behind: $stage" >&2
  exit 1
fi

XREF_BIN="$real_xref" bash "$root/verify-committed.sh" >"$tmp/second.txt" 2>&1
if [ -e "$stage" ]; then
  echo "successful verification left stage behind: $stage" >&2
  exit 1
fi
echo "verify-committed cleanup fault injection passed (fail then rerun success)"
