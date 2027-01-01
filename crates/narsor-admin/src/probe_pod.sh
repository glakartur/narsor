# The program of doctor's probe Pod (probe_pod.rs): asks the API server, as
# the controller's service account, whether it would carry out six requests.
#
# SAFETY: the service account can really create Pods and delete the state
# PVC. Every URL therefore ends with dryRun=All, and the DELETE has no body:
# the API server ignores the options in the URL of a DELETE with a body.
#
# Prints one line per request: narsor-probe <name> <HTTP status> <answer>.
# The answer is in hex, and empty for an accepted request. 000 is the status
# when the API server cannot be reached.
set -u
newline='
'
host=$KUBERNETES_SERVICE_HOST
case $host in *:*) host="[$host]" ;; esac
namespace="https://$host:$KUBERNETES_SERVICE_PORT/api/v1/namespaces/$PROBE_NAMESPACE"
create_pod="$namespace/pods?dryRun=All"
delete_state_pvc="$namespace/persistentvolumeclaims/$PROBE_STATE_PVC?dryRun=All"
token=$(cat "$PROBE_ACCOUNT_DIR/token") || exit 1
# The network rules of a new Pod can take some seconds.
give_up=$(($(date +%s) + 60))

# ask <name> <curl arguments>: the token goes to curl on stdin.
ask() {
    name=$1
    shift
    while :; do
        if answer=$(printf 'header = "Authorization: Bearer %s"\n' "$token" |
            curl -q --config - --silent --show-error --noproxy '*' \
                --connect-timeout 5 --max-time 35 --cacert "$PROBE_ACCOUNT_DIR/ca.crt" \
                --write-out '\n%{http_code}' "$@" 2>&1); then
            status=${answer##*"$newline"}
            answer=${answer%"$newline"*}
            break
        fi
        status=000
        [ "$(date +%s)" -lt "$give_up" ] || break
        sleep 2
    done
    case $status in 2*) answer= ;; esac
    printf 'narsor-probe %s %s %s\n' "$name" "$status" \
        "$(printf '%s' "$answer" | od -An -v -tx1 | tr -d ' \n')"
    [ "$status" != 000 ] || exit 1
}

json='Content-Type: application/json'
ask control --request POST --header "$json" --data-raw "$PROBE_CONTROL" "$create_pod"
ask privileged --request POST --header "$json" --data-raw "$PROBE_PRIVILEGED" "$create_pod"
ask host-path --request POST --header "$json" --data-raw "$PROBE_HOST_PATH" "$create_pod"
ask net-admin --request POST --header "$json" --data-raw "$PROBE_NET_ADMIN" "$create_pod"
ask without-filter --request POST --header "$json" --data-raw "$PROBE_WITHOUT_FILTER" "$create_pod"
ask state-pvc --request DELETE "$delete_state_pvc"
