#!/usr/bin/env bash
# Checks the statically linked runner archive: the runner has no dynamic
# loader and starts in task base images with any libc — musl (Alpine), an old
# glibc (Ubuntu 22.04) and a current glibc (Debian trixie).
#
# Usage: dist/test-runner-static.sh dist/release/narsor-runner-linux-x86_64-musl.tar.gz
set -euo pipefail

archive="${1:?usage: $0 <narsor-runner-linux-x86_64-musl.tar.gz>}"
images=(
    "alpine@sha256:bc21487101ae47172509130ee1092cc273a831968d64b617776d1f69c81e42ab"     # 3.21
    "ubuntu@sha256:b000e69a50ff940390233025e7a337fb8469b509e2334fa4d018ac30f3e18cdb"     # 22.04, glibc 2.35
    "debian@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0"     # trixie-slim
)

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

for image in "${images[@]}"; do
    reported="$(docker run --rm --user 1000:1000 -v "$dir:/narsor:ro" "$image" /narsor/narsor-runner --version)" \
        || fail "narsor-runner does not start in $image"
    [[ "$reported" == "narsor-runner $version" ]] \
        || fail "narsor-runner in $image reports '$reported', expected 'narsor-runner $version'"
done

printf 'test-runner-static: ok (%s, %d base images)\n' "$version" "${#images[@]}"
