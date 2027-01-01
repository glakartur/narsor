#!/usr/bin/env bash
# Writes images.json, the list of a release's images by digest, from the
# output of `dist/images/build.sh ... --push` on stdin.
#
# Usage: dist/images/build.sh dist/release ghcr.io/acme 1.4.0 --push \
#            | dist/images/images-json.sh 1.4.0 > images.json
#
# images.json (schema 1):
#   {"schema": 1, "version": "<version>",
#    "images": {"server": "<name>@sha256:<64 hex>", "controller": ..., "runtime": ...,
#               "task-base": ..., "gateway": ..., "egress-init": ...,
#               "egress-filter": ...}}
set -euo pipefail

components=(server controller runtime task-base gateway egress-init egress-filter)

fail() {
    printf 'images-json: %s\n' "$*" >&2
    exit 1
}

[[ $# -eq 1 && -n "$1" ]] || fail "usage: $0 <version>"
version="$1"

declare -A refs=()
while read -r component ref; do
    [[ -n "${component:-}" ]] || continue
    [[ " ${components[*]} " == *" $component "* ]] || fail "unknown component: $component"
    # <host>[:<port>]/<path>@sha256:<64 hex>, lower case.
    [[ "$ref" =~ ^[a-z0-9.-]+(:[0-9]+)?(/[a-z0-9._-]+)+@sha256:[0-9a-f]{64}$ ]] \
        || fail "$component: not a lower-case name with a sha256 digest: $ref"
    refs["$component"]="$ref"
done

args=()
for component in "${components[@]}"; do
    [[ -n "${refs[$component]:-}" ]] || fail "no $component image in the input"
    args+=(--arg "$component" "${refs[$component]}")
done

jq -n --arg version "$version" "${args[@]}" '{
    schema: 1,
    version: $version,
    images: {server: $server, controller: $controller, runtime: $runtime, "task-base": $ARGS.named["task-base"], gateway: $gateway,
        "egress-init": $ARGS.named["egress-init"], "egress-filter": $ARGS.named["egress-filter"]}
}'
