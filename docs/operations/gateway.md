# The gateway and sleeping instances

`narsor-gateway` is the one entry of a multi-user Narsor platform on
Kubernetes. It runs once, in `narsor-system`, behind the shared Ingress:

- it routes `https://<host>/u/<user>/…` to the instance of `<user>`
  (`narsor-server.narsor-u-<user>.svc`, public port) and strips the prefix;
- it is the TLS-terminating proxy every instance trusts: it sets
  `X-Forwarded-Proto: https`, passes `Authorization` unchanged and never
  buffers an event stream;
- it counts the client connections of every instance and puts an idle
  instance to sleep: both Deployments scaled to 0, the controller first;
- it wakes a sleeping instance for its owner (server first, then the
  controller), or by itself shortly before the instance's next timer.

The gateway keeps nothing it cannot rebuild. Whether an instance sleeps is
the replica count of its Deployments; the owner and the next wake time are
in the ConfigMap `narsor-gateway-state` of the instance namespace. After a
restart the gateway reads them again, and it never puts an instance to sleep
in its first idle period.

## Install

Install the gateway after the platform chart
(`deploy/helm/narsor-platform`), with the image of the same release
(`images.json`, key `gateway`) and the OIDC values every instance has:

```bash
helm upgrade --install narsor-gateway deploy/helm/narsor-gateway -n narsor-system \
  --set image=ghcr.io/OWNER/narsor-gateway@sha256:… \
  --set oidc.issuer=https://issuer.example.com \
  --set oidc.audience=narsor-api \
  --set trustedProxies='{10.42.0.0/16}' \
  --set ingress.enabled=true --set ingress.className=nginx \
  --set ingress.host=narsor.example.com --set ingress.tls.secretName=narsor-tls
```

The registry ConfigMap `narsor-instances` (user → namespace) belongs to
`narsor-admin`; this chart never renders it. Add `gateway: {chart: …}` to
`admin.yaml` and `narsor-admin upgrade --all` moves the gateway release to
each new release's image (see [Administering Narsor](administration.md)).

## Values

| Value | Default | Meaning |
| --- | --- | --- |
| `image` | required | the `narsor-gateway` image by digest |
| `oidc.issuer`, `oidc.audience` | required | the issuer and audience every instance trusts |
| `oidc.clientId`, `oidc.clientScopes`, `oidc.clientExtraParams`, `oidc.clientRedirectUri` | empty | what `GET /u/<user>/auth/v1/client-config` answers while the instance sleeps; use the instances' values. Empty `clientId` answers `404` |
| `trustedProxies` | the four private ranges | peers allowed to connect: narrow these to the ingress controller's Pods |
| `sleep.enabled` | `true` | `false`: only proxy, never scale an instance |
| `sleep.idlePeriod` | `15m` | no client request for this long before an instance may sleep |
| `sleep.minSleepWindow` | `10m` | an instance sleeps only when its next timer is further away |
| `sleep.startMargin` | `2m` | a sleeping instance wakes this long before its next timer |
| `sleep.wakeWait` | `60s` | how long a request waits for a waking instance |
| `sleep.retryAfter` | `5s` | `Retry-After` of the `503` after that wait |
| `sleep.pollInterval` | `30s` | how often every instance is checked |
| `instancesConfigMap` | `narsor-instances` | the registry `narsor-admin` keeps |
| `serviceAccount.name` | `narsor-gateway` | the name every instance's RoleBinding grants |
| `instance.publicPort`, `instance.internalPort` | `8080`, `8081` | the ports of each instance's Service |
| `resources` | requests 50m / 64Mi, limit 256Mi | the gateway container |
| `service.port` | `80` | the gateway Service |
| `ingress.enabled`, `.className`, `.host`, `.path`, `.tls.secretName`, `.annotations` | off, empty, empty, `/u/`, empty, `{}` | the optional shared Ingress |
| `podLabels` | `{}` | extra labels of the gateway Pod |

## When an instance sleeps

The gateway asks the server (`GET /internal/v1/sleep-status` on the internal
port, with the gateway secret) every poll interval. The server answers
**busy** while:

- a task holds a slot: Provisioning, Running, PauseRequested, Interrupted,
  Unknown or Archiving, or Queued and admitted;
- an owner answer or an operator command waits for a task's runner;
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
  as the server runs.
- **An open TUI or web page keeps it awake**: its event stream is an open
  connection.
- **An automation every few minutes keeps it awake.** That is correct;
  `narsor-admin instance list` shows the next wake time.
- A request answered `401` or `403` (a scanner, a stranger) does not count
  as activity.

## Waking

Only the owner wakes a sleeping instance: the gateway checks the bearer
token with the server's own rules (issuer, audience, keys) and compares
`(iss, sub)` with the owner it wrote at sleep time. No token answers `401`,
another user's token `403`; the instance stays asleep. An instance with no
recorded owner (scaled down by hand) wakes for any valid token.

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

## Ingress examples

**ingress-nginx** — the chart's Ingress with event streams left unbuffered
and long reads allowed:

```yaml
ingress:
  enabled: true
  className: nginx
  host: narsor.example.com
  tls: {secretName: narsor-tls}
  annotations:
    nginx.ingress.kubernetes.io/proxy-buffering: "off"
    nginx.ingress.kubernetes.io/proxy-read-timeout: "3600"
    cert-manager.io/cluster-issuer: letsencrypt
```

**Traefik** — no buffering by default; only the class:

```yaml
ingress:
  enabled: true
  className: traefik
  host: narsor.example.com
  tls: {secretName: narsor-tls}
```

**Your own route** — leave `ingress.enabled` false and send
`https://<host>/u/` to the Service `narsor-gateway` port 80 (a Gateway API
`HTTPRoute`, a load balancer). Whatever terminates TLS must set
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
- **`503 instance_unavailable`.** A scale call failed; see
  `kubectl -n narsor-system logs deploy/narsor-gateway`. The gateway retries
  on the next request.
