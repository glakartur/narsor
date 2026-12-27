# The gateway and sleeping instances

`narsor-gateway` is the one entry of a multi-user Narsor platform on
Kubernetes. It runs once, in `narsor-system`, behind the shared Ingress:

- it routes `https://<user>.<base-domain>/…` (host mode) or
  `https://<host>/u/<user>/…` (path mode, prefix stripped) to the instance
  of `<user>` (`narsor-server.narsor-u-<user>.svc`, public port);
- it is the TLS-terminating proxy every instance trusts: it sets
  `X-Forwarded-Proto: https`, passes `Authorization` unchanged and never
  buffers an event stream;
- it counts the client connections of every instance and puts an idle
  instance to sleep: both Deployments scaled to 0, the controller first;
- it wakes a sleeping instance for its owner (server first, then the
  controller), or by itself shortly before the instance's next timer;
- optionally, it signs users in on a [login host](#the-login-host) as a
  confidential client of the identity provider.

The gateway keeps nothing it cannot rebuild. Whether an instance sleeps is
the replica count of its Deployments; the owner and the next wake time are
in the ConfigMap `narsor-gateway-state` of the instance namespace. After a
restart the gateway reads them again, and it never puts an instance to sleep
in its first idle period. Only the logins in progress are lost with a restart:
their users start again. Stored logins continue to work.

## Host or path routing

Every user controls what their own server answers: a namespace admin can
run their own image there. In **path mode** every user's instance shares one
browser origin, so one user's pages could, for example, register a service
worker or read storage that another user's browser uses for the same
origin. The gateway refuses service worker scripts (`Service-Worker`
requests), strips `Service-Worker-Allowed` and `Set-Cookie` from answers and
sends `Content-Security-Policy: worker-src 'none'` in path mode, but an
origin shared by people who do not trust each other is still the wrong
boundary.

- **Host mode** (`routing.mode: host`, the default): each user gets
  `https://<user>.<baseDomain>`, an origin of their own. It needs a wildcard
  DNS record and a wildcard certificate for `*.<baseDomain>`. Use it wherever
  you can.
- **Path mode** (`routing.mode: path`): `https://<host>/u/<user>`. Use it only
  for a single user, or users who trust each other.

In path mode the service worker blocks are not enough on their own: if a
user opens another user's `/u/<name>/…` page in the tab that holds their
token, that page can read the token from the tab's `sessionStorage`, and it
can open or frame the other user's pages and script them as the same origin.

**Use a dedicated base domain** in host mode, such as `narsor.example.com`,
never the company's main domain (`example.com`). User hosts are same-site
with every other host under the base domain, so a user's server could set
cookies for sibling applications there, and user names could collide with
real host names (`www`, `login`), whose own DNS records win over the
wildcard. Adding the base domain to the Public Suffix List is optional
extra hardening.

The gateway refuses every request that fetches a service worker script, in
both modes. Narsor's web UI uses none; a page that needs one does not work
through the gateway.

The gateway matches exactly one DNS label before the base domain
(`alice.narsor.example.com`; `a.b.narsor.example.com` and other domains get
`404`), compares case-insensitively and ignores the port.

## The login host

With `login.host`, the gateway signs users in for a provider that offers only
confidential clients. The setup, the CAS example and the security notes are in
[Login through the gateway](oidc-login.md#4-login-through-the-gateway-confidential-client).

The login has a host of its own in both routing modes, so that no page of an
instance shares its origin. The host serves only these routes, and never an
instance:

| Route | Purpose |
| --- | --- |
| `POST /v1/login` | a program starts a login |
| `GET /login?id=…` | the browser opens it and goes to the provider |
| `GET /callback` | the redirect URI to register at the provider |
| `POST /v1/token` | a one-time code or a refresh token becomes tokens |
| `POST /v1/revoke` | `auth logout` revokes the refresh token; `501` when the provider has no revocation endpoint |

In host mode, the user name that gives the login host's address is reserved:
with `auth.<baseDomain>`, `narsor-admin instance add auth` is refused. When an
instance already has the name, the address serves **neither** the instance nor
the login: it answers `503` with `login_host_conflict`. The gateway logs the
conflict and `narsor-admin instance list` shows it. The gateway does not send the
address to the instance, because stored logins send their refresh tokens there.

The client secret is a mounted Secret that the gateway reads for each call. A
rotated secret works without a restart, after the kubelet updates the volume
(about a minute). When the Secret is missing or wrong, only the login fails; the
gateway log names the problem.

## Install

Install the gateway once per cluster, with the image of the same release
(`images.json`, key `gateway`) and the OIDC values every instance has. The
command is in [Install on Kubernetes](../install/kubernetes.md#6-install-the-gateway);
in `admin.yaml` set `instance_url: https://{user}.<baseDomain>`.

Run exactly one gateway replica: its connection counts and transitions live
in its memory, and two gateways would put an instance to sleep under each
other's open connections.

The registry ConfigMap `narsor-instances` (user → namespace) belongs to
`narsor-admin`; this chart never renders it. Add `gateway: {chart: …}` to
`admin.yaml` and `narsor-admin upgrade --all` moves the gateway release to
each new release's image (see
[`narsor-admin upgrade`](narsor-admin.md#narsor-admin-upgrade---all--user---images-filetag)).

## Values

| Value | Default | Meaning |
| --- | --- | --- |
| `image` | required | the `narsor-gateway` image by digest |
| `routing.mode` | `host` | `host`: `<user>.<baseDomain>`; `path`: `/u/<user>` on one shared origin (see above) |
| `routing.baseDomain` | required in host mode | the domain every user's host is below |
| `oidc.issuer`, `oidc.audience` | required | the issuer and audience every instance trusts |
| `oidc.clientId`, `oidc.clientScopes`, `oidc.clientExtraParams`, `oidc.clientRedirectUri` | empty | with `login.host`: the confidential client (scopes: `openid` when empty; no redirect URI). Without it: what `GET /u/<user>/auth/v1/client-config` answers while the instance sleeps; use the instances' values. Empty `clientId` answers `404` |
| `login.host` | empty | the [login host](#the-login-host); empty: no login through the gateway |
| `login.clientSecret.name`, `login.clientSecret.key` | required with `login.host` | an existing Secret of the release namespace with the client secret |
| `login.tls.secretName` | `ingress.tls.secretName` | the TLS Secret of the login host in the chart's Ingress |
| `trustedProxies` | the four private ranges | peers allowed to connect: narrow these to the ingress controller's Pods |
| `sleep.enabled` | `true` | `false`: only proxy, never scale an instance |
| `sleep.idlePeriod` | `15m` | no client request for this long before an instance may sleep |
| `sleep.minSleepWindow` | `10m` | an instance sleeps only when its next timer is further away |
| `sleep.startMargin` | `2m` | a sleeping instance wakes this long before its next timer |
| `sleep.wakeWait` | `60s` | how long a request waits for a waking instance |
| `sleep.retryAfter` | `5s` | `Retry-After` of the `503` after that wait; at least `1s` |
| `sleep.pollInterval` | `30s` | how often every instance is checked |
| `instancesConfigMap` | `narsor-instances` | the registry `narsor-admin` keeps |
| `serviceAccount.name` | `narsor-gateway` | the name every instance's RoleBinding grants |
| `instance.publicPort`, `instance.internalPort` | `8080`, `8081` | the ports of each instance's Service |
| `resources` | requests 50m / 64Mi, limit 256Mi | the gateway container |
| `service.port` | `80` | the gateway Service |
| `ingress.enabled`, `.className`, `.host`, `.path`, `.tls.secretName`, `.annotations` | off, empty, empty, `/u/`, empty, `{}` | the optional shared Ingress; in host mode its rule is `*.<baseDomain>`, path `/` (`host` and `path` are for path mode). The chart adds the annotation `nginx.ingress.kubernetes.io/proxy-body-size: 48m` when `.annotations` does not set it |
| `podLabels` | `{}` | extra labels of the gateway Pod |

### The gateway in a namespace with a quota

The gateway has no CPU limit by default. When the system namespace has a
ResourceQuota on `limits.cpu` and no LimitRange, Kubernetes refuses the
gateway Pod. Set a CPU limit:

```bash
--set resources.limits.cpu=500m
```

An update starts the new gateway Pod before it stops the old one. The quota
must have room for two gateway Pods, or the update stops:

| Quota key | Two gateway Pods |
| --- | --- |
| `requests.cpu` | `100m` |
| `requests.memory` | `128Mi` |
| `limits.cpu` | `1` |
| `limits.memory` | `512Mi` |

`narsor-admin doctor` does not check the gateway or its namespace.

## When an instance sleeps

```mermaid
stateDiagram-v2
    Awake --> Asleep: server idle, no client connection,<br/>no request for idlePeriod,<br/>next timer further than minSleepWindow
    Asleep --> Waking: owner's request,<br/>or next timer minus startMargin
    Waking --> Awake: server ready
    note right of Asleep
        server and controller at 0 replicas;
        owner and wake-at kept in
        ConfigMap narsor-gateway-state
    end note
```

The gateway asks the server (`GET /internal/v1/sleep-status` on the internal
port, with the gateway secret) every poll interval. The server answers
**busy** while:

- a task holds a slot: Provisioning, Running, PauseRequested, Interrupted,
  Unknown or Archiving, or Queued and admitted;
- an owner answer or an operator command waits for a task's runner;
  one exception: a paused (Stopped) task whose only waiting work is the kept
  exit of its watched gate waits for a person, not for a runner, so it does
  not keep the instance awake. Any other waiting work on that task still
  does;
- a read-only runner (opened task details) is alive;
- an automation run is claimed or running.

Otherwise it answers **idle** with the earliest timer: a slot hold, a
usage-limit resume, an automatic resume after a lost workload, the end of a
read-only runner, a gate script retry, or the next tick of an automation
(`always` queues, and `on_episodes` queues with entries). The instance
sleeps when the server is idle, no client connection is open, the last
client request is older than `sleep.idlePeriod`, and the next timer is more
than `sleep.minSleepWindow` away. It wakes at that timer minus
`sleep.startMargin`.

So:

- **An unclaimed instance never sleeps.** Its claim code lives only as long
  as the server runs. An instance with a `first_binding` owner value that
  no token matched yet does not sleep either. An instance with an
  `every_request` owner value can sleep.
- **An open TUI or web page keeps it awake**: its event stream is an open
  connection.
- **An automation every few minutes keeps it awake.** That is correct;
  `narsor-admin instance list` shows the next wake time. Without a published
  image of `runtime-automation` no automation run is due, so it does not keep the instance awake.
- **The automation worker sleeps too.** Kubernetes removes its Pod with the
  controller's. After the wake the controller makes a new one; the first run
  waits until its image is pulled.
- Only the owner's requests count as activity: a request counts when its
  bearer token verifies as the owner's (any valid token while the owner is
  not known yet) and the instance did not answer `401` or `403`. A scanner's
  tokenless requests, even answered `200` or `404`, do not keep an instance
  awake.
- A queued task waiting for a slot keeps the instance awake.

## Waking

Only the owner wakes a sleeping instance: the gateway checks the bearer
token with the server's own rules (issuer, audience, keys) and compares
`(iss, sub)` with the owner it wrote at sleep time. For an instance with an
`every_request` owner value, it compares the configured claim of the token
with the value instead, so every token that matches wakes it. No token
answers `401`, another user's token `403`; the instance stays asleep. An instance with no
recorded owner (scaled down by hand) wakes for any valid token.

```mermaid
sequenceDiagram
    participant C as client (CLI, TUI, web)
    participant G as narsor-gateway
    participant K as Kubernetes API
    participant S as narsor-server
    C->>G: request with the owner's token
    G->>G: verify the token, compare (iss, sub)<br/>with the recorded owner
    G->>K: scale narsor-server to 1
    G->>K: scale narsor-controller to 1
    loop until ready or wakeWait
        G->>S: GET /internal/v1/ready
    end
    alt ready in time
        G->>S: forward the request
        S-->>C: answer
    else not ready
        G-->>C: 503 instance_waking, Retry-After
        Note over C: the client shows "Waking the instance…"<br/>and sends the request again
    end
```

The request waits up to `sleep.wakeWait` — or less, when the client sends
`Prefer: wait=<seconds>` — while the gateway scales the server to 1, then
the controller, and waits for `GET /internal/v1/ready`. When the server is
not ready by then, the gateway answers `503` with `Retry-After` and
`{"code":"instance_waking","message":"Waking the instance…"}`; the request
was not forwarded, so a client may send any method again. `narsor-cli`, the
TUI and the web interface show "Waking the instance…" and retry. The first
request after a sleep takes up to about a minute.

## The state ConfigMap

`narsor-gateway-state` in each instance namespace holds `owner-iss`,
`owner-sub` and `wake-at` (RFC 3339, absent when nothing is due). Read the
next wake time with:

```bash
kubectl -n narsor-u-alice get configmap narsor-gateway-state -o jsonpath='{.data.wake-at}'
```

## What the gateway may do

In `narsor-system` it may only read the ConfigMap `narsor-instances`. Each
instance grants it, by name, in the instance namespace: `get`, `patch`,
`update` on `deployments/scale` of `narsor-server` and `narsor-controller`
(and `get` on the two Deployments), `get`, `patch`, `update` on its own
ConfigMap `narsor-gateway-state`, and `get` on the Secret
`narsor-gateway-secret`. It cannot change a Pod template, has no
cluster-scoped rights and never lists namespaces. A user who edits
`narsor-gateway-state` changes only when their own instance wakes.

The gateway reaches each instance by the name of its Service
`narsor-server`, which the user can change (an `ExternalName` Service points
it anywhere). Restrict the gateway's egress with cluster policy (a
NetworkPolicy on the gateway Pod, or AdminNetworkPolicy) to the pod and
service ranges of the cluster, the API server and the identity provider. The
gateway reads the provider's keys to verify tokens and, with a login host, calls
its token and revocation endpoints.

## Ingress examples

Whatever routes to the gateway must let through a request body of 48 MiB (see
[the proxy rules](server.md#network-mode)). The gateway has no limit of its own.

**ingress-nginx** — the chart's Ingress with event streams left unbuffered
and long reads allowed. The chart sets the body limit:

```yaml
ingress:
  enabled: true
  className: nginx
  tls: {secretName: narsor-wildcard-tls}   # *.<routing.baseDomain>
  annotations:
    nginx.ingress.kubernetes.io/proxy-buffering: "off"
    nginx.ingress.kubernetes.io/proxy-read-timeout: "3600"
    cert-manager.io/cluster-issuer: letsencrypt
```

**Traefik** — no buffering by default; only the class. A `buffering`
middleware of your own needs `maxRequestBodyBytes` of at least 50331648:

```yaml
ingress:
  enabled: true
  className: traefik
  tls: {secretName: narsor-wildcard-tls}   # *.<routing.baseDomain>
```

**Your own route** — leave `ingress.enabled` false and send
`https://*.<baseDomain>/` (host mode) or `https://<host>/u/` (path mode) to
the Service `narsor-gateway` port 80 (a Gateway API
`HTTPRoute`, a load balancer). Send `https://<login.host>/` there too. Whatever terminates TLS must set
`X-Forwarded-Proto: https` and connect from an address in `trustedProxies`.

## Maintenance

To keep every instance awake (for example during a cluster upgrade), set
`sleep.enabled=false`: the gateway then only proxies. A sleeping instance
then answers `503 instance_unavailable`; scale it up by hand with
`kubectl -n narsor-u-<user> scale deploy/narsor-server deploy/narsor-controller --replicas=1`.

## Troubleshooting

- **An instance never sleeps.** `narsor-admin instance list` shows whether
  it is claimed and its next wake time. Run the server with
  `RUST_LOG=narsor_server=debug`: each busy answer is logged with its reason
  (the task, the run). An open browser tab or TUI also keeps it awake.
- **Requests answer `403` with no body.** The peer is not in
  `trustedProxies`, or the request did not arrive over HTTPS at every hop.
- **An approval fails with `a proxy before the server refuses a request of
  this size`.** Raise the body limit of the Ingress or of a proxy before it to
  48 MiB.
- **`503 instance_unavailable`.** A scale call failed; see
  `kubectl -n narsor-system logs deploy/narsor-gateway`. The gateway retries
  on the next request.
