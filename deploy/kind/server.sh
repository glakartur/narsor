#!/usr/bin/env bash
# Runs the Narsor control plane (narsor-server) and the Kubernetes controller
# in the kind cluster made by deploy/kind/setup.sh. For a local test only.
#
# Usage:
#   deploy/kind/server.sh up          # fetch a release, build images, deploy the server, enroll the controller
#   deploy/kind/server.sh token       # mint a new owner token (12 h)
#   deploy/kind/server.sh forward     # port-forward the server to 127.0.0.1:8443
#   deploy/kind/server.sh down        # stop the server and the controller (keeps the cluster and the server data)
#
# After `up`, in another terminal:
#   deploy/kind/server.sh forward
#   export NARSOR_SERVER=http://127.0.0.1:8443
#   export NARSOR_TOKEN_FILE=target/kind-narsor/owner.token
#   narsor-cli controller list
#
# Environment:
#   NARSOR_KIND_CLUSTER    kind cluster name (default: narsor)
#   NARSOR_KIND_NAMESPACE  Narsor namespace (default: narsor-user)
#   NARSOR_KIND_REGISTRY   local registry the cluster pulls from (default: localhost:5001)
#   NARSOR_KIND_VERSION    GitHub release tag to deploy (default: the newest release
#                          that has the Linux archive)
#   NARSOR_KIND_REPO       GitHub repository of the releases (default: glakartur/narsor)
#
# Nothing is compiled: the images take the binaries of a GitHub release
# (needs `gh` with access to the repository).
set -euo pipefail

REPO_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)"
KIND_DIR="$REPO_ROOT/deploy/kind"
CLUSTER="${NARSOR_KIND_CLUSTER:-narsor}"
NAMESPACE="${NARSOR_KIND_NAMESPACE:-narsor-user}"
REGISTRY="${NARSOR_KIND_REGISTRY:-localhost:5001}"
RELEASE_REPO="${NARSOR_KIND_REPO:-glakartur/narsor}"
ARCHIVE=narsor-linux-x86_64-gnu.tar.gz
CONTEXT="kind-$CLUSTER"
STATE_DIR="$REPO_ROOT/target/kind-$CLUSTER"
OIDC_DIR="$STATE_DIR/oidc"
TOKEN_FILE="$STATE_DIR/owner.token"
LOCAL_PORT=8443
# Task Pods and the controller reach the server through its Service.
CONTROL_PLANE="http://narsor-server.$NAMESPACE.svc.cluster.local:8443"

die() {
    printf 'Error: %s\n' "$*" >&2
    exit 1
}

step() {
    printf '\n==> %s\n' "$*"
}

kube() {
    kubectl --context "$CONTEXT" -n "$NAMESPACE" "$@"
}

require() {
    command -v "$1" >/dev/null 2>&1 || die "command '$1' not found"
}

# Downloads and checks the release archive, then sets BIN_DIR to the
# directory that holds its binaries.
fetch_release() {
    local version="${NARSOR_KIND_VERSION:-}"
    if [[ -z "$version" ]]; then
        version="$(gh api "repos/$RELEASE_REPO/releases" \
            --jq "[.[] | select(.draft | not) | select(any(.assets[]; .name == \"$ARCHIVE\"))][0].tag_name")"
        [[ -n "$version" && "$version" != null ]] || die "no release of $RELEASE_REPO has $ARCHIVE"
    fi
    local dir="$STATE_DIR/release/$version"
    step "Fetching release $version of $RELEASE_REPO"
    mkdir -p -- "$dir"
    if [[ ! -x "$dir/bin/narsor-server" ]]; then
        gh release download "$version" -R "$RELEASE_REPO" -D "$dir" --clobber \
            -p "$ARCHIVE" -p "$ARCHIVE.sha256"
        (cd "$dir" && sha256sum --check --quiet "$ARCHIVE.sha256")
        rm -rf -- "$dir/bin"
        mkdir -p -- "$dir/bin"
        tar -xzf "$dir/$ARCHIVE" -C "$dir/bin"
        # The archive may hold the binaries in a top directory.
        if [[ ! -x "$dir/bin/narsor-server" ]]; then
            local found
            found="$(find "$dir/bin" -type f -name narsor-server -perm -u+x | head -n1)"
            [[ -n "$found" ]] || die "$ARCHIVE of $version has no narsor-server"
            mv "$(dirname "$found")"/* "$dir/bin/"
        fi
    fi
    BIN_DIR="$dir/bin"
    RELEASE_VERSION="$version"
}

# Builds one target of images.Dockerfile, pushes it and prints its digest
# reference (name@sha256:...), which the digest policy requires.
build_image() {
    local target="$1" name="$2" context="$3" ref
    ref="$REGISTRY/$name:$RELEASE_VERSION"
    docker build --quiet -f "$KIND_DIR/images.Dockerfile" --target "$target" -t "$ref" "$context" >&2
    docker push --quiet "$ref" >&2
    docker inspect --format '{{index .RepoDigests 0}}' "$ref"
}

build_images() {
    local context="$STATE_DIR/images"
    step "Building and pushing images to $REGISTRY"
    rm -rf -- "$context"
    mkdir -p -- "$context/bin"
    local bin
    for bin in narsor-server narsor-observer-worker narsor-cli narsor-controller narsor-runner; do
        cp "$BIN_DIR/$bin" "$context/bin/"
    done
    cp "$KIND_DIR/dev-oidc.py" "$context/"

    SERVER_IMAGE="$(build_image server narsor-server "$context")"
    CONTROLLER_IMAGE="$(build_image controller narsor-controller "$context")"
    RUNTIME_IMAGE="$(build_image runtime narsor-runtime "$context")"
    BASE_IMAGE="$(build_image base narsor-base "$context")"
    printf '  %s\n' "$SERVER_IMAGE" "$CONTROLLER_IMAGE" "$RUNTIME_IMAGE" "$BASE_IMAGE"
    # The task egress filter is on by default, and the controller starts no
    # filtered task Pod without its images. A release older than the filter
    # has no binary for it, and its server never asks for the filter.
    EGRESS_INIT_IMAGE="" EGRESS_FILTER_IMAGE=""
    if [[ -x "$BIN_DIR/narsor-egress-filter" ]]; then
        cp "$BIN_DIR/narsor-egress-filter" "$context/bin/"
        EGRESS_INIT_IMAGE="$(build_image egress-init narsor-egress-init "$context")"
        EGRESS_FILTER_IMAGE="$(build_image egress-filter narsor-egress-filter "$context")"
        printf '  %s\n' "$EGRESS_INIT_IMAGE" "$EGRESS_FILTER_IMAGE"
    fi
}

# The OIDC signing key lives on the workstation, so tokens can be minted
# here; the issuer in the Pod gets the same key from a Secret.
ensure_oidc_key() {
    mkdir -p -- "$OIDC_DIR"
    chmod 700 -- "$STATE_DIR" "$OIDC_DIR"
    if [[ ! -f "$OIDC_DIR/oidc-key.pem" ]]; then
        (umask 077 && openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 \
            -out "$OIDC_DIR/oidc-key.pem" 2>/dev/null)
    fi
}

mint_token() {
    ensure_oidc_key
    python3 "$KIND_DIR/dev-oidc.py" mint "$OIDC_DIR" --out "$TOKEN_FILE"
}

# A first catalogue for the owner's computer. An existing one stays: the owner
# edits it.
write_catalog() {
    CATALOG_DIR="$STATE_DIR/catalog"
    # An older version of this script kept ConfigMap keys, which are files
    # without folders, in this place. They are moved aside, never deleted.
    if [[ -d "$CATALOG_DIR" ]]; then
        [[ -n "$(find "$CATALOG_DIR" -mindepth 1 -maxdepth 1 -type d -print -quit)" ]] && return
        mv -- "$CATALOG_DIR" "$CATALOG_DIR.old-$(date +%s)"
    fi
    mkdir -p -- "$CATALOG_DIR/workflows" "$CATALOG_DIR/runtime"
    local workflow
    for workflow in "$REPO_ROOT"/workflows/*.yaml; do
        [[ "$(basename "$workflow")" == template.yaml ]] && continue
        cp "$workflow" "$CATALOG_DIR/workflows/"
    done
    printf 'base: %s\n' "$BASE_IMAGE" >"$CATALOG_DIR/runtime/runtime-runner.yaml"
}

deploy_server() {
    step "Deploying narsor-server"
    ensure_oidc_key

    kube create secret generic narsor-dev-oidc \
        --from-file=oidc-key.pem="$OIDC_DIR/oidc-key.pem" \
        --dry-run=client -o yaml | kube apply -f -
    kube create configmap narsor-server-proxy \
        --from-file=Caddyfile="$KIND_DIR/Caddyfile" \
        --dry-run=client -o yaml | kube apply -f -
    # The parameter of the test admission policy narsor-task-pods
    # (tests/kind/policies), which the narsor-instance chart renders
    # elsewhere: without it the namespace admits no Pod.
    kube create configmap narsor-task-egress \
        --from-literal=required=false --from-literal=initImage="$EGRESS_INIT_IMAGE" \
        --dry-run=client -o yaml | kube apply -f -
    sed -e "s|SERVER_IMAGE|$SERVER_IMAGE|g" -e "s/narsor-user/$NAMESPACE/g" \
        "$KIND_DIR/server.yaml" | kube apply -f -
    # A restart also re-reads the ConfigMaps and the Secret when the image
    # stayed the same.
    kube rollout restart deployment/narsor-server >/dev/null
    kube rollout status deployment/narsor-server --timeout=180s
}

# Runs a command with a temporary port-forward to the server.
with_forward() {
    local pid status=0
    kube port-forward service/narsor-server "$LOCAL_PORT:8443" >/dev/null 2>&1 &
    pid=$!
    local _
    # Any HTTP answer means the forward is up.
    for _ in $(seq 1 30); do
        [[ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$LOCAL_PORT/")" != 000 ]] && break
        sleep 1
    done
    NARSOR_SERVER="http://127.0.0.1:$LOCAL_PORT" NARSOR_TOKEN_FILE="$TOKEN_FILE" "$@" || status=$?
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    return "$status"
}

deploy_controller() {
    step "Deploying narsor-controller"
    local cli="$BIN_DIR/narsor-cli"

    # A controller that has a credential already keeps it; it needs no code.
    if ! kube exec deploy/narsor-controller -- test -f /var/lib/narsor-controller/controller.credential 2>/dev/null; then
        local code
        code="$(with_forward "$cli" controller enroll-code --name "kind-$CLUSTER" | sed -n 's/^Enrollment code: //p')"
        [[ -n "$code" ]] || die "no enrollment code in the output of narsor-cli controller enroll-code"
        kube create secret generic narsor-controller-enrollment \
            --from-literal=code="$code" --dry-run=client -o yaml | kube apply -f -
    fi

    # The command names the controller kind (D68); older manifests ran the
    # binary bare.
    kube patch deployment/narsor-controller --type=json -p "[
      {\"op\": \"replace\", \"path\": \"/spec/template/spec/containers/0/image\", \"value\": \"$CONTROLLER_IMAGE\"},
      {\"op\": \"replace\", \"path\": \"/spec/template/spec/containers/0/command\",
       \"value\": [\"/opt/narsor/bin/narsor-controller\", \"kubernetes\"]}
    ]" >/dev/null
    # The runtime bundle comes from the controller's environment; the task
    # image from the catalogue that the owner approves.
    kube set env deployment/narsor-controller NARSOR_CONTROL_PLANE="$CONTROL_PLANE" \
        NARSOR_RUNTIME_BUNDLE="$RUNTIME_IMAGE" >/dev/null
    if [[ -n "$EGRESS_INIT_IMAGE" ]]; then
        kube set env deployment/narsor-controller NARSOR_EGRESS_INIT_IMAGE="$EGRESS_INIT_IMAGE" \
            NARSOR_EGRESS_FILTER_IMAGE="$EGRESS_FILTER_IMAGE" >/dev/null
    fi
    kube rollout status deployment/narsor-controller --timeout=180s

    # A rollout counts a Pod that crashes a moment later, so wait for the
    # lease; only then is the enrollment code spent and its Secret useless.
    local _
    for _ in $(seq 1 30); do
        if with_forward "$cli" controller list | grep -q 'holds the lease'; then
            kube delete secret narsor-controller-enrollment --ignore-not-found >/dev/null
            with_forward "$cli" controller list
            return
        fi
        sleep 2
    done
    kube logs deployment/narsor-controller --tail=20 >&2 || true
    die "the controller did not take the lease"
}

up() {
    require docker
    require kubectl
    require python3
    require openssl
    require gh
    kube get serviceaccount narsor-controller >/dev/null 2>&1 \
        || die "the cluster is not prepared: run deploy/kind/setup.sh first"
    kube get deployment narsor-controller >/dev/null 2>&1 \
        || die "deployment narsor-controller is missing: apply deploy/kubernetes/controller.yaml (registry $REGISTRY/) first"

    fetch_release
    build_images
    deploy_server
    mint_token
    deploy_controller
    write_catalog

    cat <<EOF

Narsor $RELEASE_VERSION runs in kind (context $CONTEXT, namespace $NAMESPACE).

  deploy/kind/server.sh forward              # in a separate terminal
  export NARSOR_SERVER=http://127.0.0.1:$LOCAL_PORT
  export NARSOR_TOKEN_FILE=$TOKEN_FILE
  $BIN_DIR/narsor-cli controller list

The token is valid for 12 h; deploy/kind/server.sh token makes a new one.
The server refuses new tasks until the owner approves a catalogue. A first one
is in $CATALOG_DIR; edit it, then:

  export NARSOR_CLIENT__CATALOG=$CATALOG_DIR
  export NARSOR_CLIENT__IMAGE__REGISTRY=$REGISTRY/narsor
  $BIN_DIR/narsor-cli catalog approve
EOF
}

down() {
    kube delete deployment narsor-server --ignore-not-found
    kube delete service narsor-server --ignore-not-found
    kube delete configmap narsor-server-config narsor-server-proxy --ignore-not-found
    kube delete secret narsor-dev-oidc --ignore-not-found
    kube scale deployment narsor-controller --replicas=0 2>/dev/null || true
}

case "${1:-}" in
    up) up ;;
    token) mint_token ;;
    forward) exec kubectl --context "$CONTEXT" -n "$NAMESPACE" port-forward service/narsor-server "$LOCAL_PORT:8443" ;;
    down) down ;;
    *) die "usage: $0 up | token | forward | down" ;;
esac
