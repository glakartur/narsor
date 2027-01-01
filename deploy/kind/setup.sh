#!/usr/bin/env bash
# Creates a disposable kind cluster for testing the Narsor Kubernetes backend.
#
# The script creates the Narsor namespace, applies the cluster contract's
# test admission policies (tests/kind/policies) and the vanilla site
# profile's manifests (deploy/site-profiles/vanilla/manifests), installs
# everything from deploy/kubernetes except controller.yaml (it needs a Narsor
# image, a control plane URL and an enrollment code), then writes the files
# for the live cluster smoke test.
#
# The site NetworkPolicy (narsor-site-task-egress) and the task egress
# acceptance test (tests/kind/task-egress.sh) need a network plugin that
# enforces NetworkPolicies. kindnet, the default CNI of kind 0.24 and later,
# enforces them; with an older kind, install a CNI such as Calico.
#
# Usage:
#   deploy/kind/setup.sh            # create or update the cluster
#   deploy/kind/setup.sh --delete   # delete the cluster and its local files
#
# Environment:
#   NARSOR_KIND_CLUSTER    kind cluster name (default: narsor)
#   NARSOR_KIND_NAMESPACE  Narsor namespace (default: narsor-user)
set -euo pipefail

REPO_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)"
MANIFESTS="$REPO_ROOT/deploy/kubernetes"
POLICIES="$REPO_ROOT/tests/kind/policies"
PROFILE_MANIFESTS="$REPO_ROOT/deploy/site-profiles/vanilla/manifests"
CLUSTER="${NARSOR_KIND_CLUSTER:-narsor}"
NAMESPACE="${NARSOR_KIND_NAMESPACE:-narsor-user}"
CONTEXT="kind-$CLUSTER"
STORAGE_CLASS=narsor-delete
# Smoke test credentials stay in the git-ignored build directory.
STATE_DIR="$REPO_ROOT/target/kind-$CLUSTER"

die() {
    printf 'Error: %s\n' "$*" >&2
    exit 1
}

require() {
    command -v "$1" >/dev/null 2>&1 || die "command '$1' not found (install package '$2')"
}

kube() {
    kubectl --context "$CONTEXT" "$@"
}

cluster_exists() {
    kind get clusters 2>/dev/null | grep -qx -- "$CLUSTER"
}

# Applies a sample manifest with the sample namespace replaced. The binding
# names contain the namespace too, so one replacement covers all of them.
apply_manifest() {
    sed "s/narsor-user/$NAMESPACE/g" "$MANIFESTS/$1" | kube apply -f -
}

delete_cluster() {
    if cluster_exists; then
        kind delete cluster --name "$CLUSTER"
    else
        printf 'kind cluster "%s" does not exist.\n' "$CLUSTER"
    fi
    rm -rf -- "$STATE_DIR"
}

check_server_version() {
    local minor
    minor="$(kube version -o json | sed -n '/"serverVersion"/,/}/s/.*"minor": *"\([0-9]*\).*/\1/p')"
    [[ -n "$minor" ]] || die "cannot read the Kubernetes server version"
    ((minor >= 30)) || die "Narsor needs Kubernetes 1.30+, the cluster has 1.$minor"
}

# The namespace with the label the test admission policies bind to (the
# vanilla site profile sets the same label).
create_namespace() {
    kube create namespace "$NAMESPACE" --dry-run=client -o yaml \
        | kube label -f - --local -o yaml narsor.dev/policy=enforce \
        | kube apply -f -
}

# The parameter of the test admission policy narsor-task-pods: without it
# the namespace admits no Pod. The narsor-instance chart renders it;
# deploy/kind/server.sh sets the egress-init image. An existing one stays.
create_task_egress_config_map() {
    kube -n "$NAMESPACE" get configmap narsor-task-egress >/dev/null 2>&1 && return
    kube -n "$NAMESPACE" create configmap narsor-task-egress \
        --from-literal=required=false --from-literal=initImage=
}

# A copy of kind's default local-path class. Narsor refuses a class whose
# volumes outlive their claims, because archive must destroy task storage.
create_storage_class() {
    local provisioner
    provisioner="$(kube get storageclass standard -o jsonpath='{.provisioner}')"
    kube apply -f - <<EOF
apiVersion: storage.k8s.io/v1
kind: StorageClass
metadata:
  name: $STORAGE_CLASS
provisioner: $provisioner
reclaimPolicy: Delete
volumeBindingMode: WaitForFirstConsumer
EOF
}

write_smoke_files() {
    local kubeconfig
    mkdir -p -- "$STATE_DIR"
    chmod 700 -- "$STATE_DIR"
    kubeconfig="$(kind get kubeconfig --name "$CLUSTER")"

    sed -n 's/^ *certificate-authority-data: *//p' <<<"$kubeconfig" | base64 -d >"$STATE_DIR/ca.pem"
    (
        umask 077
        kube -n "$NAMESPACE" create token narsor-controller --duration=24h >"$STATE_DIR/controller.token"
    )

    cat >"$STATE_DIR/smoke.env" <<EOF
export NARSOR_K8S_SMOKE_API_SERVER=$(sed -n 's/^ *server: *//p' <<<"$kubeconfig")
export NARSOR_K8S_SMOKE_NAMESPACE=$NAMESPACE
export NARSOR_K8S_SMOKE_TOKEN_FILE=$STATE_DIR/controller.token
export NARSOR_K8S_SMOKE_CA_FILE=$STATE_DIR/ca.pem
export NARSOR_K8S_SMOKE_STORAGE_CLASS=$STORAGE_CLASS
EOF
}

main() {
    require kind kind
    require kubectl kubectl
    require docker docker
    docker info >/dev/null 2>&1 || die "Docker is not running or not accessible (docker group?)"

    if [[ "${1:-}" == "--delete" ]]; then
        delete_cluster
        return
    fi
    [[ $# -eq 0 ]] || die "unknown argument: $1"

    if cluster_exists; then
        printf 'kind cluster "%s" exists, updating its resources.\n' "$CLUSTER"
    else
        kind create cluster --name "$CLUSTER" --wait 120s
    fi

    check_server_version
    create_storage_class

    kube apply -f "$POLICIES"
    create_namespace
    create_task_egress_config_map
    kube -n "$NAMESPACE" apply -f "$PROFILE_MANIFESTS"
    apply_manifest workload-serviceaccount.yaml
    apply_manifest controller-rbac.yaml

    write_smoke_files

    cat <<EOF

Cluster "$CLUSTER" is ready (context: $CONTEXT, namespace: $NAMESPACE).

Smoke test (the token is valid for 24 h; run this script again to renew it):
  source $STATE_DIR/smoke.env
  cargo test --test kubernetes_adapter live_cluster_smoke -- --ignored

controller.yaml is not installed. Before you install it, set the Narsor image,
NARSOR_CONTROL_PLANE and the Secret with the enrollment code (see controller.yaml).
deploy/kind/server.sh up does this for a local test.
EOF
}

main "$@"
