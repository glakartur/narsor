---
date: 2026-12-16
topic: gateway-oidc-confidential-client-login
---

# OIDC login through the gateway with a confidential client

## Summary

The gateway becomes a confidential OIDC client and runs the login on its own
host, in `host` and `path` routing mode. A user gives only the instance URL.
The CLI receives the result on a loopback redirect, or as a one-time code that
the user types in the terminal, and later refreshes the login through the
gateway.

---

## Problem Frame

The organization's identity provider (Apereo CAS) offers only confidential
clients. Its metadata lists no `none` client authentication, no device
authorization endpoint and no `offline_access` scope.

`narsor-cli auth login` supports only a public client. It has no way to send a
client secret, so it cannot exchange the authorization code for a token. The
provider also redirects straight to the user's loopback address. With a
confidential client, every user would need the secret, and it would no longer
be confidential.

Today users get a token with an external tool and give it to Narsor through
`NARSOR_TOKEN_FILE` or `NARSOR_TOKEN_COMMAND`. Each user is then responsible for
storage and refresh of the token.

---

## Actors

- A1. User: owns an instance and signs in with `narsor-cli auth login`.
- A2. Platform administrator: registers the client at the identity provider and
  configures the gateway.
- A3. Client program: `narsor-cli`, the TUI `narsor`, or a local `narsor-web`
  with `web.token: server`.
- A4. Gateway: holds the client secret and talks to the identity provider.
- A5. Identity provider: authenticates the user and issues the tokens.
- A6. Attacker: starts a login on their own computer and sends the link to a
  user.

---

## Key Flows

```mermaid
sequenceDiagram
    participant C as narsor-cli
    participant B as Browser
    participant G as Gateway (login host)
    participant I as Identity provider
    C->>G: start a login (client PKCE challenge)
    G-->>C: login URL
    C->>B: open or print the URL
    B->>G: open the login URL
    G-->>B: redirect to the provider (state, nonce, PKCE)
    B->>I: the user signs in
    I-->>B: redirect to the gateway callback
    B->>G: callback with the provider code
    G->>I: exchange the code with the client secret
    I-->>G: tokens
    alt Browser on the same computer
        G-->>B: redirect to loopback with a one-time code
        B->>C: one-time code
    else SSH or no local browser
        G-->>B: page with the one-time code
        B-->>C: the user types the code
    end
    C->>G: one-time code and PKCE verifier
    G-->>C: tokens
```

- F1. Login with a local browser
  - **Trigger:** A1 runs `auth login` on a computer with a browser.
  - **Actors:** A1, A3, A4, A5
  - **Steps:** The CLI starts a login at the gateway and opens the browser. The
    user signs in at the provider. The gateway exchanges the provider code and
    redirects the browser to the CLI's loopback address with a one-time code of
    its own. The CLI redeems the code.
  - **Outcome:** The CLI stores the login and prints `Signed in as ...`.
  - **Failure path:** On refusal or timeout, the CLI says that the login failed
    and the user starts again.
  - **Covered by:** R1-R12
- F2. Login over SSH
  - **Trigger:** A1 runs `auth login` where no local browser can reach the CLI.
  - **Actors:** A1, A3, A4, A5
  - **Steps:** The CLI prints the login URL. The user opens it in any browser
    and signs in. The gateway page shows a one-time code and a warning. The user
    types the code in the terminal.
  - **Outcome:** Same as F1.
  - **Failure path:** Too many wrong codes end the login; the user starts again.
  - **Covered by:** R8-R13
- F3. Refresh
  - **Trigger:** The stored access token is about to expire.
  - **Actors:** A3, A4, A5
  - **Steps:** The client program sends its refresh token to the gateway. The
    gateway adds the client authentication and asks the provider.
  - **Outcome:** The client program stores the new tokens without user action.
  - **Failure path:** Without a usable refresh token, the program asks the user
    to run `auth login`.
  - **Covered by:** R14-R16

---

## Requirements

**Login host and callback**
- R1. The gateway serves the login on a host of its own, separate from every
  instance origin, in both `host` and `path` routing mode. One HTTPS callback
  serves all users.
- R2. In `host` mode, the user name that equals the login host's label is
  reserved. `narsor-admin instance add` refuses it. When an instance with that
  name already exists, the conflict is reported to the administrator; the
  gateway does not silently take over the address.

**Gateway as OIDC client**
- R3. The gateway supports `client_secret_basic`. `client_secret_post` is
  optional.
- R4. The gateway uses PKCE `S256` with the provider and checks `state` and
  `nonce`.
- R5. The gateway sends a login result only to a loopback address or to its own
  code page. It refuses every other redirect address.
- R6. The gateway does not store user tokens persistently. Logins in progress
  live in memory; a gateway restart ends them but does not affect stored logins.
- R7. `offline_access` is not requested unless the configuration names it.

**Delivery of the result**
- R8. `auth login` needs no identity provider parameters; the user gives only
  the instance URL.
- R9. The one-time code is short-lived, works once and is bound to the client
  PKCE of the program that started the login. The login URL alone is never
  enough to receive a token.
- R10. A login URL received from another person does not deliver the token to
  that person when the user only opens it and signs in.
- R11. With a local browser, the code reaches the CLI through loopback without a
  step by the user.
- R12. Without a local browser, the gateway page shows the code and the user
  types it in the terminal. The page warns the user to enter it only in the
  terminal where they started the login, and to send it to nobody.
- R13. A small number of wrong codes ends the login, so a short code cannot be
  guessed by the program that started it.

**Life of the login**
- R14. The client program stores the tokens, as today. The CLI, the TUI and a
  local `narsor-web` with `web.token: server` use the same stored login.
- R15. The client program refreshes the access token through the gateway without
  user action when the provider issued a refresh token.
- R16. The login works when the provider issues no refresh token. After the
  access token expires, the program asks the user to sign in again.
- R17. `auth logout` revokes the refresh token through the gateway when the
  provider has a revocation endpoint, and always deletes the stored login.

**Client secret**
- R18. The gateway chart takes the name and key of an existing Secret in the
  gateway namespace. It does not take the secret value.
- R19. The secret never reaches an instance namespace, and never appears in an
  answer, log, message or process argument.
- R20. A wrong or missing secret is reported in the gateway log without its
  value. The user sees a general login error. The gateway continues to route
  requests to instances.

**Compatibility and documentation**
- R21. The login with a public client, `NARSOR_TOKEN_FILE`,
  `NARSOR_TOKEN_COMMAND` and `NARSOR_TOKEN` work without change.
- R22. `docs/operations/oidc-login.md` and `docs/operations/gateway.md` describe
  the configuration, the callback address to register, the DNS name and
  certificate of the login host, and the need to update the CLI first.

---

## Acceptance Examples

- AE1. **Covers R3, R8, R11.** Given a provider client with
  `client_secret_basic` and a local browser, when the user runs `auth login` with
  only the instance URL and signs in, the CLI prints `Signed in as ...`.
- AE2. **Covers R9, R10.** Given an attacker who started a login and sent its URL
  to a user, when the user opens it and signs in, the attacker's program receives
  no token.
- AE3. **Covers R9.** Given a one-time code, when it is used a second time, after
  it expired, or by a program without the matching PKCE verifier, the gateway
  refuses it.
- AE4. **Covers R4, R5.** Given a callback with a wrong `state`, or a login start
  with a redirect address that is not loopback, the gateway refuses the request
  and issues no code.
- AE5. **Covers R12, R13.** Given an SSH session, when the user types the code
  from the page, the login completes. When the limit of wrong codes is reached,
  a correct code no longer works.
- AE6. **Covers R15, R16.** Given an expired access token, when a refresh token
  is stored, the next command works without user action. When none is stored, the
  command tells the user to run `auth login`.
- AE7. **Covers R19, R20.** Given a wrong secret, when a user signs in, the
  gateway log names the problem, and the secret is in no log line or answer.
- AE8. **Covers R2.** Given the login host `auth.<baseDomain>`, when the
  administrator runs `narsor-admin instance add auth`, the command refuses the
  name.
- AE9. **Covers R7.** Given a configuration without scopes, when a login goes
  through the gateway, the authorization request does not contain
  `offline_access`.
- AE10. **Covers R17.** Given a provider without a revocation endpoint, or one
  that refuses the revocation, when the user runs `auth logout`, the stored login
  is deleted.

---

## Success Criteria

- A user of the organization signs in once with only the instance URL and needs
  no external token tool.
- The client secret exists only in the gateway namespace and at the identity
  provider.
- The acceptance examples are covered by tests, and the existing public client
  login tests pass.
- Planning does not need to decide how the result is delivered, where tokens are
  stored, or which routing modes are supported.

---

## Scope Boundaries

- `client_secret_jwt` and `private_key_jwt`.
- Changes to how the server and the gateway verify access tokens, including a
  token issued by Narsor itself.
- OIDC login directly in the browser for `web.token: passthrough`; the user
  continues to paste a token there.
- Other limits of `path` mode. A separate login host protects only the login;
  `path` mode remains for a single user or users who trust each other.
- A client secret on the user's computer.

---

## Key Decisions

- **Loopback, with a typed code as the fallback:** both send the result to the
  person who signed in. Long polling with a session key was rejected: the token
  would go to whoever started the login, which permits device code phishing. A
  "Sign in" button does not prevent this, because the user expects to click it.
- **The code goes from the page to the terminal:** the opposite direction is
  weaker, because an attacker can send the code together with the link. The
  residual risk is a user who sends the code to the attacker despite the warning.
- **The client stores the refresh token:** the gateway needs no token database.
  The cost is that a stolen refresh token can be used through the gateway without
  knowledge of the secret.
- **A separate login host in both routing modes:** in `path` mode all instances
  share one origin, and a page of another user's instance could read the code. A
  separate origin prevents this and gives both modes one flow. The cost is one
  DNS name that the TLS certificate must cover.
- **Logout through the gateway:** `auth logout` sends no client authentication
  today, so a provider is expected to refuse it for a confidential client.

---

## Dependencies / Assumptions

- The administrator can register the gateway callback address at the provider.
- The provider issues JWT access tokens with the audience that Narsor expects, as
  the current CAS guide already requires. Not verified against the
  organization's server.
- The user's browser and the CLI can both reach the login host over HTTPS.
- The gateway runs as exactly one replica, as it does today, so in-memory login
  state is sufficient.
- Earlier CLI versions cannot use the new mode. Users update the CLI before the
  administrator enables it.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R8][Technical] How an awake instance and the gateway publish the same
  information about the gateway login. An awake instance answers
  `GET /auth/v1/client-config` itself today.
- [Affects R8][Technical] What `auth login` does with `--issuer`, `--client-id`,
  `--scope`, `--extra-param`, `--redirect-uri` and `--device` in the new mode.
- [Affects R9, R13][Technical] The code format, its lifetime and the limit of
  wrong attempts.
- [Affects R6][Technical] Limits on logins in progress, because anyone who
  reaches the gateway can start one.
- [Affects R11, R12][Technical] How the CLI selects loopback or the typed code,
  and how the user forces the typed code.
- [Affects R20][Technical] How the gateway starts when the Secret is missing, and
  whether a rotated secret needs a restart.
- [Affects R17][Needs research] Whether the organization's CAS has a revocation
  endpoint and which client authentication it needs.
