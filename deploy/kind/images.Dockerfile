# Test images for a local kind cluster. Not for production.
#
# Nothing is compiled here: the images only copy ready Linux binaries from
# bin/ of a small staging directory (the build context), so target/ is never
# sent to Docker. deploy/kind/server.sh up does this with the binaries of a
# GitHub release. To test binaries built on this host instead:
#
#   mkdir -p "$T/images/bin"
#   cp target/release/narsor-runner target/release/narsor-controller "$T/images/bin/"
#   docker build -f deploy/kind/images.Dockerfile --target runtime    -t localhost:5001/narsor-runtime:dev    "$T/images"
#   docker build -f deploy/kind/images.Dockerfile --target controller -t localhost:5001/narsor-controller:dev "$T/images"
#   docker build -f deploy/kind/images.Dockerfile --target base       -t localhost:5001/narsor-base:dev       "$T/images"
#
# Host binaries link against glibc (they need 2.39 or newer, see
# `objdump -T`), so the images that run them use Debian trixie (glibc 2.41).

# Runtime bundle: only copied, never run here. The init container runs
# `cp -a /narsor/. /opt/narsor/`, and busybox provides `cp`.
FROM busybox:1.37 AS runtime
COPY bin/narsor-runner /narsor/bin/narsor-runner

# Controller: runs as uid 65532 (controller.yaml), command /opt/narsor/bin/narsor-controller.
FROM debian:trixie-slim AS controller
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY bin/narsor-controller /opt/narsor/bin/narsor-controller

# Repository base image: /bin/sh, git, CA bundle, uid 1000 and Claude Code in
# /usr/local/bin, which is on the fixed PATH of the task Pod. The runner from
# the bundle runs here, so this image also needs glibc 2.39 or newer.
FROM debian:trixie-slim AS base
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl git \
    && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL https://claude.ai/install.sh | bash \
    && cp -L /root/.local/bin/claude /usr/local/bin/claude \
    && chmod 0755 /usr/local/bin/claude \
    && rm -rf /root/.local /root/.claude*
RUN useradd --uid 1000 --create-home --shell /bin/sh narsor
USER 1000

# Control plane for a test in kind: narsor-server plus the two test helpers
# that run beside it in the same Pod (deploy/kind/server.yaml): the dev OIDC
# issuer and the Caddy proxy. The server starts narsor-observer-worker from
# its own directory, and the automation scripts call narsor-cli from there
# and use curl and jq. The context must hold bin/narsor-server,
# bin/narsor-observer-worker, bin/narsor-cli and dev-oidc.py.
FROM debian:trixie-slim AS server
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates caddy curl jq python3 python3-cryptography \
    && rm -rf /var/lib/apt/lists/*
COPY bin/narsor-server bin/narsor-observer-worker bin/narsor-cli /opt/narsor/bin/
COPY dev-oidc.py /opt/narsor/bin/dev-oidc.py

# Base image with a personal Claude Code profile (login, plugins, skills),
# for a test with harness_home mode `host`. The home directory must have the
# same path as on the workstation, so absolute paths in the profile (plugin
# install paths, .claude.json) still resolve: build with
# --build-arg HOME_DIR="$HOME". The context must hold claude-home/ (a
# filtered copy of ~/.claude and ~/.claude.json).
#
# WARNING: this image carries your Claude Code login. Never push it to a
# shared registry; keep it in the local registry only and delete it after
# the test.
FROM base AS personal
ARG HOME_DIR
RUN test -n "$HOME_DIR" || { echo 'set --build-arg HOME_DIR="$HOME"' >&2; exit 1; }
USER root
RUN usermod --home "$HOME_DIR" --move-home narsor
COPY --chown=1000:1000 claude-home/ ${HOME_DIR}/
ENV HOME=${HOME_DIR}
USER 1000
