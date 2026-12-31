#!/usr/bin/env bash
# Pure decision for expected source commit vs observed binary/live identity.
# Prints true only when the expected file is a real commit, both observed
# identities match it, and both report clean. Unknown never matches.
set -euo pipefail

expected="${1:-unknown}"
observed_binary="${2:-unknown}"
observed_live="${3:-unknown}"
binary_dirty="${4:-unknown}"
live_dirty="${5:-unknown}"
expected_dirty="${6:-false}"

matches() {
    local want="$1" got="$2"
    [ "$want" != "unknown" ] \
        && [ "${#want}" -ge 7 ] \
        && [[ "$want" =~ ^[0-9a-f]+$ ]] \
        && [[ "$got" == "$want"* ]]
}

if matches "$expected" "$observed_binary" \
    && matches "$expected" "$observed_live" \
    && [ "$binary_dirty" = "false" ] \
    && [ "$live_dirty" = "false" ] \
    && [ "$expected_dirty" = "false" ]; then
    echo true
else
    echo false
fi
