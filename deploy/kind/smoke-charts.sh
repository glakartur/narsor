#!/usr/bin/env bash
# Smoke test of the Helm charts (deploy/helm) on a kind cluster: delivers
# the cluster contract the way a cluster administrator would (a task
# StorageClass and the test admission policies of tests/kind/policies),
# installs two instances (alice, bob) into namespaces prepared with the
# vanilla site profile, enrolls alice's controller through the internal
# Service, and checks the listeners, the admission bindings and that the
# seeded objects survive upgrades. A third instance (carol) and the gateway
# start in namespaces with a quota on CPU and memory and no LimitRange. For
# a test only.
#
#   deploy/kind/smoke-charts.sh [--keep]
#
# --keep leaves the cluster running at the end.
#
# Variables:
#   NARSOR_KIND_CLUSTER        kind cluster name (default: narsor-charts)
#   NARSOR_KIND_REGISTRY       local registry the cluster pulls from
#                              (default: localhost:5001)
#   NARSOR_KIND_REGISTRY_NAME  its container (default: kind-registry)
#   NARSOR_RELEASE_DIR         release archives for dist/images/build.sh
#                              (default: build them with dist/package-linux.sh)
#
# Needs docker, kind, kubectl, helm (>= 3.14), curl, python3 with
# `cryptography`, and openssl. Exits 0 only when every check passes.
set -euo pipefail

KEEP=false
case "${1:-}" in
    "") ;;
    --keep) KEEP=true ;;
    *) printf 'usage: %s [--keep]\n' "$0" >&2; exit 2 ;;
esac

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)"
CLUSTER="${NARSOR_KIND_CLUSTER:-narsor-charts}"
REGISTRY="${NARSOR_KIND_REGISTRY:-localhost:5001}"
REGISTRY_NAME="${NARSOR_KIND_REGISTRY_NAME:-kind-registry}"
REGISTRY_PORT="${REGISTRY##*:}"
CONTEXT="kind-$CLUSTER"
SYSTEM_NS=narsor-system
OIDC_PORT=5556
LOCAL_PORT=18080

cd "$REPO"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/narsor-smoke-charts.XXXXXX")"
FORWARD_PID=""

cleanup() {
    local status=$?
    [[ -n "$FORWARD_PID" ]] && kill "$FORWARD_PID" 2>/dev/null || true
    rm -rf "$WORK"
    if ! $KEEP; then
        kind delete cluster --name "$CLUSTER" >/dev/null 2>&1 || true
    fi
    exit "$status"
}
trap cleanup EXIT

step() { printf '\n== %s\n' "$*" >&2; }
ok() { printf 'ok   %s\n' "$*"; }
fail() {
    printf 'FAIL %s\n' "$*"
    exit 1
}
require() { command -v "$1" >/dev/null || fail "$1 is not on PATH"; }
kube() { kubectl --context "$CONTEXT" "$@"; }

for tool in docker kind kubectl helm curl python3 openssl; do require "$tool"; done

# 1. The cluster with the kind local-registry recipe.
create_cluster() {
    step "Cluster $CLUSTER with registry $REGISTRY"
    if [[ "$(docker inspect -f '{{.State.Running}}' "$REGISTRY_NAME" 2>/dev/null)" != true ]]; then
        docker run -d --restart=always -p "127.0.0.1:$REGISTRY_PORT:5000" --network bridge \
            --name "$REGISTRY_NAME" registry:2 >/dev/null
    fi
    if ! kind get clusters 2>/dev/null | grep -qx "$CLUSTER"; then
        kind create cluster --name "$CLUSTER" --wait 120s --config=- <<EOF
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
containerdConfigPatches:
  - |-
    [plugins."io.containerd.grpc.v1.cri".registry]
      config_path = "/etc/containerd/certs.d"
EOF
    fi
    for node in $(kind get nodes --name "$CLUSTER"); do
        docker exec "$node" mkdir -p "/etc/containerd/certs.d/$REGISTRY"
        printf '[host."http://%s:5000"]\n' "$REGISTRY_NAME" \
            | docker exec -i "$node" cp /dev/stdin "/etc/containerd/certs.d/$REGISTRY/hosts.toml"
    done
    if [[ "$(docker inspect -f '{{json .NetworkSettings.Networks.kind}}' "$REGISTRY_NAME")" == null ]]; then
        docker network connect kind "$REGISTRY_NAME"
    fi
    kube apply -f - >/dev/null <<EOF
apiVersion: v1
kind: ConfigMap
metadata:
  name: local-registry-hosting
  namespace: kube-public
data:
  localRegistryHosting.v1: |
    host: "$REGISTRY"
EOF
    ok "cluster $CLUSTER"
}

# 2. The images, by digest.
build_images() {
    step "Images"
    local release="${NARSOR_RELEASE_DIR:-}"
    if [[ -z "$release" ]]; then
        bash dist/package-linux.sh >&2
        release=dist/release
    fi
    dist/images/build.sh "$release" "$REGISTRY/narsor" smoke --push > "$WORK/images.txt"
    image() { awk -v c="$1" '$1 == c { print $2 }' "$WORK/images.txt"; }
    SERVER_IMAGE="$(image server)"
    CONTROLLER_IMAGE="$(image controller)"
    RUNTIME_IMAGE="$(image runtime)"
    EGRESS_INIT_IMAGE="$(image egress-init)"
    EGRESS_FILTER_IMAGE="$(image egress-filter)"

    local oidc="$REGISTRY/narsor/narsor-dev-oidc"
    docker build --quiet -f deploy/kind/dev-oidc.Dockerfile -t "$oidc:smoke" deploy/kind >&2
    docker push --quiet "$oidc:smoke" >&2
    GATEWAY_IMAGE="$(image gateway)"
    OIDC_IMAGE="$(docker image inspect --format '{{range .RepoDigests}}{{println .}}{{end}}' "$oidc:smoke" \
        | grep -m1 "^$oidc@sha256:")"
    for reference in "$SERVER_IMAGE" "$CONTROLLER_IMAGE" "$RUNTIME_IMAGE" \
        "$EGRESS_INIT_IMAGE" "$EGRESS_FILTER_IMAGE" "$GATEWAY_IMAGE" "$OIDC_IMAGE"; do
        [[ "$reference" == *@sha256:* ]] || fail "image without a digest: '$reference'"
    done
    ok "images pushed by digest"
}

# 3. The cluster administrator's part of the cluster contract.
install_cluster_contract() {
    step "Cluster contract"
    local provisioner
    provisioner="$(kube get storageclass standard -o jsonpath='{.provisioner}')"
    kube apply -f - >/dev/null <<EOF
apiVersion: storage.k8s.io/v1
kind: StorageClass
metadata:
  name: narsor-delete
provisioner: $provisioner
reclaimPolicy: Delete
volumeBindingMode: WaitForFirstConsumer
EOF
    kube apply -f tests/kind/policies >/dev/null
    kube create namespace "$SYSTEM_NS" --dry-run=client -o yaml | kube apply -f - >/dev/null
    ok "task StorageClass, admission policies and $SYSTEM_NS"
}

# The instance namespace as the vanilla site profile makes it: the label
# the admission bindings select and the profile's manifests.
prepare_namespace() {
    local ns="$1"
    kube create namespace "$ns" --dry-run=client -o yaml \
        | kube label -f - --local -o yaml narsor.dev/policy=enforce \
        | kube apply -f - >/dev/null
    kube -n "$ns" apply -f deploy/site-profiles/vanilla/manifests >/dev/null
}

# 4. An instance with a development OIDC issuer beside its server, in a
# prepared namespace. Further arguments go to Helm.
install_instance() {
    local user="$1" ns="narsor-u-$1"
    shift
    step "narsor-$user"
    cat > "$WORK/values-$user.yaml" <<EOF
images:
  server: $SERVER_IMAGE
  controller: $CONTROLLER_IMAGE
  runtime: $RUNTIME_IMAGE
  egressInit: $EGRESS_INIT_IMAGE
  egressFilter: $EGRESS_FILTER_IMAGE
server:
  extraContainers:
    - name: oidc
      image: $OIDC_IMAGE
      args: ["serve", "/var/lib/oidc", "--port", "$OIDC_PORT"]
      resources:
        requests: {cpu: 50m, memory: 64Mi}
        limits: {cpu: 100m, memory: 128Mi}
      securityContext:
        allowPrivilegeEscalation: false
        readOnlyRootFilesystem: true
        capabilities:
          drop: ["ALL"]
      volumeMounts:
        - { name: oidc, mountPath: /var/lib/oidc, readOnly: true }
  extraVolumes:
    - name: oidc
      secret:
        secretName: narsor-dev-oidc
EOF
    helm --kube-context "$CONTEXT" upgrade --install "narsor-$user" deploy/helm/narsor-instance \
        -n "$SYSTEM_NS" "$@" -f "$WORK/values-$user.yaml" \
        --set user="$user" \
        --set oidc.issuer="http://127.0.0.1:$OIDC_PORT" \
        --set oidc.audience=narsor-api \
        --set server.ownerSubject=kind-owner \
        --set 'server.trustedProxies={127.0.0.1/32}' >/dev/null
    kube -n "$ns" create secret generic narsor-dev-oidc \
        --from-file=oidc-key.pem="$WORK/oidc/oidc-key.pem" --dry-run=client -o yaml \
        | kube apply -f - >/dev/null
    ok "narsor-$user installed"
}

# 4b. The rendered chart gives the controller its environment settings: the
# task resources and the task Secret in backend.yaml, the slot limit in the
# server configuration, and no part of the chart holds a catalogue. Values
# that the chart removed change nothing.
check_rendered() {
    local rendered="$WORK/rendered-alice.yaml" expected
    local -a template=(helm template narsor-alice deploy/helm/narsor-instance
        -n "$SYSTEM_NS" -f "$WORK/values-alice.yaml"
        --set user=alice --set oidc.issuer=http://127.0.0.1 --set oidc.audience=narsor-api
        --set 'server.trustedProxies={127.0.0.1/32}')
    "${template[@]}" >"$rendered"
    "${template[@]}" --set server.secretsInit=null \
        --set server.catalogInit.resources.limits.cpu=1 --set 'catalog.files.x\.yaml=old' \
        | cmp -s - "$rendered" || fail "the values of an older release render another chart"
    for expected in 'max_concurrent_tasks: 2' \
        'task_secret: "narsor-task-secrets"' 'max_task_resources:' 'default_task_resources:' \
        'value: /etc/narsor/controller/backend.yaml'; do
        grep -qF -- "$expected" "$rendered" || fail "the rendered chart has no '$expected'"
    done
    if grep -qE 'narsor-catalog|catalog_dir:|/etc/narsor/catalog|^ +catalog:' "$rendered"; then
        fail "the rendered chart still holds or reads a catalogue"
    fi
    ok "the rendered chart carries the controller's environment settings"
}

# 4c. The gateway chart with and without the login, and with the values of a
# release older than the login (`narsor-admin upgrade` reuses them).
check_gateway_rendered() {
    local rendered="$WORK/rendered-gateway.yaml" expected
    local image="r.example/narsor/gateway@sha256:$(printf '0%.0s' {1..64})"
    local -a base=(helm template narsor-gateway deploy/helm/narsor-gateway -n "$SYSTEM_NS"
        --set "image=$image" --set routing.baseDomain=narsor.example
        --set oidc.issuer=https://issuer.example --set oidc.audience=narsor-api
        --set oidc.clientId=gw --set ingress.enabled=true --set ingress.tls.secretName=wildcard)
    local -a login=(--set login.host=auth.narsor.example
        --set login.clientSecret.name=gw-client --set login.clientSecret.key=secret)
    "${base[@]}" "${login[@]}" >"$rendered"
    for expected in '--login-url=https://auth.narsor.example' 'secretName: gw-client' \
        'host: "auth.narsor.example"' 'hosts: ["auth.narsor.example"]' \
        'nginx.ingress.kubernetes.io/proxy-body-size: 48m'; do
        grep -qF -- "$expected" "$rendered" || fail "the gateway chart has no '$expected'"
    done
    for expected in '' 'login=null'; do
        "${base[@]}" ${expected:+--set "$expected"} >"$rendered"
        if grep -qE -- '--login-|login-client-secret' "$rendered"; then
            fail "the gateway chart renders a login that is off"
        fi
    done
    if "${base[@]}" --set login.host=auth.narsor.example >/dev/null 2>&1; then
        fail "the gateway chart accepts a login host without a client secret"
    fi
    ok "the gateway chart renders the login only when it is set"
}

# 5. The server is ready on its internal listener.
check_ready() {
    local ns="narsor-u-$1"
    kube -n "$ns" rollout status deploy/narsor-server --timeout=300s >&2 \
        || { kube -n "$ns" get pods >&2; fail "narsor-server in $ns did not become ready"; }
    kube -n "$ns" exec deploy/narsor-server -c server -- \
        curl -fsS "http://127.0.0.1:8081/internal/v1/ready" >/dev/null \
        || fail "GET /internal/v1/ready inside the server Pod of $ns"
    ok "$ns: the server is ready (internal /internal/v1/ready)"
}

forward() {
    local ns="$1"
    kube -n "$ns" port-forward svc/narsor-server "$LOCAL_PORT:8080" >/dev/null 2>&1 &
    FORWARD_PID=$!
    local _
    for _ in $(seq 1 30); do
        [[ "$(curl -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:$LOCAL_PORT/")" != 000 ]] && return
        sleep 1
    done
    fail "port-forward to narsor-server in $ns"
}

stop_forward() {
    kill "$FORWARD_PID" 2>/dev/null || true
    wait "$FORWARD_PID" 2>/dev/null || true
    FORWARD_PID=""
}

# GET or POST on the public port: "<status> <body file>".
public() {
    local method="$1" path="$2" proxied="$3" body="${4:-}"
    local args=(-s -o "$WORK/body" -w '%{http_code}' -X "$method"
        -H "Authorization: Bearer $(cat "$WORK/token")")
    $proxied && args+=(-H 'X-Forwarded-Proto: https')
    [[ -n "$body" ]] && args+=(-H 'Content-Type: application/json' -d "$body")
    curl "${args[@]}" "http://127.0.0.1:$LOCAL_PORT$path"
}

# 6. The controller enrolls through the internal Service and takes the lease.
check_enrollment() {
    local ns=narsor-u-alice status code
    step "Enrollment in $ns"
    forward "$ns"
    python3 deploy/kind/dev-oidc.py mint "$WORK/oidc" --port "$OIDC_PORT" --out "$WORK/token" >&2
    status="$(public POST /control/v1/enrollments true '{"name": "kind"}')"
    [[ "$status" == 200 || "$status" == 201 ]] \
        || fail "enrollment code: HTTP $status $(cat "$WORK/body")"
    code="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["enrollment_code"])' "$WORK/body")"
    kube -n "$ns" create secret generic narsor-bootstrap-enrollment --from-literal=code="$code" \
        --dry-run=client -o yaml | kube apply -f - >/dev/null
    kube -n "$ns" rollout restart deploy/narsor-controller >/dev/null
    local _
    for _ in $(seq 1 30); do
        status="$(public GET /control/v1/controllers true)"
        if [[ "$status" == 200 ]] && python3 -c \
            'import json,sys; sys.exit(0 if any(c["holds_lease"] for c in json.load(open(sys.argv[1]))["controllers"]) else 1)' \
            "$WORK/body"; then
            ok "$ns: the controller reached narsor-server.$ns.svc:8081 and holds the lease"
            return
        fi
        sleep 2
    done
    kube -n "$ns" logs deploy/narsor-controller --tail=30 >&2 || true
    fail "$ns: the controller did not take the lease within 60 s"
}

# 7. The public listener checks the proxy and has no internal routes.
check_public_port() {
    local status
    status="$(public GET /control/v1/controllers false)"
    [[ "$status" == 403 ]] || fail "public port without X-Forwarded-Proto: HTTP $status, expected 403"
    ok "public port: a request not from the proxy is refused (403)"
    status="$(public GET /internal/v1/ready true)"
    [[ "$status" == 404 ]] || fail "public port, /internal/v1/ready: HTTP $status, expected 404"
    ok "public port: /internal/v1/ready is not served (404)"
    stop_forward
}

# 8. The bindings deny a foreign Pod and a foreign ConfigMap of the
# controller in a labelled namespace and leave other namespaces alone.
check_admission() {
    local ns=narsor-u-bob output
    step "Admission in $ns"
    # A Pod that passes Pod Security "restricted", so that only the Narsor
    # policies can refuse it.
    local overrides='{"spec": {"securityContext": {"runAsNonRoot": true, "runAsUser": 1000,
        "seccompProfile": {"type": "RuntimeDefault"}},
      "containers": [{"name": "probe", "image": "busybox",
        "securityContext": {"allowPrivilegeEscalation": false, "capabilities": {"drop": ["ALL"]}}}]}}'
    probe() {
        kube -n "$ns" run "probe-$1" --image=busybox --restart=Never --overrides="$overrides" \
            --as="system:serviceaccount:$ns:narsor-controller" 2>&1 || true
    }
    output="$(probe 1)"
    [[ "$output" == *"narsor-task-pods"*"denied"* ]] || fail "busybox as the controller: $output"
    ok "$ns: a foreign Pod of the controller is denied by narsor-task-pods"
    as_controller() {
        kube -n "$ns" "$@" --dry-run=server --as="system:serviceaccount:$ns:narsor-controller" 2>&1 || true
    }
    output="$(as_controller create configmap probe-foreign)"
    [[ "$output" == *"narsor-component-files"*"denied"* ]] || fail "a foreign ConfigMap as the controller: $output"
    output="$(as_controller create -f - <<'EOF'
apiVersion: v1
kind: ConfigMap
metadata:
  name: narsor-component-probe
  labels: {app.kubernetes.io/managed-by: narsor, narsor.dev/component: component-files}
immutable: true
EOF
)"
    [[ "$output" == *"created"* ]] || fail "the ConfigMap of a component as the controller: $output"
    output="$(as_controller delete configmap narsor-controller-config --wait=false)"
    [[ "$output" == *"narsor-controller-delete-guard"*"denied"* ]] \
        || fail "a delete of narsor-controller-config as the controller: $output"
    ok "$ns: the controller creates and deletes only the ConfigMaps of component files"
    output="$(as_controller create -f - <<'EOF'
apiVersion: v1
kind: Secret
metadata:
  name: probe-token
  annotations: {kubernetes.io/service-account.name: default}
type: kubernetes.io/service-account-token
EOF
)"
    [[ "$output" == *"narsor-launch-secrets"*"denied"* ]] || fail "a token Secret as the controller: $output"
    ok "$ns: the controller cannot make a service-account token"
    output="$(kube -n default run probe-default --image=busybox --restart=Never --dry-run=server 2>&1)" \
        || fail "a Pod outside the Narsor namespaces was refused: $output"
    ok "default: a Pod outside the Narsor namespaces is admitted"
}

# 8b. The controller may patch the two store Secrets by name and has no
# get, list or watch right on Secrets.
check_controller_secret_rights() {
    local ns=narsor-u-alice verb name answer
    step "Secret rights of the controller in $ns"
    can_i() {
        kube -n "$ns" auth can-i "$@" --as="system:serviceaccount:$ns:narsor-controller" 2>/dev/null || true
    }
    for verb in get list watch; do
        answer="$(can_i "$verb" secrets)"
        [[ "$answer" == no ]] || fail "the controller may $verb secrets: $answer"
    done
    ok "$ns: the controller cannot get, list or watch a Secret"
    for name in narsor-task-secrets narsor-observer-secrets; do
        answer="$(can_i patch "secrets/$name")"
        [[ "$answer" == yes ]] || fail "the controller may not patch secrets/$name: $answer"
    done
    answer="$(can_i patch secrets/probe-other)"
    [[ "$answer" == no ]] || fail "the controller may patch another Secret: $answer"
    ok "$ns: the controller may patch only narsor-task-secrets and narsor-observer-secrets"
}

# 9. The user's edits survive upgrades with seed=false and seed=true.
check_seed_kept() {
    local ns=narsor-u-alice seed
    step "Seed kept in $ns"
    kube -n "$ns" patch configmap narsor-controller-config --type merge \
        -p '{"data": {"notes.txt": "edited by the user"}}' >/dev/null
    for seed in false true; do
        helm --kube-context "$CONTEXT" upgrade narsor-alice deploy/helm/narsor-instance \
            -n "$SYSTEM_NS" --reuse-values --set seed="$seed" >/dev/null
        [[ "$(kube -n "$ns" get configmap narsor-controller-config -o jsonpath='{.data.notes\.txt}')" \
            == "edited by the user" ]] || fail "the user's edit is gone after the upgrade with seed=$seed"
        ok "$ns: the user's edit survives helm upgrade with seed=$seed"
    done
}

# 10. The quota of a Rancher project without a LimitRange: it refuses a Pod
# with a container that lacks one of the four values.
create_quota() {
    local ns="$1" cpu="$2" memory="$3"
    kube create namespace "$ns" --dry-run=client -o yaml | kube apply -f - >/dev/null
    kube -n "$ns" create quota compute --dry-run=client -o yaml \
        --hard="requests.cpu=$cpu,requests.memory=$memory,limits.cpu=$cpu,limits.memory=$memory" \
        | kube apply -f - >/dev/null
    [[ -z "$(kube -n "$ns" get limitrange -o name)" ]] || fail "$ns has a LimitRange"
}

# The instance with the values of the rancher-kyverno profile. Its
# controller exits without an enrollment code, so the code comes first.
check_quota_instance() {
    local ns=narsor-u-carol task restarts
    create_quota "$ns" 2 2Gi
    awk '/^values:/ { on = 1; next } /^[^ #]/ { on = 0 } on { sub(/^  /, ""); print }' \
        deploy/site-profiles/rancher-kyverno/admin.yaml > "$WORK/profile-values.yaml"
    kube -n "$ns" create secret generic narsor-bootstrap-enrollment --dry-run=client -o yaml \
        --from-literal=code="nse.enr-$(openssl rand -hex 16).$(openssl rand -hex 32)" \
        | kube apply -f - >/dev/null
    install_instance carol -f "$WORK/profile-values.yaml"
    check_ready carol
    # The first controller can exit and restart while the server starts. A
    # new one finds the server ready.
    kube -n "$ns" rollout restart deploy/narsor-controller >/dev/null
    kube -n "$ns" rollout status deploy/narsor-controller --timeout=300s >&2 \
        || fail "narsor-controller in $ns did not become ready"
    # The Deployment has no readiness probe: a controller that cannot run
    # exits within this time.
    sleep 20
    restarts="$(kube -n "$ns" get pods -l app.kubernetes.io/name=narsor-controller \
        -o jsonpath='{range .items[*]}{.status.containerStatuses[0].ready}:{.status.containerStatuses[0].restartCount}{end}')"
    [[ "$restarts" == true:0 ]] || {
        kube -n "$ns" logs deploy/narsor-controller --previous --tail=20 >&2 || true
        fail "narsor-controller in $ns does not stay up ($restarts)"
    }
    task='{"spec": {"containers": [{"name": "task", "image": "busybox", "resources": {
        "requests": {"cpu": "1", "memory": "512Mi"}, "limits": {"cpu": "1", "memory": "512Mi"}}}]}}'
    kube -n "$ns" run task --image=busybox --restart=Never --overrides="$task" --dry-run=server >/dev/null \
        || fail "the quota of $ns refuses the largest task next to the server and the controller"
    ok "$ns: the server, the controller and the largest task fit a quota without a LimitRange"
}

# The gateway with the documented CPU limit. The quota has room for two
# gateway Pods, which an update needs.
check_quota_gateway() {
    local ns=narsor-quota-gateway
    step "Gateway in $ns"
    create_quota "$ns" 1 512Mi
    helm --kube-context "$CONTEXT" upgrade --install narsor-gateway deploy/helm/narsor-gateway \
        -n "$ns" --set image="$GATEWAY_IMAGE" --set routing.baseDomain=narsor.example \
        --set oidc.issuer=https://issuer.example --set oidc.audience=narsor-api \
        --set resources.limits.cpu=500m >/dev/null
    kube -n "$ns" rollout status deploy/narsor-gateway --timeout=300s >&2 \
        || { kube -n "$ns" get pods,events >&2; fail "narsor-gateway in $ns did not become ready"; }
    kube -n "$ns" rollout restart deploy/narsor-gateway >/dev/null
    kube -n "$ns" rollout status deploy/narsor-gateway --timeout=300s >&2 \
        || { kube -n "$ns" get pods,events >&2; fail "narsor-gateway in $ns did not update"; }
    ok "$ns: the gateway starts and updates in a quota without a LimitRange"
}

mkdir -p "$WORK/oidc"
(umask 077 && openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 \
    -out "$WORK/oidc/oidc-key.pem" 2>/dev/null)

create_cluster
build_images
install_cluster_contract
prepare_namespace narsor-u-alice
install_instance alice
check_rendered
check_gateway_rendered
prepare_namespace narsor-u-bob
install_instance bob
check_ready alice
check_ready bob
check_enrollment
check_public_port
check_admission
check_controller_secret_rights
check_seed_kept
check_quota_instance
check_quota_gateway
step "All checks passed"
if $KEEP; then
    printf 'The cluster %s is kept (--keep).\n' "$CLUSTER" >&2
fi
