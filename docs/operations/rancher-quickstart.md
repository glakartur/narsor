# Quick start: Narsor on a Rancher project

This guide takes a Narsor administrator who received a **Rancher project**
on a Kubernetes cluster to a first working user instance. You need only
the rights of a Project Owner: the Rancher project owns the namespaces,
the cluster's Kyverno enforces the admission rules, and Rancher sets the
quotas. The guide uses the
[`rancher-kyverno` site profile](../../deploy/site-profiles/rancher-kyverno/admin.yaml).
Every step is a command or a click. The background is in
[Administering Narsor on Kubernetes](administration.md),
[Cluster contract](cluster-contract.md),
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
| `ceph04-rbd` | the task StorageClass you choose in step 1 |
| `you@example.com`, `PROJ` | the values of the namespace annotations the cluster requires |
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

# The task StorageClass: choose a ceph04-* class whose RECLAIMPOLICY is
# Delete. Archiving a task deletes its volume; Delete makes the data go too.
kubectl get storageclass
```

The platform's Kyverno refuses a Namespace without the annotations
`contact`, `project-jira` and `ABS-product`. Every namespace in this guide
carries them.

### Do NetworkPolicies work?

`narsor-admin doctor` checks that a NetworkPolicy limits task egress, but
it cannot see whether the network plugin enforces it. This test takes
about a minute:

```bash
kubectl apply -f - <<'YAML'
apiVersion: v1
kind: Namespace
metadata:
  name: np-test
  annotations:
    field.cattle.io/projectId: c-xxxxx:p-yyyyy
    contact: you@example.com
    project-jira: PROJ
    ABS-product: narsor
YAML
kubectl -n np-test run web --image=nginx --port=80 --labels=app=web
kubectl -n np-test expose pod web --port=80
kubectl -n np-test apply -f - <<'YAML'
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: deny-all}
spec: {podSelector: {}, policyTypes: [Ingress]}
YAML
kubectl -n np-test run probe --rm -it --image=busybox --restart=Never -- wget -T 3 -qO- web
kubectl delete ns np-test
```

- `wget` stops with a timeout: NetworkPolicies work.
- `wget` prints the page: the network plugin does not enforce
  NetworkPolicies, and task egress is not limited even when `doctor`
  reports `task-egress-limited` as delivered. Ask the cluster
  administrators for a network plugin that enforces them.

## 2. Ask the cluster administrators (one message)

A Project Owner cannot do these things:

1. A wildcard DNS record `*.narsor.example.com` to the address of the
   cluster's ingress, and a wildcard certificate for it as the TLS Secret
   `narsor-wildcard-tls` in the namespace `narsor-system`. Use a domain only
   for Narsor (see [gateway.md](gateway.md)).
2. The right to create Kyverno policies in your namespaces, when you do
   not have it. Check it in any namespace of your project:
   ```bash
   kubectl auth can-i create policies.kyverno.io -n <a-namespace-of-your-project>
   ```
3. Optional: a larger namespace quota (see
   [Fit the tasks into the quota](#fit-the-tasks-into-the-quota)).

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

Create the system namespace in your project, then install the gateway:

```bash
kubectl apply -f - <<'YAML'
apiVersion: v1
kind: Namespace
metadata:
  name: narsor-system
  annotations:
    field.cattle.io/projectId: c-xxxxx:p-yyyyy
    contact: you@example.com
    project-jira: PROJ
    ABS-product: narsor
YAML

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

## 5. Make your site profile

Copy the example profile to the default configuration directory:

```bash
mkdir -p ~/.config/narsor
cp -r deploy/site-profiles/rancher-kyverno/. ~/.config/narsor/
```

`~/.config/narsor/` now holds `admin.yaml` and `manifests/`. Edit them:

1. In `admin.yaml`, set your values:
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
   namespace:
     mode: existing
     annotations:                              # a record of what each namespace carries
       contact: you@example.com
       project-jira: PROJ
       ABS-product: narsor
   task_storage_class: ceph04-rbd
   manifests: manifests
   gateway:
     chart: /path/to/narsor/deploy/helm/narsor-gateway
   values:
     server:
       trustedProxies: [10.42.0.0/16]
     backend:
       maxConcurrentTasks: 1
       defaultResources: {cpuMillicores: 500, memoryMib: 512}
       maxResources: {cpuMillicores: 1000, memoryMib: 512}
   ```
   With `mode: existing`, `narsor-admin` never creates, changes or deletes
   a namespace, and it does not write the annotations.
2. In `manifests/kyverno-policy.yaml`, replace `ceph04-CHANGE-ME` with your
   task StorageClass (`ceph04-rbd`).
3. In `manifests/task-egress.yaml`, replace the placeholder CIDR
   `192.0.2.10/32` with your Git hosts, or delete that rule.

`narsor-admin` applies `manifests/` to each instance namespace: the
Kyverno `Policy` keeps task Pods from host access and the controller from
deleting its own state, and the NetworkPolicy limits task egress.

### Fit the tasks into the quota

Rancher gives each namespace of the project a default quota of 2 CPU and
2048Mi of memory. The server, the controller and the largest task must fit
into it together, so the profile limits a task to 1 CPU and 512Mi and runs
one task at a time.

A task may need more. Then ask the cluster administrators to raise the
namespace quota, and raise `backend.maxResources` after they do; or lower
the task resources further. `narsor-admin doctor` reports the outcome
`quota-fits-task` and names the quota that is too small.

## 6. Create the user's namespace

The Rancher project owns the namespaces, so create each instance namespace
in it first. The default name is `narsor-u-<user>`:

```bash
kubectl apply -f - <<'YAML'
apiVersion: v1
kind: Namespace
metadata:
  name: narsor-u-alice
  annotations:
    field.cattle.io/projectId: c-xxxxx:p-yyyyy
    contact: you@example.com
    project-jira: PROJ
    ABS-product: narsor
YAML
```

You can also create it in Rancher: **Projects/Namespaces → Create
Namespace** in your project, with the same annotations. To use another
name, pass it to `instance add` with `--namespace`.

## 7. Add a user

Find the user's Rancher ID: **Users & Authentication → Users**, column
**ID** (for example `u-abcde`). Then run:

```bash
narsor-admin instance add alice --subject User:u-abcde
```

`add` checks the configuration and the StorageClass, installs the
instance with the server and the controller at 0 replicas, checks the rest
of the [cluster contract](cluster-contract.md) and prints a report:

```console
Cluster contract of narsor-u-alice:
  task-storage-deletes   function   delivered
  quota-fits-task        function   delivered
  no-privileged-pods     hardening  delivered
  no-host-path           hardening  delivered
  controller-protected   hardening  delivered
  task-egress-limited    hardening  delivered
Instance narsor-u-alice is ready.
```

When every outcome is delivered, `add` starts the instance and prints the
URL, the claim code and the commands for the user. Send them to the user.

When an outcome is not delivered or unverified, `add` stops with the
instance at 0 replicas and names the outcomes:

- `task-storage-deletes` or `quota-fits-task`: Narsor needs these to work.
  Fix the StorageClass or the quota (see
  [Fit the tasks into the quota](#fit-the-tasks-into-the-quota)), then run
  the same command again.
- A hardening outcome: fix the cluster or the profile and run the same
  command again, or accept the outcome:
  ```bash
  narsor-admin instance add alice --subject User:u-abcde --accept task-egress-limited
  ```
  The registry records the acceptance; `doctor` and `instance list` show
  it.

To check an instance later, for example after a change of the cluster's
policies, run:

```bash
narsor-admin doctor alice
```

## 8. Give the user `kubectl` access to their namespace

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
the chart made gives that user the role `admin` in `narsor-u-alice`.
When `kubectl get pods` returns `Forbidden`, Rancher refuses users who are
not members of the cluster: add the user to your project as **Read-only**.
They can then see the project, but they have the role `admin` only in their
own namespace.

## 9. The user starts work

```bash
export NARSOR_SERVER=https://alice.narsor.example.com
narsor-cli auth login
narsor-cli auth claim <the claim code from step 7>
narsor
```

The instance sleeps when it has nothing to do and wakes when a frontend
connects or a timer is due (see [gateway.md](gateway.md)).

## 10. Upgrade

```bash
narsor-admin upgrade --all --images <a new images.json or a release tag>
```

A sleeping instance gets the new version at its next wake.

## 11. Remove a user

```bash
narsor-admin instance remove alice
```

In a project namespace, `remove` deletes the release, Narsor's task
objects and PVCs and the Secrets `narsor-admin` made, but never the
namespace. Delete the namespace in Rancher when you no longer need it.
