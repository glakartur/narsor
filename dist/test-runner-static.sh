#!/usr/bin/env bash
# Checks the statically linked runner archive: the runner has no dynamic
# loader and needs no shared library, so it starts in task base images with
# any libc. Starts no container.
#
# Usage: dist/test-runner-static.sh dist/release/narsor-runner-linux-x86_64-musl.tar.gz
set -euo pipefail

archive="${1:?usage: $0 <narsor-runner-linux-x86_64-musl.tar.gz>}"

fail() {
    printf 'test-runner-static: %s\n' "$*" >&2
    exit 1
}

[[ -f "$archive" ]] || fail "archive is missing: $archive"
[[ -f "$archive.sha256" ]] || fail "checksum is missing: $archive.sha256"
(cd "$(dirname "$archive")" && sha256sum --check --quiet "$(basename "$archive").sha256") \
    || fail "checksum does not match: $archive"

dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
tar -xzf "$archive" -C "$dir"
runner="$dir/narsor-runner"
[[ -x "$runner" ]] || fail "the archive has no executable narsor-runner"

version="$(jq -er '.version' "$dir/manifest.json")" || fail "manifest.json has no version"
[[ "$(jq -er '.target' "$dir/manifest.json")" == "x86_64-unknown-linux-musl" ]] \
    || fail "manifest.json target is not x86_64-unknown-linux-musl"

if readelf -l "$runner" | grep -q 'INTERP'; then
    fail "narsor-runner has a dynamic loader (PT_INTERP); it must be statically linked"
fi

if readelf -d "$runner" | grep -q 'NEEDED'; then
    fail "narsor-runner needs a shared library; it must be statically linked"
fi

reported="$("$runner" --version)" || fail "narsor-runner does not start"
[[ "$reported" == "narsor-runner $version" ]] \
    || fail "narsor-runner reports '$reported', expected 'narsor-runner $version'"

printf 'test-runner-static: ok (%s)\n' "$version"
