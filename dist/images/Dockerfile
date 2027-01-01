# Narsor container images for Kubernetes. Nothing is compiled here: every
# target copies binaries of a release. dist/images/build.sh makes the build
# context from the two release archives:
#
#   glibc/  narsor-linux-x86_64-gnu.tar.gz unpacked (server, controller, CLI)
#   musl/   narsor-runtime-linux-x86_64-musl.tar.gz unpacked (static runtime bundle
#           and the static egress filter)
#
# No image contains a harness (Claude Code, Codex, ...): a harness is in the
# published image of runtime-runner, installed by a component or in its base.

ARG DEBIAN=debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
ARG BUSYBOX=busybox:1.37@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec

# Control plane: narsor-server starts narsor-observer-worker from its own
# directory; automation scripts call narsor-cli and use curl, jq and git.
# OpenSSH lets git list the branches of a repository over SSH.
FROM ${DEBIAN} AS server
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl git jq openssh-client \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 65532 narsor \
    && useradd --uid 65532 --gid 65532 --create-home --home-dir /home/narsor --shell /usr/sbin/nologin narsor
COPY glibc/narsor-server glibc/narsor-observer-worker glibc/narsor-cli /opt/narsor/bin/
ENV PATH=/opt/narsor/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
ENV HOME=/home/narsor
USER 65532:65532
WORKDIR /home/narsor
ENTRYPOINT ["/opt/narsor/bin/narsor-server"]

# Controller: holds Kubernetes rights, so it carries nothing but itself, a
# CA bundle and the OpenSSH client (ssh-keyscan records the SSH host keys of
# task repositories) — in particular no harness and no shell tools beyond
# the base.
FROM ${DEBIAN} AS controller
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates openssh-client \
    && rm -rf /var/lib/apt/lists/*
COPY glibc/narsor-controller /opt/narsor/bin/narsor-controller
ENV PATH=/opt/narsor/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
USER 65532:65532
ENTRYPOINT ["/opt/narsor/bin/narsor-controller"]

# Gateway: scales instances and sees every owner's token in transit, so it
# carries nothing but itself and a CA bundle.
FROM ${DEBIAN} AS gateway
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY glibc/narsor-gateway /opt/narsor/bin/narsor-gateway
ENV PATH=/opt/narsor/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
USER 65532:65532
ENTRYPOINT ["/opt/narsor/bin/narsor-gateway"]

# Egress init: runs as root in the init container of a task Pod and applies
# the nftables rules that send the task's traffic to the filter. `nft` needs
# root and NET_ADMIN; nothing else runs here. The binary is static.
FROM ${DEBIAN} AS egress-init
RUN apt-get update \
    && apt-get install -y --no-install-recommends nftables \
    && rm -rf /var/lib/apt/lists/*
COPY musl/narsor-egress-filter /opt/narsor/bin/narsor-egress-filter
USER 0:0
ENTRYPOINT ["/opt/narsor/bin/narsor-egress-filter", "init"]

# Egress filter: the sidecar that checks DNS names, TLS server names and
# HTTP hosts of a task Pod against the allowlist. It reports blocked
# attempts to the server over HTTPS, so it carries a CA bundle. The binary
# is static.
FROM ${DEBIAN} AS egress-filter
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY musl/narsor-egress-filter /opt/narsor/bin/narsor-egress-filter
ENV PATH=/opt/narsor/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
USER 65532:65532
ENTRYPOINT ["/opt/narsor/bin/narsor-egress-filter", "run"]

# Runtime bundle: never run itself. The task Pod's init container runs
# `cp -a /narsor/. /opt/narsor/` (busybox provides cp); these binaries are
# statically linked, so they start in any task base image.
FROM ${BUSYBOX} AS runtime
COPY musl/narsor-runner /narsor/bin/narsor-runner
COPY musl/narsor-observer-worker /narsor/bin/narsor-observer-worker
COPY musl/narsor-cli /narsor/bin/narsor-cli
USER 65532:65532

# Default task base image: what the runner's base image contract needs
# (/bin/sh, git, a CA bundle, uid 1000 with a home), and the OpenSSH client
# for repositories with an SSH remote.
FROM ${DEBIAN} AS task-base
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates git openssh-client \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 1000 narsor \
    && useradd --uid 1000 --gid 1000 --create-home --shell /bin/sh narsor
USER 1000:1000
WORKDIR /home/narsor
