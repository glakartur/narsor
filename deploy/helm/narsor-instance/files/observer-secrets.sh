# Prepares the secrets of the automations at every start of the server Pod.
# Run with `sh -e`.
#
# They come from a Secret whose keys are the secret names. The worker refuses
# a secrets directory that others can open, and a Secret volume is open to
# all, so the files are copied into a 0700 directory.
seed_secrets=${NARSOR_SEED_SECRETS:-/seed-secrets}
secrets=${NARSOR_SECRETS_DIR:-/run/narsor/observer-secrets}

mkdir -p -m 0700 "$secrets"
chmod 0700 "$secrets"
for file in "$seed_secrets"/*; do
  [ -f "$file" ] || continue
  install -m 0600 "$file" "$secrets/$(basename "$file")"
done
