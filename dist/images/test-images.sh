#!/usr/bin/env bash
# Checks the images dist/images/build.sh made. Reads build.sh's output on
# stdin: one "<component> <image reference>" line per image.
#
# Usage: dist/images/build.sh dist/release narsor-test dev | dist/images/test-images.sh
set -euo pipefail

fail() {
    printf 'test-images: %s\n' "$*" >&2
    exit 1
}

declare -A images=()
while read -r component ref; do
    [[ -n "${component:-}" ]] || continue
    images["$component"]="$ref"
done

for component in server controller runtime task-base gateway egress-init egress-filter; do
    [[ -n "${images[$component]:-}" ]] || fail "no $component image in the input"
done

# Runs a shell snippet in an image with its own user and entrypoint cleared.
in_image() {
    local image="$1"
    shift
    docker run --rm --entrypoint /bin/sh "$image" -c "$*"
}

# No image carries a harness: Narsor depends on none.
for component in "${!images[@]}"; do
    image="${images[$component]}"
    if in_image "$image" 'command -v claude || command -v codex' >/dev/null; then
        fail "$component image contains a harness (claude or codex)"
    fi
done

server="${images[server]}"
in_image "$server" 'narsor-server --version && narsor-observer-worker --version && narsor-cli --version' >/dev/null \
    || fail "server image: the Narsor binaries are not on PATH"
in_image "$server" 'command -v curl && command -v jq && command -v git' >/dev/null \
    || fail "server image: curl, jq or git is missing (automation scripts use them)"
[[ "$(in_image "$server" 'id -u'):$(in_image "$server" 'id -g')" == "65532:65532" ]] \
    || fail "server image: does not run as 65532:65532"
in_image "$server" 'test -d "$HOME" && test -w "$HOME"' \
    || fail "server image: HOME is missing or not writable (the configuration cascade and git use it)"

controller="${images[controller]}"
in_image "$controller" 'narsor-controller --version' >/dev/null \
    || fail "controller image: narsor-controller is not on PATH"
[[ "$(in_image "$controller" 'ls /opt/narsor/bin')" == "narsor-controller" ]] \
    || fail "controller image: /opt/narsor/bin must hold only narsor-controller"
[[ "$(in_image "$controller" 'id -u'):$(in_image "$controller" 'id -g')" == "65532:65532" ]] \
    || fail "controller image: does not run as 65532:65532"
in_image "$controller" 'test -s /etc/ssl/certs/ca-certificates.crt' \
    || fail "controller image: no CA bundle"

# The task Pod's init container runs `cp -a /narsor/. /opt/narsor/` as the
# backend's run_as_user (default 1000), not as the image's user.
docker run --rm --user 1000:1000 --entrypoint /bin/sh "${images[runtime]}" \
    -c 'mkdir /tmp/x && cp -a /narsor/. /tmp/x/ 2>/dev/null && for bin in narsor-runner narsor-observer-worker narsor-cli; do /tmp/x/bin/$bin --version || exit; done' >/dev/null \
    || fail "runtime image: the bundle cannot be copied and its binaries started as uid 1000"

base="${images[task-base]}"
in_image "$base" 'git --version && test -s /etc/ssl/certs/ca-certificates.crt && test -w "$HOME"' >/dev/null \
    || fail "task-base image: git, the CA bundle or a writable HOME is missing"
[[ "$(in_image "$base" 'id -u'):$(in_image "$base" 'id -g')" == "1000:1000" ]] \
    || fail "task-base image: does not run as 1000:1000"

gateway="${images[gateway]}"
in_image "$gateway" 'narsor-gateway --version' >/dev/null \
    || fail "gateway image: narsor-gateway is not on PATH"
[[ "$(in_image "$gateway" 'ls /opt/narsor/bin')" == "narsor-gateway" ]] \
    || fail "gateway image: /opt/narsor/bin must hold only narsor-gateway"
[[ "$(in_image "$gateway" 'id -u'):$(in_image "$gateway" 'id -g')" == "65532:65532" ]] \
    || fail "gateway image: does not run as 65532:65532"
in_image "$gateway" 'test -s /etc/ssl/certs/ca-certificates.crt' \
    || fail "gateway image: no CA bundle"

init="${images[egress-init]}"
in_image "$init" 'narsor-egress-filter --version && command -v nft' >/dev/null \
    || fail "egress-init image: narsor-egress-filter or nft is missing"
[[ "$(docker image inspect --format '{{json .Config.Entrypoint}}' "$init")" == '["/opt/narsor/bin/narsor-egress-filter","init"]' ]] \
    || fail "egress-init image: the entrypoint is not 'narsor-egress-filter init'"
[[ "$(in_image "$init" 'id -u')" == "0" ]] \
    || fail "egress-init image: does not run as root (nft needs it)"

filter="${images[egress-filter]}"
in_image "$filter" 'narsor-egress-filter --version' >/dev/null \
    || fail "egress-filter image: narsor-egress-filter is not on PATH"
[[ "$(docker image inspect --format '{{json .Config.Entrypoint}}' "$filter")" == '["/opt/narsor/bin/narsor-egress-filter","run"]' ]] \
    || fail "egress-filter image: the entrypoint is not 'narsor-egress-filter run'"
[[ "$(in_image "$filter" 'ls /opt/narsor/bin')" == "narsor-egress-filter" ]] \
    || fail "egress-filter image: /opt/narsor/bin must hold only narsor-egress-filter"
[[ "$(in_image "$filter" 'id -u'):$(in_image "$filter" 'id -g')" == "65532:65532" ]] \
    || fail "egress-filter image: does not run as 65532:65532"
in_image "$filter" 'test -s /etc/ssl/certs/ca-certificates.crt' \
    || fail "egress-filter image: no CA bundle"

printf 'test-images: ok (%d images)\n' "${#images[@]}"
