#!/usr/bin/env bash
# Tests dist/images/images-json.sh with fixed build.sh output.
set -euo pipefail

script="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)/images-json.sh"
d1="sha256:$(printf '1%.0s' {1..64})"
d2="sha256:$(printf '2%.0s' {1..64})"
d3="sha256:$(printf '3%.0s' {1..64})"
d4="sha256:$(printf '4%.0s' {1..64})"
d5="sha256:$(printf '5%.0s' {1..64})"
d6="sha256:$(printf '6%.0s' {1..64})"
d7="sha256:$(printf '7%.0s' {1..64})"
good="server ghcr.io/acme/narsor-server@$d1
controller ghcr.io/acme/narsor-controller@$d2
runtime ghcr.io/acme/narsor-runtime@$d3
task-base ghcr.io/acme/narsor-task-base@$d4
gateway ghcr.io/acme/narsor-gateway@$d5
egress-init ghcr.io/acme/narsor-egress-init@$d6
egress-filter ghcr.io/acme/narsor-egress-filter@$d7"

fail() {
    printf 'test-images-json: %s\n' "$*" >&2
    exit 1
}

# A complete set of digest references makes the manifest.
json="$(printf '%s\n' "$good" | bash "$script" 1.4.0)" || fail "complete input was refused"
jq -e --arg d1 "$d1" --arg d4 "$d4" --arg d5 "$d5" --arg d6 "$d6" --arg d7 "$d7" '
    .schema == 1
    and .version == "1.4.0"
    and (.images | keys) == ["controller", "egress-filter", "egress-init", "gateway", "runtime", "server", "task-base"]
    and .images["egress-init"] == "ghcr.io/acme/narsor-egress-init@\($d6)"
    and .images["egress-filter"] == "ghcr.io/acme/narsor-egress-filter@\($d7)"
    and .images.gateway == "ghcr.io/acme/narsor-gateway@\($d5)"
    and .images.server == "ghcr.io/acme/narsor-server@\($d1)"
    and .images["task-base"] == "ghcr.io/acme/narsor-task-base@\($d4)"
' <<<"$json" >/dev/null || fail "unexpected manifest: $json"

# Bad input is refused with a message that names the problem.
refuses() {
    local why="$1" input="$2" expected="$3" err
    if err="$(printf '%s\n' "$input" | bash "$script" 1.4.0 2>&1 >/dev/null)"; then
        fail "accepted input with $why"
    fi
    [[ "$err" == *"$expected"* ]] || fail "message for $why does not name '$expected': $err"
}
refuses "a missing component" "$(sed '/^runtime /d' <<<"$good")" "runtime"
refuses "a missing gateway" "$(sed '/^gateway /d' <<<"$good")" "gateway"
refuses "a missing egress-init" "$(sed '/^egress-init /d' <<<"$good")" "egress-init"
refuses "a missing egress-filter" "$(sed '/^egress-filter /d' <<<"$good")" "egress-filter"
refuses "a tag instead of a digest" "$(sed 's#narsor-server@sha256:1*#narsor-server:1.4.0#' <<<"$good")" "server"
refuses "an upper-case name" "$(sed 's#ghcr.io/acme/narsor-controller#ghcr.io/GlakArtur/narsor-controller#' <<<"$good")" "controller"
refuses "an unknown component" "$good
dashboard ghcr.io/acme/narsor-dashboard@$d1" "dashboard"

# A registry with a port is a registry like any other.
ported="$(sed 's#ghcr.io/#registry.example.com:5000/#' <<<"$good")"
json="$(printf '%s\n' "$ported" | bash "$script" 1.4.0)" || fail "a registry with a port was refused"
jq -e --arg d1 "$d1" '.images.server == "registry.example.com:5000/acme/narsor-server@\($d1)"' \
    <<<"$json" >/dev/null || fail "unexpected manifest with a port: $json"
refuses "a tag instead of a digest, with a port" \
    "$(sed 's#narsor-server@sha256:1*#narsor-server:1.4.0#' <<<"$ported")" "server"
refuses "an upper-case name, with a port" \
    "$(sed 's#acme/narsor-runtime#Acme/narsor-runtime#' <<<"$ported")" "runtime"
refuses "a port that is not a number" \
    "$(sed 's#:5000/acme/narsor-controller#:http/acme/narsor-controller#' <<<"$ported")" "controller"

if printf '%s\n' "$good" | bash "$script" >/dev/null 2>&1; then
    fail "accepted a missing version argument"
fi

printf 'test-images-json: ok\n'
