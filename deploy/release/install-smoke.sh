#!/usr/bin/env bash
# Smoke an extracted release bundle from a clean temp directory.
# Usage: install-smoke.sh <install-root> [port]
set -euo pipefail

root="${1:?usage: $0 <install-root> [port]}"
port="${2:-17890}"
tmp="$(mktemp -d)"
pid=""
cleanup() {
    if [ -n "$pid" ]; then
        kill "$pid" 2>/dev/null || true
    fi
    rm -rf "$tmp"
}
trap cleanup EXIT

"$root/xref" --version
mkdir -p "$tmp/src"
printf 'int f(void) { return 0; }\nint use(void) { return f(); }\n' > "$tmp/src/a.c"
"$root/xref" index "$tmp/src" -o "$tmp/idx" >/dev/null
"$root/xref" search f -i "$tmp/idx" --json >/dev/null

"$root/xref" serve -i "$tmp/idx" --static-dir "$root/web" --port "$port" >"$tmp/serve.log" 2>&1 &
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
echo "install smoke ok: $root"
