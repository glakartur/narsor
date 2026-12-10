# Quick start: Narsor on a Rancher project

This guide takes a Narsor administrator who received a **Rancher project**
on a Kubernetes cluster to a first working user instance. Every step is a
command or a click. The background is in
[Administering Narsor on Kubernetes](administration.md),
[The gateway and sleeping instances](gateway.md) and
[OIDC login](oidc-login.md).

The examples use these placeholder values. Replace them with yours:

| Placeholder | Meaning |
| --- | --- |
| `c-xxxxx:p-yyyyy` | the ID of your Rancher project (cluster ID : project ID) |
| `narsor.example.com` | a domain only for Narsor; every user gets `<user>.narsor.example.com` |
| `rancher.example.com` | the address of Rancher |
| `registry.example.com/narsor` | your registry, when you build the images yourself |
| `10.42.0.0/16` | the Pod network of the cluster |
| `alice`, `u-abcde` | the Narsor user name and the Rancher user ID of the first user |

## 0. Prepare your machine

You need `kubectl`, `helm` 3.8 or newer, `jq` and the `narsor-admin` binary.

When a Narsor release with Kubernetes images exists, use its tag (for
example `v1.4.0`) as `--images` and skip the build. Until then, build and
push the images from a checkout of this repository:

```bash
bash dist/package-linux.sh
dist/images/build.sh dist/release registry.example.com/narsor 0.1.0 --push \
  | dist/images/images-json.sh 0.1.0 > ~/narsor/images.json
cargo build --release -p narsor-admin      # the binary is target/release/narsor-admin
```

Get the kubeconfig: in Rancher, open the cluster, click **Download
KubeConfig** and save the file as `~/.kube/config`.

## 1. Look at the cluster

```bash
# The "Server Version" must be 1.30 or newer.
kubectl version

# The Pod network (for trustedProxies). All podCIDRs are in one range,
# for example 10.42.x.0/24 -> 10.42.0.0/16.
kubectl get nodes -o jsonpath='{range .items[*]}{.spec.podCIDR}{"\n"}{end}'

# The project ID, from any namespace that is already in your project.
# The result is c-xxxxx:p-yyyyy.
kubectl get ns <a-namespace-of-your-project> \
  -o jsonpath='{.metadata.annotations.field\.cattle\.io/projectId}'

# Can you create namespaces?
kubectl create ns narsor-system --dry-run=server -o name
```

When the last command returns `Forbidden`, ask the Rancher administrators
for the role **Project Owner** in your project. That role can create and
delete namespaces in the project.

### Do NetworkPolicies work?

This test takes about a minute:

```bash
kubectl create ns np-test --dry-run=client -o yaml \
  | kubectl annotate -f - --local -o yaml field.cattle.io/projectId=c-xxxxx:p-yyyyy \
  | kubectl apply -f -
kubectl -n np-test run web --image=nginx --port=80 --labels=app=web
kubectl -n np-test expose pod web --port=80
kubectl -n np-test apply -f - <<'EOF'
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: deny-all}
spec: {podSelector: {}, policyTypes: [Ingress]}
EOF
kubectl -n np-test run probe --rm -it --image=busybox --restart=Never -- wget -T 3 -qO- web
kubectl delete ns np-test
```

- `wget` stops with a timeout: NetworkPolicies work. Set
  `network_policies_enforced: true` in step 5.
- `wget` prints the page: the network plugin does not enforce
  NetworkPolicies. Ask the cluster administrators for a network plugin that
  does, and leave `network_policies_enforced: false` until then.

## 2. Ask the cluster administrators (one message)

Narsor needs two things that a Project Owner cannot do:

1. Install the platform chart once, from this repository:
   ```bash
   helm install narsor-platform deploy/helm/narsor-platform --set storageClass.name=narsor-delete
   ```
   It installs the shared admission policies and a StorageClass. See
   [The platform](remote-backends.md#53-the-platform-cluster-administrator-once).
2. A wildcard DNS record `*.narsor.example.com` to the address of the
   cluster's ingress, and a wildcard certificate for it as the TLS Secret
   `narsor-wildcard-tls` in the namespace `narsor-system`. Use a domain only
   for Narsor (see [gateway.md](gateway.md)).

## 3. Register the OIDC client

Register one public client for the whole platform as
[OIDC login](oidc-login.md) describes. For Microsoft Entra ID:

1. In the app registration, add the platform **Mobile and desktop
   applications**.
2. In the manifest, set `requestedAccessTokenVersion: 2`.
3. In the manifest, add the redirect URI `http://127.0.0.1/callback` (the
   portal does not accept it).
4. The audience is the application (client) ID.

Write down the issuer, the audience and the client ID.

## 4. Install the gateway

```bash
kubectl create ns narsor-system --dry-run=client -o yaml \
  | kubectl annotate -f - --local -o yaml field.cattle.io/projectId=c-xxxxx:p-yyyyy \
  | kubectl apply -f -

helm upgrade --install narsor-gateway deploy/helm/narsor-gateway -n narsor-system \
  --set image=$(jq -r .images.gateway ~/narsor/images.json) \
  --set oidc.issuer=<issuer> --set oidc.audience=<audience> \
  --set 'trustedProxies={10.42.0.0/16}' \
  --set routing.baseDomain=narsor.example.com \
  --set ingress.enabled=true --set ingress.className=nginx \
  --set ingress.tls.secretName=narsor-wildcard-tls
```

`nginx` is the ingress class of RKE2 and of most Rancher clusters;
`kubectl get ingressclass` shows yours.

## 5. Write `~/.config/narsor/admin.yaml`

```yaml
chart: /path/to/narsor/deploy/helm/narsor-instance
instance_url: https://{user}.narsor.example.com
oidc:
  issuer: <issuer>
  audience: <audience>
  client_id: <client ID>
  client_scopes: [openid, offline_access]
  client_redirect_uri: http://127.0.0.1/callback
images: /home/<you>/narsor/images.json      # or a release tag, for example v1.4.0
network_policies_enforced: true             # only when the test in step 1 passed
gateway:
  chart: /path/to/narsor/deploy/helm/narsor-gateway
values:
  namespaceAnnotations:
    field.cattle.io/projectId: "c-xxxxx:p-yyyyy"
  server:
    trustedProxies: [10.42.0.0/16]
```

The annotation puts every new user namespace into your project.

## 6. Add a user

Find the user's Rancher ID: **Users & Authentication → Users**, column
**ID** (for example `u-abcde`). Then:

```bash
narsor-admin instance add alice --subject User:u-abcde
```

The command prints the URL, the claim code and the commands for the user.
Send them to the user.

## 7. Give the user `kubectl` access to their namespace

The user is not a member of your project, so the Rancher UI does not show
them the cluster. The user makes a kubeconfig:

1. In Rancher: **Account & API Keys → Create API Key**, with no scope. Keep
   the token.
2. Create the kubeconfig:
   ```bash
   kubectl config set-cluster narsor --server=https://rancher.example.com/k8s/clusters/c-xxxxx
   kubectl config set-credentials alice --token=<token>
   kubectl config set-context narsor --cluster=narsor --user=alice --namespace=narsor-u-alice
   kubectl config use-context narsor
   kubectl get pods        # shows narsor-server and narsor-controller
   ```

Rancher's proxy sends the requests as `u-abcde`, and the RoleBinding that
`narsor-admin` made gives that user the role `admin` in `narsor-u-alice`.
When `kubectl get pods` returns `Forbidden`, Rancher refuses users who are
not members of the cluster: add the user to your project as **Read-only**.
They can then see the project, but they have the role `admin` only in their
own namespace.

## 8. The user starts work

```bash
export NARSOR_SERVER=https://alice.narsor.example.com
narsor-cli auth login
narsor-cli auth claim <the claim code from step 6>
narsor
```

The instance sleeps when it has nothing to do and wakes when a frontend
connects or a timer is due (see [gateway.md](gateway.md)).

## 9. Upgrade

```bash
narsor-admin upgrade --all --images <a new images.json or a release tag>
```

A sleeping instance gets the new version at its next wake.
