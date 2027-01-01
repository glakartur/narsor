# Example site profiles

A site profile is what an operator owns about one cluster: the
`admin.yaml` that `narsor-admin` reads and a `manifests/` directory that
`narsor-admin` applies to every instance namespace with
`kubectl apply -n <namespace>`. Together they deliver the
[cluster contract](../../docs/operations/cluster-contract.md) on that
cluster.

These directories are examples. Copy one, replace its example values and
keep the copy with your other operator configuration. Do not install them
as they are.

| Profile | Cluster | Namespace | Admission | Quota |
| --- | --- | --- | --- | --- |
| [`vanilla/`](vanilla/) | plain Kubernetes 1.30+ | `narsor-admin` creates it | ValidatingAdmissionPolicies the cluster administrator installs from the cluster contract; bound through the namespace label `narsor.dev/policy: enforce` | ResourceQuota and LimitRange in `manifests/` |
| [`rancher-kyverno/`](rancher-kyverno/) | Rancher project with Kyverno | the Rancher project owns it (`mode: existing`) | a namespaced Kyverno `Policy` in `manifests/` | Rancher project quotas; no quota objects. Its CPU limits also fit a quota without a LimitRange |

## `admin.yaml` keys of a site profile

Next to the keys described in
[`narsor-admin` reference](../../docs/operations/narsor-admin.md#adminyaml),
a profile sets:

| Key | Meaning |
| --- | --- |
| `namespace.mode` | `create`: `narsor-admin` creates the instance namespace and writes `namespace.labels` and `namespace.annotations` on it. `existing`: the namespace must exist; `narsor-admin` never creates or changes it. |
| `namespace.labels`, `namespace.annotations` | the metadata of a namespace `narsor-admin` creates |
| `task_storage_class` | the StorageClass of task storage; it must have `reclaimPolicy: Delete` |
| `manifests` | the directory applied to every instance namespace; a relative path is relative to `admin.yaml` |
| `allow_probe_pod` | `true` permits `doctor` and `instance add` to check the contract from a short-lived Pod when the cluster refuses to impersonate the controller. `rancher-kyverno` sets it |

## Placeholders in `manifests/`

| Profile | File | Placeholder | Replace with |
| --- | --- | --- | --- |
| `rancher-kyverno` | `manifests/kyverno-policy.yaml`, rule `task-storage-uses-the-task-class` | `CHANGE-ME` | the `task_storage_class` of `admin.yaml` |
| `rancher-kyverno` | `manifests/kyverno-policy.yaml`, rule `site-objects-change-only-by-platform-administrators` | `CHANGE-ME` (a user and a group) | the users and groups of the platform administrators, including whoever runs `narsor-admin`. Only they may create, change or delete `narsor-site-task-egress`, `narsor-cluster-contract` and `narsor-task-egress` |

## Rules for `manifests/`

- Only namespaced objects. A cluster-scoped object (a StorageClass, a
  ClusterRole, an admission policy) belongs to the cluster administrator,
  not to an instance.
- No `metadata.namespace`: `narsor-admin` applies the directory to each
  instance namespace.

Run `narsor-admin doctor` after a change: it reports which contract
outcomes the cluster delivers.

`rancher-kyverno/tests/` is a Kyverno CLI test of that profile's policy,
not a manifest. Run it after you change the policy:
`kyverno test deploy/site-profiles/rancher-kyverno/tests`.
