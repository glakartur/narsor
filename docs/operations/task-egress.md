# The task egress filter

The egress filter limits which hosts a task on Kubernetes can reach. It
runs in every task Pod. This page is the model and the reference for the
platform administrator. The user page is
[Task egress](../user/kubernetes.md#task-egress).

The filter works on Kubernetes only. A local controller (processes or
Docker) does not run it; the clients say so.

## How it works

Every task Pod (the workload and the reader) has two extra containers.

| Container | Kind | What it does |
| --- | --- | --- |
| `egress-init` | init container | The only container with `NET_ADMIN`. Runs as root, sets the nftables rules that send the task's traffic to the filter, then ends. |
| `egress-filter` | sidecar | Runs as UID 65532. Answers DNS, checks TLS and HTTP traffic and drops the rest. Reports blocked attempts to the server. |

```mermaid
flowchart LR
    task["task container"] -- "DNS" --> dns["egress-filter<br/>resolver"]
    task -- "TCP" --> tcp["egress-filter<br/>transparent input"]
    dns --> pol["allowlist<br/>policy"]
    tcp --> pol
    pol -- "listed" --> net(("network"))
    pol -. "blocked" .-> rep["report to<br/>the server"]
    init["egress-init<br/>(NET_ADMIN, ends)"] -. "nftables rules" .-> task
    class task,dns,tcp,pol,init narsor
    class rep focal
    class net ext
    classDef narsor fill:#c7d2fe,stroke:#3730a3,color:#111827
    classDef focal fill:#fde68a,stroke:#ea580c,color:#111827
    classDef ext fill:#e5e7eb,stroke:#6b7280,color:#111827
```

| Traffic of the task | Rule |
| --- | --- |
| DNS | The filter resolves listed names. Any other name gets `NXDOMAIN`. |
| TLS | The filter reads the server name (SNI). It lets the connection pass only when the name is listed, and it connects to the address that it resolved itself, not to the address the task chose. A TLS hello without a readable server name, or one that is not whole within 5 seconds and 16 KiB, passes only to a listed CIDR. |
| HTTP | The same check on the `Host` header of the first request of the connection. A request head with two `Host` headers, an absolute or `CONNECT` target, or one that is not whole within 5 seconds and 16 KiB, passes only to a listed CIDR. The filter sends an allowed head with `Connection: close`. |
| Other TCP | Passes only to an address of a resolved listed host on a listed port, or to a listed CIDR on a listed port. |
| UDP (including QUIC) and IPv6 | Dropped. |

When the task sends nothing for 500 ms (the server speaks first), the
filter checks the task's first bytes when they come, by the same rules.
The connection then stays on the address that the task chose, which the
"Other TCP" rule already allowed. A
connection that passes no bytes for 10 minutes is closed. The filter of a
Pod handles at most 512 TCP connections at once and closes each further
one.

The automation worker Pod has no filter. The filter does not decrypt TLS.

## The allowlist

One allowlist serves all task Pods of an instance. An entry is a host or a
CIDR.

| Entry | Example | Allows |
| --- | --- | --- |
| Host | `pypi.org` | port 443 |
| Host with ports | `git.example.org:22,2222` | the listed ports only |
| Wildcard host | `*.registry.example.org` | exactly one label level: `npm.registry.example.org`, not `registry.example.org` and not `a.b.registry.example.org` |
| CIDR with ports | `10.0.0.0/8:5432` | IPv4 addresses of the network on the listed ports. A CIDR needs ports. |

The server refuses two entries that open too much:

| Refused entry | Example | Message |
| --- | --- | --- |
| A CIDR wider than `/8` | `10.0.0.0/7`, `0.0.0.0/0` | `cidr '<cidr>' is wider than /8: list narrower networks` |
| A wildcard over a top-level domain | `*.com` | `host '<host>' puts the wildcard over a top-level domain: name at least two labels after '*.'` |

An entry lists at most 16 ports. A host is written in lower case; an IDN
is stored as punycode.

The effective list is the union of two sources:

| Source | Who changes it | When it is effective |
| --- | --- | --- |
| Own entries | The user, with `narsor-cli egress`, the TUI or the web interface ([user page](../user/kubernetes.md#task-egress)). Stored on the server. | At once for new Pods; running tasks take it within 2 minutes. |
| Catalog set entries | The set owner, in the optional `egress` key of the [set file](../user/catalogue.md#the-set-file). | With the [approval of the catalogue](../user/catalogue.md). Read-only for the user; shown with the set prefix. |

The controller keeps the ConfigMap `narsor-task-egress-allowlist` equal to
the effective list. The `egress-filter` container mounts it. The task
container does not mount it and has no copy of the list. The kubelet
refreshes the mounted ConfigMap and the filter polls the file, so running
tasks take a change within 2 minutes. Do not count on a shorter time.

There is no site default list and no deny list. Only the login of the
user changes the settings. A task, worker, observer or controller
credential cannot.

## On, off and required

| State | Set by | Effect |
| --- | --- | --- |
| On (default) | The user | New task Pods get `egress-init` and `egress-filter`. |
| Off | The user | New task Pods get neither. Running Pods keep their state. |
| Required | The platform administrator | The server refuses to turn the filter off (`egress off` fails), and the Kyverno policy rejects a task Pod without the filter. |

The filter is on by default, also in an instance that was updated from an
older version. Its list is empty then: **tasks cannot reach external hosts
until the user adds entries**. Say so in the release notes to your users.

Make the filter required in the chart values of the instance (see
[The instance chart](instance-chart.md#values)):

```yaml
taskEgress:
  required: true
```

The chart passes the value to the server (`server.task_egress.required`)
and to the ConfigMap `narsor-task-egress`, which the admission policy
reads.

## Blocked attempts

The filter reports every blocked attempt with a credential that can only
add attempts for its own task.

| Property | Value |
| --- | --- |
| A record | One task, one target (host or IP), one port, one check (`dns`, `tls`, `http` or `tcp`) |
| Repeats | Merged into the record: the count rises and the last time moves |
| Retention | 7 days after the last attempt |
| Limits | 200 records for one task, 5000 for the instance; the oldest go first |
| Where | `narsor-cli egress attempts`, the egress view of the TUI and the web interface, and the task view |

The server fixes the retention and the limits. No setting changes them.

## Resources

Each of the two filter containers has the size in
`egress_filter_resources` of `backend.yaml` (chart value
`backend.egressFilterResources`):

| | requests | limits |
| --- | --- | --- |
| Default | 50m CPU, 64Mi | 200m CPU, 128Mi |

The sidecar adds its size to the demand of the Pod. `egress-init` ends
before the other containers start. The check `quota-fits-task` counts the
sidecar with the largest task.

The UID 65532 is the UID of the filter. Do not set `run_as_user: 65532` for
tasks: `backend.yaml` is refused then, because the rules exempt that UID.

## Images

The release holds two images, `egress-init` and `egress-filter`, in its
`images.json` (see [Container images](container-images.md)). Pass them to
the chart as `images.egressInit` and `images.egressFilter`. The chart gives
them to the controller as `NARSOR_EGRESS_INIT_IMAGE` and
`NARSOR_EGRESS_FILTER_IMAGE`. Set them again at every upgrade. While the
filter is on, the controller starts no task Pod without both images.

## What the cluster must deliver

| Need | Why |
| --- | --- |
| Admission allows `NET_ADMIN` for `egress-init` | A namespace with Pod Security `baseline` or `restricted` refuses it. Exempt the controller's service account, not the namespace (see below). |
| Admission rules of the [cluster contract](cluster-contract.md#task-pods-and-the-egress-filter-capabilities-only-in-egress-init-egress-filter-required-enforced) | Only `egress-init` adds `NET_ADMIN`; all containers drop `ALL`. |

When the cluster enforces Pod Security, exempt the user
`system:serviceaccount:<instance namespace>:narsor-controller` in the Pod
Security admission configuration of the cluster (in Rancher: the Pod
Security Admission configuration template). Keep `baseline` or
`restricted` enforced on the namespace.

```yaml
exemptions:
  usernames:
    - system:serviceaccount:narsor-u-alice:narsor-controller
```

The exemption names one instance. Add an entry for each new instance
before its first task starts: without it, Pod Security refuses the task
Pods of that instance.

Do not exempt the namespace. The admission rules check only the Pods that
the controller creates. In an exempt namespace, the owner can create
privileged Pods or Pods with `hostPath` volumes, and no rule refuses them.

The `rancher-kyverno` [site profile](../../deploy/site-profiles/README.md)
delivers the rules. The `doctor` checks are
`capabilities-only-in-egress-init`, `egress-filter-required-enforced` and
`site-egress-protected` (see the
[outcomes](cluster-contract.md#requirements-and-outcomes)).

The filter complements the site NetworkPolicy
([Task egress is limited](cluster-contract.md#task-egress-is-limited-task-egress-limited)),
it does not replace it. The NetworkPolicy is the outer limit: a task cannot
switch it off, because the filter runs in the same Pod.

## Stored data

| File (in `server.state`, `narsor-server/task-egress/`) | Content |
| --- | --- |
| `settings.json` | On or off and the own entries |
| `attempts.json` | The blocked attempts |

## Limits

- One list for all tasks of the instance: no list for a task or a workflow.
- Only blocked attempts are recorded.
- The filter is transparent. An explicit proxy input is not available.
- The filter does not decrypt TLS: it sees the server name, not the content.
- A listed host on a shared CDN or load balancer can carry traffic to
  another site on the same edge. The filter allows these connections to an
  address that it resolved for the listed host:
  - a TLS connection with the listed server name and another inner host;
  - a second plain HTTP request on an allowed connection, when the server
    ignores the `Connection: close` of the first request;
  - a connection that the filter checks as plain TCP: bytes that do not
    start with a TLS handshake record or with one of the methods `GET`,
    `HEAD`, `POST`, `PUT`, `DELETE`, `CONNECT`, `OPTIONS`, `TRACE` and
    `PATCH`, and an HTTP request without a `Host` header.

  List hosts on shared edges only when you accept this.
- `taskEgress.required` holds against the tasks, not against the user.
  The user holds the `admin` role in the namespace. The user can change
  the controller Deployment (for example the image of the filter) or
  `kubectl exec` into the filter container, whose UID the ruleset exempts.
  The rules of the `rancher-kyverno` profile and the example
  ValidatingAdmissionPolicies pin only `egress-init`: its image, its
  command, and the fields that choose what it runs. They do not pin the
  image of `egress-filter`.
- NetworkPolicies add up. A NetworkPolicy that the user adds for the task
  Pods can allow egress that `narsor-site-task-egress` does not allow.
  The admission rules refuse only a change or delete of
  `narsor-site-task-egress`.
- A listed host that accepts uploads can receive any data of the task.
- `NET_ADMIN` in `egress-init` exposes netfilter to kernel
  vulnerabilities. The image is pinned by digest, and the task container
  never has the capability.
