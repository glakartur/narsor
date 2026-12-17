---
date: 2026-12-17
topic: one-step-user-onboarding
---

# One-Step User Onboarding (Sign-In and Instance Ownership)

## Summary

A new user of the multi-user Kubernetes platform becomes the owner of their
instance in one step. There are two paths. In the first, the administrator
names the owner when the instance is created, by a token claim and its value.
After `auth login`, the user is the owner at once. In the second, there is no
owner rule: every client (CLI, TUI, web UI) asks for the claim code just
after sign-in, and the server records the signed-in identity as the owner.

---

## Problem Frame

On the platform, `narsor-admin instance add` installs one instance for each
user and prints a URL and a claim code. The user must run `auth login` and
then `auth claim <code>`. The administrator sends the code through a separate
channel. The code changes at every server restart, so the administrator often
gets it again with `instance claim-code`. The first identity with a valid
token and the code becomes the owner, so a leaked code gives the instance to
another person. An unclaimed instance never sleeps, so it uses resources
until somebody claims it.

The server can already bind the owner without a code: `server.owner_subject`
(chart value `server.ownerSubject`) binds the `sub` of the configured issuer
at every start. But `narsor-admin` cannot set it for each instance, because
the `values` block in `admin.yaml` is shared by all instances. Also, the
administrator does not always know the user's `sub` before the instance
exists. With some providers (for example Entra ID, where `sub` is different
for each application) the administrator cannot read it from the directory,
but they do know a stable attribute such as the e-mail address or the object
ID.

Facts found in the code (verified):
- `auth login` already prints the next step when the instance has no owner
  (`src/cli/remote.rs`).
- `auth whoami` already prints `Identity: <sub> at <iss>`.
- `oidc.issuer` in `admin.yaml` is the same for every instance. A recorded
  owner of another issuer stops the server (`IssuerMismatch`).
- `upgrade` renders values from `admin.yaml` and keeps only `user`,
  `namespace` and `owner` (`owner.kubeSubjects`) from the release.
- The gateway wakes a sleeping instance only for a token whose `(iss, sub)`
  is the same as the owner recorded at sleep time.
- Removing `owner_subject` from the configuration does not remove the
  recorded owner.

---

## Actors

- A1. Platform administrator: creates instances with `narsor-admin` and
  chooses the owner rule or the code path.
- A2. New user: signs in from the CLI, the TUI or the web UI and must become
  the owner of their instance.
- A3. Another identity of the same issuer: a user whose token is valid but
  who is not the intended owner.
- A4. Gateway: wakes sleeping instances for their owner's token.

---

## Key Flows

- F1. Onboarding with an owner rule
  - **Trigger:** The administrator runs `instance add <user> --owner <value>`.
  - **Actors:** A1, A2
  - **Steps:** The administrator creates the instance with an owner value.
    `instance add` prints the URL and the single command for the user (no
    claim code). The user runs `auth login` (or signs in to the TUI or the
    web UI). The server compares the configured claim of the token with the
    value and gives owner rights.
  - **Outcome:** The user is the owner without a code. The instance can sleep.
  - **Escape path:** The token does not match. The client says that the
    instance is assigned to another identity, shows the user's value of the
    configured claim and tells the user to contact the administrator.
  - **Covered by:** R1–R8, R14

- F2. Onboarding with a claim code in the client
  - **Trigger:** The administrator runs `instance add <user>` without an
    owner and sends the user the URL and the code.
  - **Actors:** A1, A2
  - **Steps:** The user signs in. The client sees that the instance has no
    owner and asks for the code (a hidden prompt in a terminal, a field in
    the TUI, a form in the web UI). The server checks the code and records
    `(iss, sub)` of the token as the owner.
  - **Outcome:** The user is the owner after one sign-in.
  - **Escape path:** The code is wrong or no longer valid (for example after
    a restart). The sign-in stays valid and the token is kept. The client
    says that the claim failed and how to try again.
  - **Covered by:** R9–R13

---

## Requirements

**Owner rule (path 1)**
- R1. `narsor-admin instance add` accepts an owner value for each instance.
  An instance created with it has an owner rule and the user needs no code.
- R2. The platform configuration of `narsor-admin` (`admin.yaml`) sets the
  **claim name** that the owner rule compares (for example `sub`, `oid`,
  `email`) and the **matching mode** (R3). They are the same for all
  instances. Only the value is given for each instance. The default is
  `sub` in the "first binding" mode, which has the same behavior as the
  current `owner_subject`.
- R3. There are two matching modes:
  - **First binding:** the first valid token whose configured claim equals
    the value becomes the owner. The server records `(iss, sub)` of that
    token, and from then on only `(iss, sub)` counts. A later change of the
    claim value at the provider does not change the owner.
  - **Every request:** owner rights are given to every valid token whose
    configured claim equals the value, at every request. This includes the
    gateway's wake check and the identity recorded as the owner of new tasks.
    The documentation warns that, with a mutable claim, the person who later
    gets that value at the provider also gets the instance.
- R4. When an owner rule is set, the server creates no claim code.
  `instance claim-code` reports that the instance has an owner rule and no
  code.
- R5. `narsor-admin upgrade` keeps the owner value of each instance, as it
  keeps the other values it takes from the release.
- R6. A token of an identity that does not match the rule gets no owner
  rights in either mode.
- R7. `narsor-admin` has no command to change or remove the owner rule. To
  correct an incorrect rule, the administrator runs `instance remove` and
  `instance add`.
- R8. While the rule matched nobody, `narsor-admin instance list` shows the
  instance as "not yet bound" (in the "first binding" mode).

**Code in the client (path 2)**
- R9. When the signed-in user's instance has no owner and no owner rule,
  `narsor-cli auth login` asks for the claim code in an interactive
  terminal. The input is hidden and does not go to the shell history. Without
  a terminal, it prints the next step and stops with success after the
  sign-in.
- R10. `narsor-cli auth login` accepts the code without a prompt, for
  scripts. Reading it from stdin is supported and is the documented form. A
  code given as an argument value is also accepted. The documentation says
  that this form shows the code in the process list and the shell history.
- R11. The TUI and the web UI, after sign-in, show a code field when the
  instance has no owner, in place of a refusal.
- R12. A wrong or invalid code does not undo the sign-in. The token is kept,
  the client reports that the claim failed, and the user can try again
  (`auth claim` or the same field).
- R13. The claim code still changes at every server restart. `auth claim`
  and `instance claim-code` keep their current behavior.

**Identity visibility and documentation**
- R14. When the token does not match the owner rule, every client shows the
  user's own value of the configured claim. The user can send it to the
  administrator. `auth whoami` shows the same value with the claim name.
- R15. The documentation states the format of the owner value: a value of
  the configured claim of the platform issuer (for the default claim, the
  `sub`). It also says how a user finds their value.
- R16. The installation guide (`docs/install/kubernetes.md`, "Hand the
  instance over"), the `narsor-admin` reference and the user's "Connect to a
  server" page describe one-step onboarding for both paths.
- R17. A single-instance installation with `server.owner_subject` set
  directly (without `narsor-admin`) behaves as it does now.

---

## Acceptance Examples

- AE1. **Covers R1, R2, R3.** Given the platform claim `email` in the "first
  binding" mode and `instance add alice --owner alice@example.com`, when
  Alice runs `auth login`, then `auth whoami` shows `Owner: yes` without
  `auth claim`.
- AE2. **Covers R3.** Given AE1 after the binding, when the provider changes
  Alice's e-mail address and later gives `alice@example.com` to Bob, then
  Alice stays the owner and Bob gets no access.
- AE3. **Covers R3.** Given the same setup in the "every request" mode, when
  the address moves from Alice to Bob, then Bob gets owner rights and Alice
  loses them. This includes waking the sleeping instance through the
  gateway.
- AE4. **Covers R5.** Given an instance with an owner value, when the
  administrator runs `narsor-admin upgrade`, then the instance keeps the
  same owner rule and owner.
- AE5. **Covers R6, R14.** Given an owner rule for Alice, when Carol signs
  in to Alice's instance, then Carol has `Owner: no`. The client says that
  the instance is assigned to another identity and shows Carol's value of
  the configured claim.
- AE6. **Covers R8, R7.** Given a typo in the owner value, when no token
  matches, then `instance list` shows the instance as not yet bound. The
  administrator corrects it with `remove` and `add`.
- AE7. **Covers R9, R10.** Given an instance without an owner rule, when the
  user runs `auth login` in a terminal and types the right code into the
  hidden prompt, then the command ends with `Owner: yes`. When the code
  comes through stdin, the result is the same without a prompt.
- AE8. **Covers R12, R13.** Given a code that the server made before a
  restart, when the user enters it after sign-in, then the claim fails with
  a clear message and the user stays signed in.
- AE9. **Covers R11.** Given the web UI and an unclaimed instance, when the
  user signs in through the gateway, then the page shows a code form. After
  a right code it opens the normal view.

---

## Success Criteria

- An administrator who knows a stable attribute of the user (e-mail address,
  object ID or `sub`) onboards the user with no code sent through any
  channel. The user runs only `auth login`.
- An administrator who does not use owner rules sends one code. The user
  never runs a separate `auth claim`, in any client.
- Tests cover both paths: owner rule (both modes, upgrade preservation, a
  foreign identity refused) and code in the client (success, wrong code
  keeps the sign-in).
- Planning does not need to decide which claim is compared, when it is
  compared, what happens when nobody matches, or which clients ask for the
  code.

---

## Scope Boundaries

- Invitation (one file or link with the address and the code, variant C).
  Can come back with the task that saves the server address (task 04).
- A `narsor-admin` command to change or remove the owner, and a return from
  an owner to the code path.
- A claim code that survives restarts or has an expiry.
- An owner claim chosen separately for each instance (the claim name and the
  mode are platform settings).
- More than one owner for each instance, and more than one issuer.

---

## Key Decisions

- Claim name and matching mode are administrator settings: they let the
  administrator name a user whose `sub` they cannot read (for example
  Entra ID), and they let the administrator choose safety or continuity.
- "First binding" is the default and the safe mode: after the first match the
  owner is an immutable `(iss, sub)`. The gateway and the task records stay
  unchanged.
- "Every request" is supported, with a documented risk: a mutable claim
  moves the instance with the claim value.
- No code when an owner rule is set: the rule is the only way in, so a
  leaked code cannot take the instance. The cost is that an incorrect rule
  needs `remove` and `add`. A clear message and the "not yet bound" status
  make that case visible.
- Every client leads the code path: the user never needs to know about
  `auth claim`. The interactive prompt keeps the code out of the shell
  history and the process list.
- The claim code lifecycle does not change: the scope stays small.

---

## Dependencies / Assumptions

- The configured claim is present in the access token that the instance and
  the gateway check. Not every provider puts `email` (or `oid`) in the access
  token by default. Unverified for each provider: the documentation must say
  how to make sure the claim is present.
- The web UI can tell, after sign-in through the gateway, that the instance
  has no owner, and can send a claim. Unverified; check during planning.

---

## Outstanding Questions

### Deferred to Planning

- [Affects R3][Technical] How the "every request" mode reaches the gateway's
  wake check and the owner identity of tasks. Planning may deliver the
  "first binding" mode first and the "every request" mode as a second stage.
- [Affects R2, R17][Technical] How the claim name and the mode reach the
  server: new server settings next to `owner_subject`, and how they relate
  to the existing `owner_subject`.
- [Affects R3][Technical] How the owner record shows which rule bound it,
  and what happens to the record when the value or the mode changes between
  restarts.
- [Affects R11][Technical] Where the TUI and the web UI find the "no owner"
  state and how they send the code.
- [Affects R14][Technical] How the server tells a client "assigned to
  another identity" without telling it the owner's value.
