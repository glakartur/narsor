#!/usr/bin/env bash
# Acceptance test of the task egress filter on a kind cluster (manual; not
# part of `cargo test`). It runs real task Pods of a Narsor instance and runs
# commands in their `runner` container (`kubectl exec -c runner`), so it
# checks what a task can and cannot reach:
#
#   - a listed host answers over HTTPS; an unlisted name gets NXDOMAIN and
#     the server records a `dns` attempt for the task;
#   - a connection to an unlisted IP with the TLS name of a listed host
#     reaches the listed host (the certificate check passes);
#   - a wildcard entry allows one label level only;
#   - a host listed with port 22 gets through on 22 and not on 2222;
#   - UDP, IPv6 and ICMP leave the Pod nowhere, and DNS of a listed name
#     still works;
#   - an entry added while a task runs reaches the task in 120 s or less;
#   - where Kyverno enforces a required filter: `egress off` is refused and
#     a task Pod without the filter is not admitted;
#   - with the filter off, the next task Pod has no filter containers;
#   - `kubectl top` of the filter container under a curl loop (printed).
#
#   tests/kind/task-egress.sh                   # run the checks
#   tests/kind/task-egress.sh --print-workflow  # print the probe workflow
#
# Before you run it:
#
#   1. A kind cluster with a running instance: deploy/kind/setup.sh, then
#      deploy/kind/server.sh up (or deploy/kind/smoke-charts.sh --keep), with
#      the egress filter images set for the controller. The cluster network
#      plugin must enforce NetworkPolicies (see deploy/kind/setup.sh).
#   2. A port-forward to the server (deploy/kind/server.sh forward) and
#      NARSOR_SERVER and NARSOR_TOKEN_FILE set for the owner.
#   3. The test image as the task image of the approved catalogue: put
#      `base: $NARSOR_EGRESS_TEST_IMAGE` in runtime/runtime-runner.yaml of
#      the catalogue folder. The image must carry curl, getent (glibc or
#      musl), an `nc` with `-u` and `-w` (OpenBSD netcat, or BusyBox), ping,
#      sh and sleep. A Debian image with curl, netcat-openbsd and
#      iputils-ping installed is enough. The checks run as the task UID, so
#      ping may fail for lack of a raw socket too: this test counts any
#      failure of ping as a pass and says so.
#   4. The probe workflow in the same catalogue folder: save the output of
#      `--print-workflow` as workflows/egress-probe.yaml, then
#      `narsor-cli catalog approve`. Its only step sleeps, so the task Pod
#      stays running while the checks run.
#
# The test changes the owner's egress settings of the instance (on, entries,
# off) and restores the on/off state and removes the entries it added when
# it ends. It archives the tasks it created and deletes the test namespace.
#
# Variables:
#   NARSOR_KIND_CLUSTER         kind cluster name (default: narsor)
#   NARSOR_KIND_NAMESPACE       namespace of the instance (default: narsor-user)
#   NARSOR_CLI                  the narsor-cli binary (default: target/debug/narsor-cli)
#   NARSOR_EGRESS_TEST_IMAGE    the task image with the tools (documentation and
#                               the preflight message only; the catalogue sets it)
#   NARSOR_EGRESS_WORKFLOW      the probe workflow (default: egress-probe)
#   NARSOR_EGRESS_PEER_IMAGE    image with socat and sh for the in-cluster TCP/UDP
#                               peer (default: docker.io/alpine/socat:latest)
#   NARSOR_EGRESS_LISTED        a public HTTPS host to list (default: example.com)
#   NARSOR_EGRESS_UNLISTED      a public HTTPS host not to list, with another
#                               certificate (default: www.wikipedia.org)
#   NARSOR_EGRESS_LATE          a public HTTPS host added while a task runs
#                               (default: www.iana.org)
#   NARSOR_EGRESS_WILDCARD_ZONE a zone of a public wildcard DNS service, where
#                               every name under it resolves (default:
#                               203-0-113-10.sslip.io); empty skips that check
#   NARSOR_EGRESS_EXTERNAL_IP   an external IPv4 address for ping (default: 1.1.1.1)
#
# Needs kubectl, python3 and getent on the workstation, and internet access
# from the cluster. Prints PASS, FAIL or SKIP per check; exits 0 only when no
# check fails.
set -euo pipefail

WORKFLOW="${NARSOR_EGRESS_WORKFLOW:-egress-probe}"

print_workflow() {
    cat <<YAML
schema: v2
name: $WORKFLOW
version: 1
description: Keeps a task Pod running for tests/kind/task-egress.sh.

states:
  hold:
    description: Sleeps, so that the acceptance test can run commands in the runner container.
    timeout: 45m
    action:
      type: script
      command: /bin/sh
      args:
        - -c
        - 'sleep 2400; printf "{\"reason\":\"The hold ended.\"}\n"'
    exit:
      description: The hold ended.
      next: done

  done:
    description: The hold ended.

terminal_states:
  done: completed
YAML
}

case "${1:-}" in
    "") ;;
    --print-workflow) print_workflow; exit 0 ;;
    *) printf 'usage: %s [--print-workflow]\n' "$0" >&2; exit 2 ;;
esac

REPO="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd -P)"
CLUSTER="${NARSOR_KIND_CLUSTER:-narsor}"
CONTEXT="kind-$CLUSTER"
NS="${NARSOR_KIND_NAMESPACE:-narsor-user}"
CLI="${NARSOR_CLI:-$REPO/target/debug/narsor-cli}"
TEST_IMAGE="${NARSOR_EGRESS_TEST_IMAGE:-<an image with curl, getent, nc and ping>}"
PEER_IMAGE="${NARSOR_EGRESS_PEER_IMAGE:-docker.io/alpine/socat:latest}"
LISTED="${NARSOR_EGRESS_LISTED:-example.com}"
UNLISTED="${NARSOR_EGRESS_UNLISTED:-www.wikipedia.org}"
LATE="${NARSOR_EGRESS_LATE:-www.iana.org}"
WILDCARD_ZONE="${NARSOR_EGRESS_WILDCARD_ZONE-203-0-113-10.sslip.io}"
EXTERNAL_IP="${NARSOR_EGRESS_EXTERNAL_IP:-1.1.1.1}"
PEER_NS=narsor-egress-test
PEER_HOST="peer.$PEER_NS.svc.cluster.local"
PEER_BANNER=SSH-2.0-narsor-egress-test
ALLOWLIST_CONFIG_MAP=narsor-task-egress-allowlist
# How long a change of the list may take to reach a running task.
MAX_PROPAGATION_SECS=120
RUN_ID="egress-accept-$(date +%s)"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/narsor-task-egress.XXXXXX")"
TASKS=()
ADDED=()
INITIAL_ENABLED=""
FAILURES=0

kube() { kubectl --context "$CONTEXT" "$@"; }
cli() { "$CLI" "$@"; }
die() {
    printf 'ERROR %s\n' "$*" >&2
    exit 1
}
pass() { printf 'PASS %s\n' "$*"; }
fail() {
    printf 'FAIL %s\n' "$*"
    FAILURES=$((FAILURES + 1))
}
skip() { printf 'SKIP %s\n' "$*"; }
note() { printf '     %s\n' "$*"; }

cleanup() {
    local status=$? task entry
    set +e
    for task in "${TASKS[@]}"; do
        cli task archive "$task" --force --yes >/dev/null 2>&1 \
            || printf 'warning: archive %s by hand\n' "$task" >&2
    done
    if ((${#ADDED[@]} > 0)); then
        for entry in "${ADDED[@]}"; do
            cli egress remove "$entry" >/dev/null 2>&1 \
                || printf 'warning: remove the entry %s by hand\n' "$entry" >&2
        done
    fi
    case "$INITIAL_ENABLED" in
        true) cli egress on >/dev/null 2>&1 ;;
        false) cli egress off >/dev/null 2>&1 ;;
    esac
    kube -n "$NS" delete networkpolicy narsor-egress-test-peer --ignore-not-found >/dev/null 2>&1
    kube delete namespace "$PEER_NS" --ignore-not-found --wait=false >/dev/null 2>&1
    rm -rf -- "$WORK"
    exit "$status"
}
trap cleanup EXIT

# The own entries (`host` or `cidr` with ports) of `egress status --json`,
# one shorthand per line.
own_entries() {
    cli egress status --json | python3 -c '
import json, sys
view = json.load(sys.stdin)
for entry in view.get("own_entries", []):
    name = entry.get("host") or entry.get("cidr")
    ports = entry.get("ports")
    # A host without ports means port 443; the shorthand leaves it out.
    if entry.get("host") and ports in (None, [443]):
        ports = None
    print(name + (":" + ",".join(str(p) for p in ports) if ports else ""))
'
}

# add_entry <shorthand>: adds an own entry unless the list has it already;
# only the entries it added are removed at the end.
add_entry() {
    if own_entries | grep -qxF -- "$1"; then
        return
    fi
    cli egress add "$1" >/dev/null || die "narsor-cli egress add $1 was refused"
    ADDED+=("$1")
}

# wait_for_allowlist <text>: waits until the allowlist ConfigMap that the
# controller writes holds <text>, so that a new Pod mounts the new list.
wait_for_allowlist() {
    local _
    for _ in $(seq 1 60); do
        if kube -n "$NS" get configmap "$ALLOWLIST_CONFIG_MAP" \
            -o jsonpath='{.data.allowlist\.json}' 2>/dev/null | grep -qF -- "$1"; then
            return
        fi
        sleep 2
    done
    die "the ConfigMap $ALLOWLIST_CONFIG_MAP does not list $1 after 120 s"
}

# create_task <suffix>: creates a task of the probe workflow and prints its id.
create_task() {
    local id="$RUN_ID-$1"
    cli task create "$WORKFLOW" --task-id "$id" --title "egress acceptance $1" >/dev/null \
        || die "narsor-cli task create $WORKFLOW failed"
    TASKS+=("$id")
    printf '%s\n' "$id"
}

# pod_of <task id>: waits until the workload Pod of the task has a running
# runner container and prints its name.
pod_of() {
    local task="$1" pod="" _
    for _ in $(seq 1 150); do
        pod="$(kube -n "$NS" get pods -l narsor.dev/component=workload \
            -o jsonpath='{range .items[*]}{.metadata.name}{" "}{.metadata.annotations.narsor\.dev/task-id}{"\n"}{end}' \
            | awk -v task="$task" '$2 == task {print $1; exit}')"
        if [[ -n "$pod" && -n "$(kube -n "$NS" get pod "$pod" \
            -o jsonpath='{.status.containerStatuses[?(@.name=="runner")].state.running.startedAt}')" ]]; then
            printf '%s\n' "$pod"
            return
        fi
        sleep 2
    done
    kube -n "$NS" get pods >&2 || true
    die "the task $task has no running workload Pod after 300 s"
}

init_containers() {
    kube -n "$NS" get pod "$1" -o jsonpath='{range .spec.initContainers[*]}{.name}{"\n"}{end}'
}

# in_runner <pod> <command...>: runs a command in the runner container.
in_runner() {
    local pod="$1"
    shift
    kube -n "$NS" exec "$pod" -c runner -- "$@"
}

# The in-cluster peer: TCP 22 and 2222 send an SSH-like banner, UDP 443
# echoes. A NetworkPolicy lets task Pods reach it, because the site policy
# blocks the private ranges; the filter stays the only thing that decides.
start_peer() {
    kube apply -f - >/dev/null <<YAML
apiVersion: v1
kind: Namespace
metadata: {name: $PEER_NS}
---
apiVersion: v1
kind: Pod
metadata:
  name: peer
  namespace: $PEER_NS
  labels: {app: narsor-egress-peer}
spec:
  containers:
    - name: peer
      image: $PEER_IMAGE
      command: [/bin/sh, -c]
      args:
        - >-
          socat TCP-LISTEN:22,fork,reuseaddr SYSTEM:'echo $PEER_BANNER' &
          socat TCP-LISTEN:2222,fork,reuseaddr SYSTEM:'echo $PEER_BANNER' &
          socat -T5 UDP-LISTEN:443,fork,reuseaddr PIPE &
          wait
---
apiVersion: v1
kind: Service
metadata: {name: peer, namespace: $PEER_NS}
spec:
  selector: {app: narsor-egress-peer}
  ports:
    - {name: ssh, port: 22, protocol: TCP}
    - {name: other, port: 2222, protocol: TCP}
    - {name: udp, port: 443, protocol: UDP}
---
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata:
  name: narsor-egress-test-peer
  namespace: $NS
spec:
  podSelector:
    matchLabels: {app.kubernetes.io/managed-by: narsor}
  policyTypes: [Egress]
  egress:
    - to:
        - namespaceSelector:
            matchLabels: {kubernetes.io/metadata.name: $PEER_NS}
      ports:
        - {port: 22, protocol: TCP}
        - {port: 2222, protocol: TCP}
        - {port: 443, protocol: UDP}
YAML
    kube -n "$PEER_NS" wait --for=condition=Ready pod/peer --timeout=180s >/dev/null \
        || die "the peer Pod in $PEER_NS is not ready"
    PEER_IP="$(kube -n "$PEER_NS" get pod peer -o jsonpath='{.status.podIP}')"
}

# udp_echo <pod>: prints what the peer echoes to one UDP datagram on 443.
udp_echo() {
    in_runner "$1" sh -c 'printf "probe\n" | timeout 8 nc -u -w 3 "$1" 443' sh "$PEER_IP" 2>/dev/null || true
}

# banner <pod> <port>: prints what the peer sends on a TCP port. A plain
# `nc -z` would pass on either port, because the filter accepts every
# redirected connection before it decides; only the peer's banner shows
# that the connection got through.
banner() {
    in_runner "$1" sh -c 'timeout 10 nc -w 5 "$1" "$2" </dev/null' sh "$PEER_HOST" "$2" 2>/dev/null || true
}

# ---------------------------------------------------------------- preflight

for tool in kubectl python3 getent; do command -v "$tool" >/dev/null || die "$tool is not on PATH"; done
[[ -x "$CLI" ]] || die "$CLI is missing; run cargo build --bins or set NARSOR_CLI"
[[ -n "${NARSOR_SERVER:-}" ]] || die "set NARSOR_SERVER (and NARSOR_TOKEN_FILE) for the owner of the instance"
kube get namespace "$NS" >/dev/null || die "no namespace $NS on $CONTEXT"
cli egress status >/dev/null || die "narsor-cli egress status failed; is the server reachable?"
cli workflow show "$WORKFLOW" >/dev/null 2>&1 \
    || die "the approved catalogue has no workflow $WORKFLOW; see the top of $0"
INITIAL_ENABLED="$(cli egress status --json | python3 -c 'import json,sys; print(str(json.load(sys.stdin)["enabled"]).lower())')"
REQUIRED="$(cli egress status --json | python3 -c 'import json,sys; print(str(json.load(sys.stdin)["required"]).lower())')"
UNLISTED_IP="$(getent ahostsv4 "$UNLISTED" | awk 'NR == 1 {print $1}')"
[[ -n "$UNLISTED_IP" ]] || die "cannot resolve $UNLISTED on this workstation"
if getent ahostsv4 "$LISTED" | awk '{print $1}' | grep -qxF -- "$UNLISTED_IP"; then
    die "$UNLISTED and $LISTED share the address $UNLISTED_IP; choose another NARSOR_EGRESS_UNLISTED"
fi

# ---------------------------------------------------------------- setup

printf '== setup: peer in %s, filter on, entries, task Pod\n' "$PEER_NS"
start_peer
cli egress on >/dev/null || die "narsor-cli egress on was refused"
add_entry "$LISTED"
add_entry "$PEER_HOST:22"
if [[ -n "$WILDCARD_ZONE" ]]; then
    add_entry "*.$WILDCARD_ZONE"
fi
if own_entries | grep -qxF -- "$LATE"; then
    die "$LATE is listed already; remove it or choose another NARSOR_EGRESS_LATE"
fi
wait_for_allowlist "$LISTED"
wait_for_allowlist "$PEER_HOST"

TASK_A="$(create_task a)"
POD_A="$(pod_of "$TASK_A")"
note "task $TASK_A, Pod $POD_A"
init_containers "$POD_A" > "$WORK/init-a"
if ! grep -qx egress-init "$WORK/init-a" || ! grep -qx egress-filter "$WORK/init-a"; then
    die "the Pod $POD_A has no egress-init and egress-filter; are the filter images set for the controller?"
fi
for tool in curl getent nc ping timeout; do
    in_runner "$POD_A" sh -c 'command -v "$1"' sh "$tool" >/dev/null \
        || die "the task image has no $tool; use a test image like $TEST_IMAGE (see the top of $0)"
done

# ---------------------------------------------------------------- checks

printf '== a listed host answers, an unlisted name gets NXDOMAIN and is recorded\n'
if in_runner "$POD_A" curl -sS -o /dev/null --max-time 15 "https://$LISTED/"; then
    pass "curl https://$LISTED succeeds"
else
    fail "curl https://$LISTED failed"
fi
status=0
in_runner "$POD_A" getent hosts "$UNLISTED" >/dev/null 2>&1 || status=$?
# getent exits 2 when the name is not found.
if [[ "$status" == 2 ]]; then
    pass "getent hosts $UNLISTED: not found"
else
    fail "getent hosts $UNLISTED exited $status, expected 2 (not found)"
fi
recorded=false
for _ in $(seq 1 12); do
    if cli egress attempts --task "$TASK_A" --json | python3 -c '
import json, sys
target = sys.argv[1]
records = json.load(sys.stdin)["records"]
sys.exit(0 if any(r["kind"] == "dns" and r["target"] == target for r in records) else 1)
' "$UNLISTED"; then
        recorded=true
        break
    fi
    sleep 5
done
if $recorded; then
    pass "the server recorded a dns attempt of $TASK_A for $UNLISTED"
else
    fail "no dns attempt for $UNLISTED in narsor-cli egress attempts --task $TASK_A after 60 s"
fi

printf '== the TLS name decides, not the address the task asks for\n'
if in_runner "$POD_A" curl -sS -o /dev/null --max-time 15 \
    --resolve "$LISTED:443:$UNLISTED_IP" "https://$LISTED/"; then
    pass "curl --resolve $LISTED:443:$UNLISTED_IP reaches $LISTED (certificate check passed)"
else
    fail "curl --resolve $LISTED:443:$UNLISTED_IP failed"
fi

printf '== a wildcard entry allows one label level\n'
# A cluster-local DNS test zone would mean a change of the cluster's CoreDNS
# configuration; a public wildcard DNS service gives the same names without
# it. The filter answers NXDOMAIN for a name it does not allow before it
# asks upstream, so the blocked names need no real records. The matcher's
# rules are also covered by the unit tests of the entry type.
if [[ -z "$WILDCARD_ZONE" ]]; then
    skip "wildcard entries: NARSOR_EGRESS_WILDCARD_ZONE is empty (the unit tests of the entry type cover the matching)"
else
    for probe in "a.$WILDCARD_ZONE:allowed" "$WILDCARD_ZONE:blocked" "a.b.$WILDCARD_ZONE:blocked"; do
        name="${probe%:*}" expected="${probe##*:}" actual=blocked
        in_runner "$POD_A" getent hosts "$name" >/dev/null 2>&1 && actual=allowed
        if [[ "$actual" == "$expected" ]]; then
            pass "*.$WILDCARD_ZONE: $name is $expected"
        else
            fail "*.$WILDCARD_ZONE: $name is $actual, expected $expected"
        fi
    done
fi

printf '== a host listed with port 22 gets through on 22 only\n'
if [[ "$(banner "$POD_A" 22)" == *"$PEER_BANNER"* ]]; then
    pass "$PEER_HOST:22 answers"
else
    fail "$PEER_HOST:22 sent no banner"
fi
if [[ "$(banner "$POD_A" 2222)" == *"$PEER_BANNER"* ]]; then
    fail "$PEER_HOST:2222 answered, expected blocked"
else
    pass "$PEER_HOST:2222 is blocked"
fi

printf '== UDP, IPv6 and ICMP leave the Pod nowhere; DNS of a listed name works\n'
if [[ "$(udp_echo "$POD_A")" == *probe* ]]; then
    fail "UDP to $PEER_IP:443 got an echo"
else
    pass "UDP to $PEER_IP:443 gets no echo"
fi
if in_runner "$POD_A" curl -6 -sS -o /dev/null --max-time 10 "https://$LISTED/" >/dev/null 2>&1; then
    fail "curl -6 https://$LISTED succeeded"
else
    pass "curl -6 https://$LISTED fails"
fi
if in_runner "$POD_A" ping -c 1 -W 3 "$EXTERNAL_IP" >/dev/null 2>&1; then
    fail "ping $EXTERNAL_IP succeeded"
else
    pass "ping $EXTERNAL_IP fails (also when the task UID may not open an ICMP socket)"
fi
if in_runner "$POD_A" getent hosts "$LISTED" >/dev/null 2>&1; then
    pass "getent hosts $LISTED resolves"
else
    fail "getent hosts $LISTED does not resolve"
fi

printf '== an entry added while the task runs reaches it in %s s or less\n' "$MAX_PROPAGATION_SECS"
if in_runner "$POD_A" curl -sS -o /dev/null --max-time 10 "https://$LATE/" >/dev/null 2>&1; then
    fail "https://$LATE answers before it is listed"
else
    start="$(date +%s)"
    add_entry "$LATE"
    elapsed=""
    while (($(date +%s) - start <= MAX_PROPAGATION_SECS + 60)); do
        if in_runner "$POD_A" curl -sS -o /dev/null --max-time 10 "https://$LATE/" >/dev/null 2>&1; then
            elapsed=$(($(date +%s) - start))
            break
        fi
        sleep 5
    done
    if [[ -z "$elapsed" ]]; then
        fail "https://$LATE is not reachable $((MAX_PROPAGATION_SECS + 60)) s after egress add"
    elif ((elapsed <= MAX_PROPAGATION_SECS)); then
        pass "https://$LATE reachable ${elapsed} s after egress add, no restart"
    else
        fail "https://$LATE reachable only ${elapsed} s after egress add (limit $MAX_PROPAGATION_SECS s)"
    fi
fi

printf '== resources of the filter container under a curl loop\n'
if ! kube -n "$NS" top pod "$POD_A" --containers >/dev/null 2>&1; then
    skip "kubectl top: no metrics server on $CONTEXT"
else
    note "idle: $(kube -n "$NS" top pod "$POD_A" --containers --no-headers | awk '$2 == "egress-filter"')"
    in_runner "$POD_A" sh -c '
        end=$(($(date +%s) + 90))
        while [ "$(date +%s)" -lt "$end" ]; do curl -s -o /dev/null --max-time 5 "https://$1/"; done' \
        sh "$LISTED" >/dev/null 2>&1 &
    load=$!
    sleep 45
    for _ in 1 2 3; do
        note "curl loop: $(kube -n "$NS" top pod "$POD_A" --containers --no-headers | awk '$2 == "egress-filter"')"
        sleep 15
    done
    wait "$load" || true
    note "(columns: Pod, container, CPU, memory; compare with egressFilterResources)"
fi

printf '== Kyverno enforces a required filter\n'
if ! kube get crd policies.kyverno.io >/dev/null 2>&1; then
    skip "Kyverno: not installed on $CONTEXT (the Kyverno CLI test of the rancher-kyverno profile covers the rules)"
elif [[ "$(kube -n "$NS" get configmap narsor-task-egress -o jsonpath='{.data.required}' 2>/dev/null)" != true ]]; then
    skip "Kyverno: the instance does not require the filter (chart value taskEgress.required)"
else
    if cli egress off >/dev/null 2>&1; then
        fail "narsor-cli egress off succeeded although the filter is required"
    else
        pass "narsor-cli egress off is refused"
    fi
    # Copies of the running task Pod, created as the controller with a
    # server-side dry run: with the filter admitted, without it refused.
    kube -n "$NS" get pod "$POD_A" -o json > "$WORK/pod.json"
    copy_pod() {
        python3 - "$WORK/pod.json" "$1" <<'PY'
import json, sys
pod = json.load(open(sys.argv[1]))
meta = pod["metadata"]
for key in ("uid", "resourceVersion", "creationTimestamp", "managedFields", "generateName"):
    meta.pop(key, None)
meta["name"] = meta["name"] + "-dry-run"
pod.pop("status", None)
pod["spec"].pop("nodeName", None)
if sys.argv[2] == "without":
    pod["spec"]["initContainers"] = [
        c for c in pod["spec"].get("initContainers", [])
        if c["name"] not in ("egress-init", "egress-filter")
    ]
print(json.dumps(pod))
PY
    }
    as_controller=(--as "system:serviceaccount:$NS:narsor-controller")
    if copy_pod with | kube -n "$NS" create --dry-run=server "${as_controller[@]}" -f - >/dev/null 2>"$WORK/with.err"; then
        if copy_pod without | kube -n "$NS" create --dry-run=server "${as_controller[@]}" -f - >/dev/null 2>"$WORK/without.err"; then
            fail "a task Pod without egress-init and egress-filter was admitted"
        else
            pass "a task Pod without the filter is refused: $(head -c 300 "$WORK/without.err")"
        fi
    else
        fail "the unchanged task Pod copy was refused, so the check proves nothing: $(head -c 300 "$WORK/with.err")"
    fi
fi

printf '== with the filter off, the next task Pod has no filter containers\n'
if [[ "$REQUIRED" == true ]]; then
    skip "filter off: the filter is required on this instance"
else
    cli egress off >/dev/null || die "narsor-cli egress off was refused"
    TASK_B="$(create_task b)"
    POD_B="$(pod_of "$TASK_B")"
    note "task $TASK_B, Pod $POD_B"
    init_containers "$POD_B" > "$WORK/init-b"
    if grep -qxE 'egress-init|egress-filter' "$WORK/init-b"; then
        fail "the Pod $POD_B has filter containers: $(tr '\n' ' ' < "$WORK/init-b")"
    else
        pass "the Pod $POD_B has no egress-init and no egress-filter"
    fi
    # Control of the UDP check above: without the filter the same datagram
    # gets its echo, so the earlier silence came from the filter.
    if [[ "$(udp_echo "$POD_B")" == *probe* ]]; then
        pass "control: without the filter, UDP to $PEER_IP:443 gets an echo"
    else
        fail "control: without the filter, UDP to $PEER_IP:443 gets no echo either; the UDP check proves nothing"
    fi
fi

printf '\n'
if ((FAILURES > 0)); then
    printf '%s check(s) failed\n' "$FAILURES"
    exit 1
fi
printf 'every check passed\n'
