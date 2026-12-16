#!/usr/bin/env bash
# Smoke test of narsor-admin on a kind cluster (manual; not part of
# `cargo test`): add an instance, list it, read its claim code, upgrade it
# asleep and awake, and remove it. It also runs doctor as an administrator
# who may not impersonate, so that the probe Pod checks the contract.
#
#   tests/kind/narsor-admin.sh <images.json>
#
# The cluster must already deliver the cluster contract (the task
# StorageClass narsor-delete and the test admission policies of
# tests/kind/policies) and pull from the registry the images of
# <images.json> live in; deploy/kind/smoke-charts.sh --keep sets one up. The
# instance uses the vanilla site profile's namespace label and manifests.
# Make <images.json> with dist/images/build.sh ... --push |
# dist/images/images-json.sh. The test pushes a second image set (the same images
# with one more label) to that registry for the two-step upgrade.
#
# Variables:
#   NARSOR_KIND_CLUSTER  kind cluster name (default: narsor-charts)
#   NARSOR_ADMIN         the narsor-admin binary (default: target/debug/narsor-admin)
#
# Needs docker, kubectl, helm (>= 3.8) and python3. Exits 0 only when every
# check passes.
set -euo pipefail

[[ $# -eq 1 && -f "$1" ]] || { printf 'usage: %s <images.json>\n' "$0" >&2; exit 2; }
REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)"
IMAGES="$(cd -- "$(dirname -- "$1")" && pwd -P)/$(basename -- "$1")"
CLUSTER="${NARSOR_KIND_CLUSTER:-narsor-charts}"
CONTEXT="kind-$CLUSTER"
ADMIN="${NARSOR_ADMIN:-$REPO/target/debug/narsor-admin}"
USER_NAME=smoke
NS="narsor-u-$USER_NAME"
SYSTEM_NS=narsor-system

cd "$REPO"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/narsor-admin-smoke.XXXXXX")"
cleanup() {
    kube delete clusterrole,clusterrolebinding narsor-admin-smoke --ignore-not-found >/dev/null 2>&1 || true
    kube -n "$SYSTEM_NS" delete serviceaccount narsor-admin-smoke --ignore-not-found >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap cleanup EXIT

ok() { printf 'ok   %s\n' "$*"; }
fail() {
    printf 'FAIL %s\n' "$*"
    kube -n "$NS" get pods 2>/dev/null || true
    exit 1
}
kube() { kubectl --context "$CONTEXT" "$@"; }
admin() { "$ADMIN" --config "$WORK/admin.yaml" "$@"; }
revision() {
    helm --kube-context "$CONTEXT" history "$NS" -n "$SYSTEM_NS" -o json \
        | python3 -c 'import json,sys; print(max(r["revision"] for r in json.load(sys.stdin)))'
}
replicas() { kube -n "$NS" get deploy "$1" -o jsonpath='{.spec.replicas}'; }
image_of() { python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["images"][sys.argv[2]])' "$IMAGES" "$1"; }

for tool in docker kubectl helm python3; do command -v "$tool" >/dev/null || fail "$tool is not on PATH"; done
[[ -x "$ADMIN" ]] || fail "$ADMIN is missing; run cargo build -p narsor-admin"
kube get ns "$SYSTEM_NS" >/dev/null || fail "no $SYSTEM_NS on $CONTEXT: run deploy/kind/smoke-charts.sh --keep first"
kube get storageclass narsor-delete >/dev/null || fail "no StorageClass narsor-delete on $CONTEXT"
kube apply -f tests/kind/policies >/dev/null

cat > "$WORK/admin.yaml" <<YAML
kube_context: $CONTEXT
system_namespace: $SYSTEM_NS
chart: deploy/helm/narsor-instance
instance_url: https://narsor.example.invalid/u/{user}
oidc:
  # Never reached: the verifier fetches lazily, so the server starts.
  issuer: https://issuer.example.invalid
  audience: narsor-api
ready_timeout_secs: 300
namespace:
  mode: create
  labels:
    narsor.dev/policy: enforce
task_storage_class: narsor-delete
manifests: $REPO/deploy/site-profiles/vanilla/manifests
values:
  server:
    trustedProxies: [127.0.0.1/32]
YAML

# 1. add
admin instance add "$USER_NAME" --subject "User:$USER_NAME" --images "$IMAGES" > "$WORK/add.txt" \
    || { cat "$WORK/add.txt"; fail "instance add"; }
CODE="$(sed -n 's/^Claim code: //p' "$WORK/add.txt")"
[[ -n "$CODE" ]] || { cat "$WORK/add.txt"; fail "instance add printed no claim code"; }
ok "instance add printed a claim code"

# 2. list
admin instance list > "$WORK/list.txt"
grep -Eq "^$USER_NAME +$NS +[^ ]+ +(awake|idle) +no +- +-$" "$WORK/list.txt" \
    || { cat "$WORK/list.txt"; fail "instance list does not show $USER_NAME awake and unclaimed"; }
ok "instance list: $USER_NAME awake, unclaimed"

# 3. claim-code
[[ "$(admin instance claim-code "$USER_NAME")" == "$CODE" ]] || fail "claim-code differs from add"
ok "instance claim-code prints the same code"

# 4. registry
[[ "$(kube -n "$SYSTEM_NS" get configmap narsor-instances -o jsonpath="{.data.$USER_NAME}")" == "$NS" ]] \
    || fail "narsor-instances has no $USER_NAME: $NS"
ok "registry maps $USER_NAME to $NS"

# 5. doctor without the right to impersonate: every other right, no
# `impersonate`. RBAC refuses here; the Rancher proxy is not tested.
kube apply -f - >/dev/null <<YAML
apiVersion: v1
kind: ServiceAccount
metadata: {name: narsor-admin-smoke, namespace: $SYSTEM_NS}
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata: {name: narsor-admin-smoke}
rules:
  - {apiGroups: ["*"], resources: ["*"], verbs: [get, list, watch, create, update, patch, delete]}
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRoleBinding
metadata: {name: narsor-admin-smoke}
roleRef: {apiGroup: rbac.authorization.k8s.io, kind: ClusterRole, name: narsor-admin-smoke}
subjects: [{kind: ServiceAccount, name: narsor-admin-smoke, namespace: $SYSTEM_NS}]
YAML
(
    umask 077
    kubectl config view --raw --minify --context "$CONTEXT" > "$WORK/kubeconfig"
    kubectl --kubeconfig "$WORK/kubeconfig" config set-credentials smoke \
        --token="$(kube -n "$SYSTEM_NS" create token narsor-admin-smoke)" >/dev/null
    kubectl --kubeconfig "$WORK/kubeconfig" config set-context "$CONTEXT" --user=smoke >/dev/null
)
CONTROLLER_OUTCOMES=(no-privileged-pods no-host-path controller-protected)
# doctor_finds <allow_probe_pod> <finding>: the finding of each outcome that
# is checked as the controller; no probe Pod and the same state PVC after it.
doctor_finds() {
    local outcome pvc
    pvc="$(kube -n "$NS" get pvc narsor-controller-state -o jsonpath='{.metadata.uid}')"
    { cat "$WORK/admin.yaml"; printf 'allow_probe_pod: %s\n' "$1"; } > "$WORK/probe.yaml"
    KUBECONFIG="$WORK/kubeconfig" "$ADMIN" --config "$WORK/probe.yaml" doctor "$USER_NAME" \
        > "$WORK/doctor.txt" 2>&1 || true
    for outcome in "${CONTROLLER_OUTCOMES[@]}"; do
        grep -Eq "^  $outcome +hardening +$2(:|$)" "$WORK/doctor.txt" \
            || { cat "$WORK/doctor.txt"; fail "doctor, allow_probe_pod $1: $outcome is not '$2'"; }
    done
    [[ -z "$(kube -n "$NS" get pods -l narsor.dev/doctor-probe -o name)" ]] || fail "a probe Pod remained"
    [[ "$(kube -n "$NS" get pvc narsor-controller-state \
        -o jsonpath='{.metadata.uid}{.metadata.deletionTimestamp}')" == "$pvc" ]] \
        || fail "doctor changed the state PVC"
}
doctor_finds false unverified
grep -q 'set allow_probe_pod' "$WORK/doctor.txt" || fail "doctor does not name allow_probe_pod"
ok "doctor without impersonation: unverified, and it names the setting"
doctor_finds true delivered
grep -q 'Creating the probe Pod narsor-doctor-probe-' "$WORK/doctor.txt" || fail "doctor did not announce the Pod"
ok "doctor with a probe Pod: delivered, the Pod is gone"
# The admission bindings select the namespace by this label.
kube label namespace "$NS" narsor.dev/policy- >/dev/null
doctor_finds true "not delivered"
kube label namespace "$NS" narsor.dev/policy=enforce >/dev/null
ok "doctor with a probe Pod and no admission rules: not delivered, the state PVC stays"

# 6. upgrade asleep: one revision, nothing wakes up.
kube -n "$NS" scale deploy/narsor-server deploy/narsor-controller --replicas=0 >/dev/null
before="$(revision)"
admin upgrade "$USER_NAME" --images "$IMAGES" >/dev/null || fail "upgrade of the sleeping instance"
[[ "$(replicas narsor-server)" == 0 && "$(replicas narsor-controller)" == 0 ]] \
    || fail "the upgrade woke the instance"
[[ "$(revision)" == "$((before + 1))" ]] || fail "the sleeping upgrade made $(( $(revision) - before )) revisions, not 1"
ok "upgrade of a sleeping instance: 1 revision, replicas still 0"

# 7. upgrade awake to a second image set: server first, then controller.
kube -n "$NS" scale deploy/narsor-server deploy/narsor-controller --replicas=1 >/dev/null
kube -n "$NS" rollout status deploy/narsor-server --timeout=300s >/dev/null
kube -n "$NS" rollout status deploy/narsor-controller --timeout=300s >/dev/null
relabel() {
    local from="$1" name="${1%@*}"
    printf 'FROM %s\nLABEL dev.narsor.smoke=b\n' "$from" | docker build --quiet -t "$name:smoke-b" - >/dev/null 2>&1
    docker push --quiet "$name:smoke-b" >/dev/null
    docker image inspect --format '{{range .RepoDigests}}{{println .}}{{end}}' "$name:smoke-b" \
        | grep -m1 "^$name@sha256:"
}
SERVER_B="$(relabel "$(image_of server)")"
CONTROLLER_B="$(relabel "$(image_of controller)")"
python3 - "$IMAGES" "$SERVER_B" "$CONTROLLER_B" > "$WORK/images-b.json" <<'PY'
import json, sys
images = json.load(open(sys.argv[1]))
images["images"]["server"], images["images"]["controller"] = sys.argv[2], sys.argv[3]
print(json.dumps(images))
PY
before="$(revision)"
admin upgrade "$USER_NAME" --images "$WORK/images-b.json" >/dev/null || fail "upgrade of the awake instance"
[[ "$(revision)" == "$((before + 2))" ]] || fail "the awake upgrade made $(( $(revision) - before )) revisions, not 2"
newest_rs() {
    kube -n "$NS" get rs -l "app.kubernetes.io/name=$1" \
        -o jsonpath='{range .items[*]}{.metadata.creationTimestamp}{"\n"}{end}' | sort | tail -1
}
[[ "$(newest_rs narsor-server)" < "$(newest_rs narsor-controller)" ]] \
    || fail "the controller's ReplicaSet is not newer than the server's"
ok "upgrade of an awake instance: 2 revisions, server before controller"

# 8. remove
admin instance remove "$USER_NAME" --yes >/dev/null || fail "instance remove"
kube get ns "$NS" >/dev/null 2>&1 && fail "$NS still exists"
[[ -z "$(kube -n "$SYSTEM_NS" get configmap narsor-instances -o jsonpath="{.data.$USER_NAME}")" ]] \
    || fail "the registry still has $USER_NAME"
ok "instance remove deleted the namespace and the registry entry"
