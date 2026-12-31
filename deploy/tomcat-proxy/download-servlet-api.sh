#!/usr/bin/env bash
# Download the Jakarta Servlet API jar used to compile the Tomcat proxy.
#
# Maven Central occasionally rate-limits shared CI runners with HTTP 429.
# Try the canonical host, the CDN host and the Google mirror in order, and
# validate that the result is a readable zip before accepting it.
set -euo pipefail

dest="${1:?usage: download-servlet-api.sh <dest>}"
urls=(
    "https://repo.maven.apache.org/maven2/jakarta/servlet/jakarta.servlet-api/6.0.0/jakarta.servlet-api-6.0.0.jar"
    "https://repo1.maven.org/maven2/jakarta/servlet/jakarta.servlet-api/6.0.0/jakarta.servlet-api-6.0.0.jar"
    "https://maven-central.storage-download.googleapis.com/maven2/jakarta/servlet/jakarta.servlet-api/6.0.0/jakarta.servlet-api-6.0.0.jar"
)

if command -v python3 >/dev/null 2>&1; then
    py=python3
else
    py=python
fi

tmp="${dest}.tmp.$$"
trap 'rm -f "$tmp"' EXIT

for url in "${urls[@]}"; do
    for attempt in 1 2 3; do
        if curl -fsSL --connect-timeout 15 --max-time 120 "$url" -o "$tmp"; then
            if "$py" - "$tmp" <<'PY'
import sys
import zipfile

with zipfile.ZipFile(sys.argv[1]) as jar:
    if jar.testzip() is not None:
        raise SystemExit(1)
    names = jar.namelist()
    if not any(name.endswith("jakarta/servlet/Servlet.class") for name in names):
        raise SystemExit(1)
PY
            then
                mv "$tmp" "$dest"
                echo "downloaded servlet API from $url"
                exit 0
            fi
            echo "invalid servlet API archive from $url" >&2
        fi
        sleep "$((attempt * 3))"
    done
done

echo "failed to download servlet API from all mirrors" >&2
exit 1
