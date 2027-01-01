#!/usr/bin/env bash
# Checks the statically linked task runtime bundle. Its binaries have no
# dynamic loader and need no shared library, so they start in task images
# with any libc. Starts no container.
#
# Usage: dist/test-runtime-bundle.sh dist/release/narsor-runtime-linux-x86_64-musl.tar.gz
set -euo pipefail

archive="${1:?usage: $0 <narsor-runtime-linux-x86_64-musl.tar.gz>}"
readonly binaries=(narsor-runner narsor-observer-worker narsor-cli narsor-egress-filter)

fail() {
    printf 'test-runtime-bundle: %s\n' "$*" >&2
    exit 1
}

[[ -f "$archive" ]] || fail "archive is missing: $archive"
[[ -f "$archive.sha256" ]] || fail "checksum is missing: $archive.sha256"
(cd "$(dirname "$archive")" && sha256sum --check --quiet "$(basename "$archive").sha256") \
    || fail "checksum does not match: $archive"

dir="$(mktemp -d)"
trap 'rm -rf "$dir"' EXIT
tar -xzf "$archive" -C "$dir"

version="$(jq -er '.version' "$dir/manifest.json")" || fail "manifest.json has no version"
[[ "$(jq -er '.target' "$dir/manifest.json")" == "x86_64-unknown-linux-musl" ]] \
    || fail "manifest.json target is not x86_64-unknown-linux-musl"
[[ "$(jq -c '.binaries' "$dir/manifest.json")" == '["narsor-runner","narsor-observer-worker","narsor-cli","narsor-egress-filter"]' ]] \
    || fail "manifest.json does not list the expected runtime binaries"

for name in "${binaries[@]}"; do
    binary="$dir/$name"
    [[ -x "$binary" ]] || fail "the archive has no executable $name"

    if readelf -l "$binary" | grep -q 'INTERP'; then
        fail "$name has a dynamic loader (PT_INTERP); it must be statically linked"
    fi

    if readelf -d "$binary" | grep -q 'NEEDED'; then
        fail "$name needs a shared library; it must be statically linked"
    fi

    reported="$("$binary" --version)" || fail "$name does not start"
    [[ "$reported" == "$name $version" ]] \
        || fail "$name reports '$reported', expected '$name $version'"
done

printf 'test-runtime-bundle: ok (%s)\n' "$version"
