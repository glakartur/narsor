---
title: "feat: Sign in through the gateway with a confidential OIDC client"
type: feat
status: completed
date: 2026-12-16
origin: docs/brainstorms/2026-12-16-gateway-oidc-confidential-client-login-requirements.md
---

# feat: Sign in through the gateway with a confidential OIDC client

## Summary

`narsor-gateway` gets a login host with five small routes, a confidential OIDC client behind them, and its own answer to `client-config` on every instance address. Its token and revocation routes keep the OAuth form shape, so the login store, the TUI and `narsor-web` refresh through it without change. `narsor-cli` gets one new flow (loopback or typed code), the chart gets a `login` block, and `narsor-admin` refuses the login host's name.

---

## Problem Frame

The organization's provider offers only confidential clients, and `narsor-cli auth login` supports only a public one. Users work around this with external token tools (see origin).

---

## Assumptions

*This plan was authored without synchronous user confirmation. The items below are agent inferences that should be reviewed.*

- **A name conflict closes the address for both sides.** When an instance already has the login host's name, the gateway answers `503 login_host_conflict` on that host and logs an error. It routes to neither the instance nor the login. Routing to the instance would send stored refresh tokens to that user's server. The origin requires only that the gateway does not *silently* take the address.
- `client_secret_post` is not implemented (optional in R3).
- `narsor-admin` reads the login host from the live gateway Helm release. There is no second setting in `admin.yaml`.
- `--device` forces the typed code. `--no-browser` keeps its meaning: loopback, with the URL only printed.

---

## Requirements

R1-R22 of the origin document apply unchanged and keep their IDs. Grouped by the unit that delivers them:

- R1, R4-R7, R9, R10, R12, R13: login host, sessions and delivery (U2, U3)
- R3, R15-R17, R19, R20: provider client, refresh, revocation, secret (U2, U3)
- R8, R11, R12, R14-R17, R21: client programs (U4)
- R1, R2, R18, R20: chart and `narsor-admin` (U5, U6)
- R22: documentation (U7)

**Origin actors:** A1 user, A2 administrator, A3 client program, A4 gateway, A5 provider, A6 attacker
**Origin flows:** F1 local browser, F2 SSH, F3 refresh
**Origin acceptance examples:** AE1-AE10

---

## Scope Boundaries

- `client_secret_jwt`, `private_key_jwt` and `client_secret_post`.
- Changes to how the server and the gateway verify access tokens.
- OIDC login in the browser for `web.token: passthrough`.
- Other limits of `path` mode.
- A client secret on the user's computer.

### Deferred to Follow-Up Work

- A kind end-to-end test of the login: the gateway chart has no hook for a test provider.
- Rate limits for each client address. The ingress controller is the right place; the documentation says so.

---

## Context & Research

### Relevant Code and Patterns

- `crates/narsor-gateway/src/proxy.rs`: one fallback handler; trusted-proxy and HTTPS checks come first. `crates/narsor-gateway/src/settings.rs`: checked arguments, every problem named.
- `crates/narsor-api-client/src/api/login/`: `flows.rs` (`token_call`), `loopback.rs`, `pkce.rs`, `store.rs` (lock, refresh, revoke), `discovery.rs`.
- `src/cli/remote.rs`: `login_client`, `login`, `logout`.
- `crates/narsor-auth/src/testing.rs`: the fake issuer whose JWTs the gateway verifies.
- `deploy/helm/narsor-instance/templates/server.yaml`: the optional Secret volume to copy.
- `crates/narsor-admin/src/commands/add.rs` (`instance_name`) and `commands/list.rs`.

### Institutional Learnings

- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`: keep the required fields of `OidcClientConfig`; test raw old JSON.
- `docs/solutions/conventions/test-network-features-through-trait-seams-not-tcp-servers-2026-10-31.md`: pass time as a parameter; test sessions without sockets.
- `docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md`: URL checks need hostile inputs; follow no redirects with credentials.

### External References

- RFC 8252 (loopback), RFC 8628 sections 5.1 and 6.1 (typed codes), RFC 9207 (`iss`), RFC 9700 (redirects, CSRF), RFC 7009 (revocation).
- Apereo CAS 7.3 source: `/oidc/revoke` exists and accepts HTTP Basic. The secret is URL-decoded, the client id is not. Refresh tokens depend on `generateRefreshToken`. This is not verified against the organization's server.

---

## Key Technical Decisions

- **The gateway answers `client-config` in every phase when its login is on.** There is one source of truth, the instance chart does not change, and no user-controlled instance can name another login host.
- **`OidcClientConfig` gets an optional `gateway_login` with the login URL.** The required fields stay. An earlier CLI ignores the field and fails at the provider; the documentation says to update the CLI first.
- **OAuth-shaped token route.** `grant_type=authorization_code` finds the login by the S256 challenge of the sent verifier; `grant_type=refresh_token` is relayed. Every other grant is refused. The gateway reads only the named parameters and builds its own provider request: a refresh carries the refresh token and no scope (RFC 6749 section 6 keeps the granted scope), because the client store always sends `offline_access`. The stored login then needs only the gateway's URLs as endpoints, and the file format does not change.
- **The verifier is the key of the login.** A caller without it finds nothing and cannot use up the attempts of another person's login.
- **Codes.** Loopback: 256 random bits. Typed: 8 characters of `BCDFGHJKLMNPQRSTVWXZ`, shown as `XXXX-XXXX`. Both live 5 minutes and work once. 5 wrong codes end the login; a code sent before the sign-in counts as wrong. A login that nobody finishes ends after 10 minutes. `expires_in` is reduced by the time that the tokens waited.
- **Token errors.** `wrong_code`: the login is still open, ask again. `invalid_grant`: the login is unknown, used, expired or ended.
- **The browser is bound with a `__Host-` cookie** set when the login URL opens and required at the callback, so a forwarded provider callback is refused. It is `Secure`, `HttpOnly`, `SameSite=Lax`, named for each attempt, and cleared by the callback. Login id, `state`, `nonce` and cookie have 256 random bits. A login URL can be opened again; each opening is an attempt with its own values, and the first completed one wins.
- **Failures reach the CLI.** After the `state` and cookie checks, a refusal or a failed exchange ends the login and goes to the loopback address as `error` with the client's `state`, or to an error page. A failed check changes nothing and is never redirected.
- **Limits.** At most 4096 logins and 5 openings of one login URL. When full, the oldest unopened login makes room, then the oldest opened one; a login that waits for its code stays. At most 32 provider calls run at a time.
- **ID token claims, not signature.** The token comes straight from the token endpoint over TLS (OIDC Core 3.1.3.7). `iss`, `aud`, `exp` and `nonce` are checked, and an absent `nonce` is refused.
- **The secret is a file, read for each provider call.** An optional Secret volume lets the gateway start and route without it, and a rotated value works without a restart.
- **Provider refusals.** On refresh, a refused grant becomes `invalid_grant` (sign in again). A refused client or a missing secret is logged by name and becomes a general `server_error`.
- **Direct login stays available.** `--issuer` or `--client-id` selects the public client flow. `--scope` and `--extra-param` without them are a usage error in the new mode. `--redirect-uri` still selects the loopback address.

---

## Open Questions

### Resolved During Planning

- All technical questions of the origin, in Key Technical Decisions.
- Revocation at CAS: exists, accepts HTTP Basic. A provider without the endpoint answers through the gateway with `501`, which the client treats as "nothing to revoke".

### Deferred to Implementation

- The exact split of helpers between modules.
- Whether the organization's CAS sends `iss` twice. Equal duplicates are accepted.

---

## High-Level Technical Design

> *This illustrates the intended approach and is directional guidance for review, not implementation specification. The implementing agent should treat it as context, not code to reproduce.*

```mermaid
stateDiagram-v2
    [*] --> Started: POST /v1/login (challenge, loopback or none, state)
    Started --> Opened: GET /login (cookie, state, nonce, PKCE)
    Opened --> Ready: GET /callback (checks, exchange, ID token)
    Ready --> [*]: POST /v1/token (right code and verifier)
    Ready --> [*]: 5 wrong codes, or 5 minutes
    Started --> [*]: 10 minutes
    Opened --> [*]: refusal, or 10 minutes
```

| Request on the login host | Answer |
|---|---|
| `POST /v1/login` | login URL and lifetime; refuses a redirect that is not loopback |
| `GET /login?id=` | redirect to the provider |
| `GET /callback` | redirect to loopback with a code or an error, or the code or error page |
| `POST /v1/token` | tokens, never the ID token |
| `POST /v1/revoke` | relayed; `501` without a provider endpoint |
| anything else | `404`, never an instance |

On every instance address, in every phase: `GET /auth/v1/client-config` is answered by the gateway when the login is on.

---

## Implementation Units

### U1. Shared wire types and PKCE

**Goal:** One definition of the login contract for the gateway and the client.

**Requirements:** R8, R21

**Dependencies:** None

**Files:**
- Modify: `crates/narsor-protocol/src/api.rs`, `crates/narsor-shared/src/config/security_validation.rs`, `crates/narsor-shared/src/lib.rs`, `crates/narsor-shared/Cargo.toml`, `crates/narsor-api-client/src/api/login/` and every `OidcClientConfig` literal (engine, server, gateway, CLI, tests)
- Create: `crates/narsor-shared/src/pkce.rs` (moved from `crates/narsor-api-client/src/api/login/pkce.rs`)
- Test: in the same files

**Approach:** Add `gateway_login`, the start request and answer, the token error codes and the route constants. Move PKCE. Share the "HTTPS, or HTTP on loopback" endpoint check.

**Test scenarios:**
- Edge case: client configuration JSON without `gateway_login` decodes, and a configuration without it serializes to the old shape.

**Verification:** All existing login tests pass.

### U2. Login sessions and provider client

**Goal:** The state machine and the confidential client, without HTTP routing.

**Requirements:** R3-R7, R9, R12, R13, R15-R17, R19, R20

**Dependencies:** U1

**Files:**
- Create: `crates/narsor-gateway/src/login/mod.rs`, `crates/narsor-gateway/src/login/sessions.rs`, `crates/narsor-gateway/src/login/provider.rs`
- Modify: `crates/narsor-gateway/src/settings.rs`, `crates/narsor-gateway/Cargo.toml`
- Test: in the same files

**Approach:** Logins in progress take the time as a parameter and stay in memory. The provider client caches discovery, sends form-encoded HTTP Basic credentials, follows no redirect and has one deadline for discovery and call together, below the client's 10 s. Secret and tokens never reach `Debug` or a log. Settings: login URL and secret file, both or neither; needs a client id; `openid` is the default scope and is required; `nonce` and `response_mode` are refused as extra parameters; a client redirect URI is refused.

**Execution note:** Implement the session rules test-first.

**Test scenarios:**
- Covers AE3. A second use, an expired code and another verifier are refused.
- Covers AE5. After 5 wrong codes, the right code is refused; a typed code works in lower case and without the dash.
- Edge case: at the limit, an unopened login makes room first, then an opened one; a finished one stays.
- Edge case: `expires_in` is reduced by the waiting time.
- Error path: ID token with a wrong or absent `nonce`, or another audience, is refused.
- Error path: a login URL without a secret file, or scopes without `openid`, is a named problem.

**Verification:** The rules hold without a socket or a sleep.

### U3. Login host in the gateway

**Goal:** Serve the five routes on the login host in both routing modes.

**Requirements:** R1, R2, R4-R7, R9-R13, R15-R17, R19, R20

**Dependencies:** U2

**Files:**
- Create: `crates/narsor-gateway/src/login/routes.rs`, `crates/narsor-gateway/tests/login.rs`
- Modify: `crates/narsor-gateway/src/proxy.rs`, `crates/narsor-gateway/src/main.rs`, `crates/narsor-gateway/src/lib.rs`, `crates/narsor-auth/src/testing.rs`

**Approach:** Match the login host (case, port and trailing dot ignored, as `route_host` does) after the proxy and HTTPS checks and before instance routing. Check the conflict first. Answer `client-config` before waking or forwarding. URLs come from the settings, never from the request's host. Bound request bodies. The code page has no script and no third-party resource, and sends `no-store`, `no-referrer`, a closed CSP and frame protection. Extend the fake issuer with a confidential client.

**Test scenarios:**
- Covers AE1. A loopback login gives tokens; the provider saw HTTP Basic, PKCE and a nonce.
- Covers AE2. After the victim signs in, the program that started the login gets no token without the code.
- Covers AE4. A wrong `state`, a missing cookie and hostile redirect addresses are refused.
- Covers AE7. With a wrong or missing secret the user sees a general error, no answer contains the secret, and instance requests still work.
- Covers AE9. Without scopes the authorization request asks only for `openid`, and a refresh that carries `offline_access` reaches the provider without a scope.
- Error path: `grant_type=client_credentials` never reaches the provider.
- Error path: a provider refusal goes to the loopback address as an error.
- Integration: in path mode `/u/alice` on the login host is `404`; an instance with the login host's name gets no request from that host.
- Integration: an awake instance's `client-config` comes from the gateway.

**Verification:** The existing proxy tests pass unchanged.

### U4. Gateway login in the client programs

**Goal:** `auth login`, refresh and `auth logout` work through the gateway with only the instance URL.

**Requirements:** R8, R11, R12, R14-R17, R21

**Dependencies:** U1, U3

**Files:**
- Create: `crates/narsor-api-client/src/api/login/gateway.rs`, `tests/integration/gateway_login.rs`
- Modify: `crates/narsor-api-client/src/api/login/mod.rs`, `flows.rs`, `store.rs` (same directory), `src/cli/remote.rs`, `tests/integration/main.rs`, `Cargo.toml`

**Approach:** Use the typed code when there is no display or the user gives `--device`; an explicit `--redirect-uri` selects loopback. Wait as long as the gateway keeps the login. Typed codes come from a reader that does not block the exit of the process. A wrong code asks again until the gateway ends the login. Accept only an HTTPS login URL, or HTTP on loopback.

**Test scenarios:**
- Covers AE1, AE5. Against the real gateway: loopback login, and typed login with one wrong code first.
- Covers AE6. An expired token refreshes through the gateway; without a refresh token the error names `auth login`.
- Covers AE10. Logout deletes the login when the provider has no revocation endpoint and when it refuses.
- Error path: `--scope` alone is a usage error.

**Verification:** `tests/integration/auth_login.rs` passes without changed assertions.

### U5. Gateway chart

**Goal:** Configure the login host and an existing Secret.

**Requirements:** R1, R18, R19, R20

**Dependencies:** U2

**Files:**
- Modify: `deploy/helm/narsor-gateway/values.yaml`, `templates/_helpers.tpl`, `templates/deployment.yaml`, `templates/ingress.yaml` (same chart), `deploy/kind/smoke-charts.sh`
- Test: `tests/integration/deploy_manifests.rs` (existing)

**Approach:** Values `login.host`, `login.clientSecret.name`, `login.clientSecret.key`, `login.tls.secretName`. Read them nil-safe, because `narsor-admin upgrade` reuses old values. Optional volume without `subPath`, mode `0440`, with `fsGroup`. Add an Ingress rule and TLS entry for the login host; an empty `login.tls.secretName` uses the Ingress Secret. Refuse a login host equal to `ingress.host` in path mode.

**Test scenarios:**
- `smoke-charts.sh` renders the gateway chart with and without a login, and without the `login` key. Render manually when `helm` is available.

**Verification:** A release without `login` values renders as before.

### U6. `narsor-admin` reserves the name

**Goal:** Refuse a conflicting new instance and report an existing one.

**Requirements:** R2

**Dependencies:** U5

**Files:**
- Modify: `crates/narsor-admin/src/commands/add.rs`, `crates/narsor-admin/src/commands/list.rs`, `crates/narsor-admin/src/main.rs`
- Test: `crates/narsor-admin/src/commands/tests.rs`

**Approach:** Compare the host of the instance URL with `login.host` of the live gateway release. In path mode the two hosts are never equal, so nothing is reserved there, as R2 says. The release name is `gateway.release` of `admin.yaml`, or its default without that block. A release that cannot be read is an error for `add`. Keep the check out of `InstanceName`, so a conflicting instance can still be removed. A missing release means no reserved name.

**Test scenarios:**
- Covers AE8. `instance add auth` is refused before any write; `alice` is accepted.
- `instance list` warns about a registered `auth`.

**Verification:** Commands for existing instances do not change.

### U7. Documentation

**Goal:** An administrator can set up the login from the documentation.

**Requirements:** R22

**Dependencies:** U3-U6

**Files:**
- Modify: `docs/operations/oidc-login.md`, `docs/operations/gateway.md`, `docs/operations/narsor-admin.md`, `docs/operations/updates.md`, `docs/install/kubernetes.md`, `docs/user/connecting.md`, `docs/user/cli.md`

**Approach:** Cover the callback address, DNS name, certificate, Secret, CAS service definition, "update the CLI first", provider egress, ingress rate limit, the name conflict and the remaining phishing risk.

**Test expectation:** none -- documentation; `tests/integration/docs_links.rs` checks the links.

**Verification:** Every new value, route and error has a description.

---

## System-Wide Impact

- **Interaction graph:** the login host is checked before instance routing; `/healthz` stays first.
- **Error propagation:** provider detail goes to the gateway log; the browser and the CLI get a general text.
- **State lifecycle risks:** a restart ends logins in progress only. A refresh that times out with rotation on can lose the login, as with a public client today.
- **API surface parity:** the CLI, TUI and `narsor-web` share one store, so one change covers them.
- **Unchanged invariants:** access token verification, wake rules, the login file format and the public client flow.

---

## Risks & Dependencies

| Risk | Mitigation |
|------|------------|
| A user sends the typed code to an attacker | Warning on the page and in the terminal; loopback is the default; documented |
| Login starts flood the gateway | Bounded store, small bodies, eviction; ingress rate limit documented |
| A former login host becomes an instance name; old logins send refresh tokens there | Documented: do not reuse the name; remove the revocable logins first |
| CAS decodes the client id differently | Documented: use letters, digits, `.`, `_`, `-` in the id and the secret |
| A stolen refresh token works through the gateway | Accepted in the origin |
| The chart cannot be rendered here | Nil-safe templates and the smoke script; report what was not run |

---

## Documentation / Operational Notes

- Order: update the CLI, then the gateway, then set the `login` values.
- A security specialist must review the redirect check, code binding and secret handling before release. The organization's CAS must be checked for JWT access tokens, audience and refresh tokens.

---

## Sources & References

- **Origin document:** [requirements](../brainstorms/2026-12-16-gateway-oidc-confidential-client-login-requirements.md)
- Related code: `crates/narsor-gateway/src/proxy.rs`, `crates/narsor-api-client/src/api/login/`
- External: [RFC 8628](https://www.rfc-editor.org/rfc/rfc8628), [RFC 9700](https://www.rfc-editor.org/rfc/rfc9700), [CAS OIDC](https://apereo.github.io/cas/7.3.x/authentication/OIDC-Authentication.html)
