# Copies the catalogue from the ConfigMap narsor-catalog into the server's
# catalogue directory, at every start of the server Pod. Run with `sh -e`.
#
# A ConfigMap key cannot hold '/', so the key names the target file:
#   profile-<id>.yaml           -> profiles/<id>.yaml
#   workflow-<name>.yaml        -> workflows/<name>.yaml
#   automation-<name>--<file>   -> automations/<name>/<file> (split at the last --)
#   queue-<name>.yaml           -> queues/<name>.yaml
#   runtime.yaml                -> runtime/runtime.yaml
#   catalog-sets.yaml           -> catalog-sets.yaml (an "other key": the
#                                  registration of the catalog sets)
#   any other key               -> the same name at the catalogue root
#   backend-*                   -> ignored (no catalogue backends)
# automations/ and queues/ are emptied first, so one removed from the
# ConfigMap is gone. repositories/ (written by the server) is never touched.
# sets/ (the copies of the catalog sets, written by the server) is never
# touched either, so the copies survive a restart of the Pod.
#
# The observer secrets come from a Secret whose keys are the secret names.
# The worker refuses a secrets directory that others can open, and a Secret
# volume is open to all, so the files are copied into a 0700 directory.
seed=${NARSOR_SEED:-/seed}
data=${NARSOR_ROOT:-/var/lib/narsor}
seed_secrets=${NARSOR_SEED_SECRETS:-/seed-secrets}
secrets=${NARSOR_SECRETS_DIR:-/run/narsor/observer-secrets}
root=$data/catalog

rm -rf "$root/automations" "$root/queues"
mkdir -p "$root/profiles" "$root/workflows" \
  "$root/automations" "$root/queues" "$root/runtime" \
  "$data/state" "$data/work"
for file in "$seed"/*; do
  [ -f "$file" ] || continue
  name=$(basename "$file")
  case "$name" in
    backend-*)  ;;
    profile-*)  cp "$file" "$root/profiles/${name#profile-}" ;;
    workflow-*) cp "$file" "$root/workflows/${name#workflow-}" ;;
    automation-*--*)
      rest=${name#automation-}
      mkdir -p "$root/automations/${rest%--*}"
      cp "$file" "$root/automations/${rest%--*}/${rest##*--}" ;;
    queue-*)    cp "$file" "$root/queues/${name#queue-}" ;;
    runtime.yaml) cp "$file" "$root/runtime/runtime.yaml" ;;
    *)          cp "$file" "$root/$name" ;;
  esac
done

mkdir -p -m 0700 "$secrets"
chmod 0700 "$secrets"
for file in "$seed_secrets"/*; do
  [ -f "$file" ] || continue
  install -m 0600 "$file" "$secrets/$(basename "$file")"
done
