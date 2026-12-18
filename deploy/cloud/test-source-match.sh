#!/usr/bin/env bash
# Hermetic cases for source-match.sh.
set -euo pipefail

root="$(cd "$(dirname "$0")" && pwd)"
check() {
    local want="$1"
    shift
    local got
    got="$(bash "$root/source-match.sh" "$@")"
    if [ "$got" != "$want" ]; then
        echo "source-match mismatch: got=$got want=$want args=$*" >&2
        exit 1
    fi
}

check true aaaaaaa aaaaaaa aaaaaaa false false
check true db2965e db2965e23cb9dee42d762663ee57cd5f1d2f2bfd db2965e23cb9dee42d762663ee57cd5f1d2f2bfd false false
check false db2966e db2965e23cb9dee42d762663ee57cd5f1d2f2bfd db2965e23cb9dee42d762663ee57cd5f1d2f2bfd false false
check false aaaaaaa bbbbbbb aaaaaaa false false
check false aaaaaaa aaaaaaa bbbbbbb false false
check false unknown aaaaaaa aaaaaaa false false
check false aaaaaaa aaaaaaa aaaaaaa true false
check false aaaaaaa aaaaaaa aaaaaaa false true
check false aaaaaaa aaaaaaa aaaaaaa unknown false
check true aaaaaaa aaaaaaa aaaaaaa false false false
check false aaaaaaa aaaaaaa aaaaaaa false false true
check false aaaaaaa aaaaaaa aaaaaaa false false unknown
echo "source match ok"
