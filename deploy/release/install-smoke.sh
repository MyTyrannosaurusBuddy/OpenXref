#!/usr/bin/env bash
# Smoke an extracted release bundle from a clean temp directory.
# Usage: install-smoke.sh <install-root> [port] [expected-commit]
set -euo pipefail

root="${1:?usage: $0 <install-root> [port] [expected-commit]}"
port="${2:-17890}"
expected_commit="${3:-}"
bin="$root/xref"
if [ ! -x "$bin" ]; then
    bin="$root/xref.exe"
fi
if [ ! -f "$bin" ]; then
    echo "missing executable in $root" >&2
    exit 1
fi
tmp="$(mktemp -d)"
pid=""
cleanup() {
    status=$?
    set +e
    if [ -n "$pid" ]; then
        kill "$pid" 2>/dev/null
        wait "$pid" 2>/dev/null
    fi
    rm -rf "$tmp"
    exit "$status"
}
trap cleanup EXIT

"$bin" --version
mkdir -p "$tmp/src"
printf 'int f(void) { return 0; }\nint use(void) { return f(); }\n' > "$tmp/src/a.c"
"$bin" index "$tmp/src" -o "$tmp/idx" >/dev/null
"$bin" search f -i "$tmp/idx" --json >/dev/null

"$bin" serve -i "$tmp/idx" --static-dir "$root/web" --port "$port" >"$tmp/serve.log" 2>&1 &
pid=$!
ready=""
for _ in $(seq 1 100); do
    if ready="$(curl -fsS "http://127.0.0.1:$port/api/v1/health" 2>/dev/null)"; then
        break
    fi
    sleep 0.1
done
if ! printf '%s' "$ready" | grep -q '"ready":true'; then
    cat "$tmp/serve.log" >&2 || true
    echo "health did not report ready=true" >&2
    exit 1
fi
curl -fsS "http://127.0.0.1:$port/api/v1/file?path=a.c" >/dev/null
curl -fsS "http://127.0.0.1:$port/" | grep -q 'assets/'

if [ -n "$expected_commit" ]; then
    caps="$(curl -fsS "http://127.0.0.1:$port/api/v1/capabilities")"
    if ! printf '%s' "$caps" | grep -q "\"commit\":\"$expected_commit\""; then
        echo "capabilities does not report expected build commit $expected_commit" >&2
        exit 1
    fi
fi
echo "install smoke ok: $root"
