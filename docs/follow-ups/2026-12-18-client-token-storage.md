# Client token storage on the user's computer

`narsor-cli auth login` stores the OIDC tokens of one server (access token,
refresh token, issuer, client id, token endpoint, scopes) in
`~/.cache/narsor/login/<hash>.json` (mode `0600`, directory `0700`;
`crates/narsor-api-client/src/api/login/store.rs`). `narsor-cli`, `narsor`
and `narsor-web` share this file, and a file lock makes sure that only one
process refreshes a rotating refresh token.

Every process of the same OS user can read the file. A script or an AI agent
started from the user's shell can copy the refresh token and use it later
from another computer. This follow-up decides whether and how to make that
harder. It came out of the discussion for
`docs/brainstorms/2026-12-18-client-server-setting-requirements.md` and is
not part of that change.

## Facts that limit the options

- A process cannot change the environment of the shell that started it.
  Environment variables cannot replace the store: the access token expires,
  a rotated refresh token cannot be written back, and every child process
  inherits the variables (agents, tools). Rejected.
- Inside one OS user, no check in the client separates "the user ran
  `narsor-cli`" from "a script ran `narsor-cli`". A daemon can read the
  peer PID and UID (`SO_PEERCRED`) and the program path, but a same-user
  process can run the real `narsor-cli` with its own arguments (confused
  deputy), or use `LD_PRELOAD` or a changed `PATH`.
- `narsor-web` in `server` mode already works as a proxy for the browser:
  it holds the server token, and the browser gets a session token. That
  session token is in a `0600` file, so the same limit applies.

## Options

| Option | A same-user process can use the token | It can copy the token and use it elsewhere | Cost |
|---|---|---|---|
| `0600` file (today) | yes | yes | none |
| OS keyring (Secret Service, KWallet, Keychain) | yes while the session is unlocked (Secret Service does not isolate applications) | yes | no keyring over SSH, in CI or in containers; a locked keyring needs a fallback |
| Local proxy daemon that adds the token to requests (BFF on the workstation) | yes, through its socket | no | a new process on every workstation: start, supervision, updates, failure modes |
| Sender-constrained tokens (DPoP) with a key that cannot be exported (TPM or keyring) | yes, on this computer | no | needs DPoP support in the IdP and on the server |
| Human confirmation (desktop prompt, FIDO touch) for sign-in or sensitive operations | only after a person confirms | depends on the token storage | prompt fatigue; does not work in scripts or over SSH |

The real boundary against the user's own processes is OS isolation: run
risky processes (agents, untrusted scripts) as another user, in a container
or in a sandbox without access to `~/.cache`. That is a decision of the
user, not of the Narsor client.

## Recommendation to check

1. Check which IdPs of the deployments support DPoP (Entra ID, Keycloak,
   Auth0, the gateway of the Kubernetes platform). If they do, DPoP gives
   "a copied token is useless" without a new process.
2. Without DPoP: the keyring protects the tokens at rest (disk, backups,
   a stolen laptop), with the `0600` file as the fallback when no keyring
   is available.
3. A local proxy daemon only when DPoP is not available and the threat
   model needs "the token never leaves this computer", or when human
   confirmation for operations is wanted.

## Open questions

- What is the threat model: a stolen laptop, a malicious package or agent
  in the user's session, or both?
- Must the CLI keep working over SSH and in CI with the same mechanism?
