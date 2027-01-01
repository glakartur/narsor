#!/usr/bin/env bash
# Builds the Narsor images from the release archives in a directory.
#
# Usage:
#   dist/images/build.sh <release-dir> <registry-prefix> <tag> [--push]
#
#   <release-dir>      holds narsor-linux-x86_64-gnu.tar.gz and
#                      narsor-runtime-linux-x86_64-musl.tar.gz with their .sha256
#   <registry-prefix>  e.g. ghcr.io/acme or registry.example.com/narsor;
#                      images are named <registry-prefix>/narsor-<component>
#   <tag>              image tag, e.g. the release version 1.4.0
#   --push             push the images and print digest references
#
# Prints one line per image on stdout: "<component> <reference>", where the
# reference is <name>@sha256:<digest> with --push and <name>:<tag> without.
# Progress goes to stderr.
set -euo pipefail

components=(server controller runtime task-base gateway egress-init egress-filter)

fail() {
    printf 'build-images: %s\n' "$*" >&2
    exit 1
}

[[ $# -ge 3 && $# -le 4 ]] || fail "usage: $0 <release-dir> <registry-prefix> <tag> [--push]"
release_dir="$1"
prefix="${2%/}"
tag="$3"
push=false
if [[ $# -eq 4 ]]; then
    [[ "$4" == "--push" ]] || fail "unknown argument: $4"
    push=true
fi
[[ "$prefix" == "${prefix,,}" ]] || fail "registry prefix must be lower-case: $prefix"

dockerfile="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)/Dockerfile"
gnu_archive="$release_dir/narsor-linux-x86_64-gnu.tar.gz"
musl_archive="$release_dir/narsor-runtime-linux-x86_64-musl.tar.gz"

context="$(mktemp -d)"
trap 'rm -rf "$context"' EXIT
mkdir "$context/glibc" "$context/musl"
for archive in "$gnu_archive" "$musl_archive"; do
    [[ -f "$archive" && -f "$archive.sha256" ]] || fail "missing $archive or its .sha256"
    (cd "$(dirname "$archive")" && sha256sum --check --quiet "$(basename "$archive").sha256") \
        || fail "checksum does not match: $archive"
done
tar -xzf "$gnu_archive" -C "$context/glibc"
tar -xzf "$musl_archive" -C "$context/musl"

for component in "${components[@]}"; do
    name="$prefix/narsor-$component"
    printf 'build-images: building %s:%s\n' "$name" "$tag" >&2
    docker build --quiet --file "$dockerfile" --target "$component" --tag "$name:$tag" "$context" >&2
    if $push; then
        docker push --quiet "$name:$tag" >&2
        digest="$(docker image inspect --format '{{range .RepoDigests}}{{println .}}{{end}}' "$name:$tag" \
            | sed -n "s#^$name@\(sha256:[0-9a-f]\{64\}\)\$#\1#p" | head -n1)"
        [[ -n "$digest" ]] || fail "no digest for $name after push"
        printf '%s %s@%s\n' "$component" "$name" "$digest"
    else
        printf '%s %s:%s\n' "$component" "$name" "$tag"
    fi
done
