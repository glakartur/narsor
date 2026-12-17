---
title: "feat: One-step user onboarding (owner rule and claim code in the client)"
type: feat
status: completed
date: 2026-12-17
origin: docs/brainstorms/2026-12-17-one-step-user-onboarding-requirements.md
---

# feat: One-step user onboarding (owner rule and claim code in the client)

## Summary

The server gets an **owner rule**: a claim name, a value and a matching mode
(`first_binding` or `every_request`). `narsor-admin instance add --owner
<value>` sets the value for each instance. The claim name and the mode come
from `admin.yaml`. Without a rule, every client (`narsor-cli auth login`, the
TUI, the web UI) asks for the claim code just after sign-in and claims the
instance in the same step. `whoami` tells a non-owner its own value of the
configured claim, so the user can send it to the administrator.

---

## Problem Frame

Today a platform user runs `auth login` and then `auth claim <code>`. The
administrator must send the code through a second channel, the code changes
at every restart, and a leaked code gives the instance to the first person
who uses it. `server.owner_subject` binds an owner without a code, but
`narsor-admin` cannot set it for each instance, and the administrator often
does not know the user's `sub` (see origin:
docs/brainstorms/2026-12-17-one-step-user-onboarding-requirements.md).

---

## Assumptions

*This plan was written in pipeline mode, without a person to confirm it. The
items below are agent decisions that fill gaps in the origin document. Review
them before or during implementation.*

- The TUI asks for the claim code **before** the full-screen interface
  starts, in the terminal, with the same hidden prompt as `auth login`. The
  TUI has no sign-in step of its own today (it uses the stored login), so a
  pre-screen field is the smallest change that satisfies R11.
- The web UI has no OIDC sign-in of its own: the browser presents a token
  (passthrough) or a `narsor-web` session token (server mode). "After
  sign-in" in R11/AE9 means "after the interface first connects". The web UI
  calls `whoami`, and when the instance has no owner and no rule, it shows a
  code form in place of the "not the owner" sign-in refusal.
- `narsor-web` starts to proxy exactly one more route: `POST /auth/v1/claim`.
  The claim binds the identity of the token that `narsor-web` forwards, which
  is the person who uses the interface.
- A wrong code in `auth login` keeps the stored login and makes the command
  exit with code 1, so a script can see the failure. The interactive prompt
  allows three attempts before it stops.
- With an owner rule, a token that does not match makes `auth login` end
  with exit code 0 (the sign-in is valid) and the "assigned to another
  identity" message.
- Claim values match only when the token claim is a JSON string that is
  byte-for-byte equal to the configured value (case-sensitive, no trimming,
  no array membership). When the claim is `email`, the token must also carry
  `email_verified: true`; otherwise it does not match.
- A rule is pinned for each instance at `instance add`: a later change of the
  `owner` section in `admin.yaml` applies only to new instances. `upgrade`
  keeps the pinned claim, mode and value and prints a notice when
  `admin.yaml` differs.
- `GET /auth/v1/whoami` may write the owner record: in first-binding mode a
  matching token binds on its first authenticated call, whatever the route.
  This is the defined effect of a matching token, and every client calls
  `whoami` first.
- The claim route needs no server-side attempt limiter: the code holds two
  random UUIDs (about 244 random bits), so guessing is not practical.
- Both modes ship in this change, because R3 requires both and the origin's
  success criteria test both. The units keep every-request work separable:
  U5 and the every-request branches can land last.
- In `every_request` mode an instance with a rule counts as "claimed" for
  sleeping, so it can sleep. In `first_binding` mode an instance that no
  token matched yet stays awake, like an unclaimed instance today.

---

## Requirements

**Owner rule (R1-R8)**

- R1. `instance add` accepts an owner value; an instance with it needs no code.
- R2. `admin.yaml` sets the claim name and the matching mode for all
  instances. Default: `sub`, first binding (same behavior as
  `owner_subject`).
- R3. Two modes: first binding (record `(iss, sub)` of the first match) and
  every request (compare at every request, including the gateway wake check
  and the owner of new tasks).
- R4. With an owner rule the server makes no claim code; `instance
  claim-code` says so.
- R5. `narsor-admin upgrade` keeps the owner value.
- R6. A non-matching token gets no owner rights in either mode.
- R7. No `narsor-admin` command changes or removes the rule.
- R8. `instance list` shows "not yet bound" while a first-binding rule
  matched nobody.
**Code in the client (R9-R13)**

- R9. `auth login` asks for the claim code in a hidden terminal prompt when
  the instance has no owner and no rule; without a terminal it prints the
  next step and succeeds.
- R10. `auth login` takes the code without a prompt: from stdin (documented
  form) or as an option value (documented as visible in the process list).
- R11. The TUI and the web UI show a code field when the instance has no
  owner.
- R12. A wrong code does not undo the sign-in; the user can try again.
- R13. The claim code lifecycle, `auth claim` and `instance claim-code` stay
  as they are.
**Identity visibility and documentation (R14-R17)**

- R14. A non-matching user sees their own value of the configured claim in
  every client and in `auth whoami`.
- R15. Docs state the format of the owner value and how a user finds it.
- R16. The install guide, the `narsor-admin` reference and "Connect to a
  server" describe both paths.
- R17. A single-instance installation with `server.owner_subject` behaves as
  now.

**Origin actors:** A1 (platform administrator), A2 (new user), A3 (another
identity of the same issuer), A4 (gateway)
**Origin flows:** F1 (onboarding with an owner rule), F2 (claim code in the
client)
**Origin acceptance examples:** AE1 (R1-R3), AE2 (R3), AE3 (R3), AE4 (R5),
AE5 (R6, R14), AE6 (R7, R8), AE7 (R9, R10), AE8 (R12, R13), AE9 (R11)

---

## Scope Boundaries

- Invitation file or link (variant C) — can return with task 04.
- A `narsor-admin` command to change or remove the owner, and a return from
  an owner rule to the code path.
- A claim code that survives restarts or expires.
- An owner claim chosen per instance (the claim name and mode are platform
  settings).
- More than one owner per instance, more than one issuer.
- An OIDC sign-in inside the web UI itself.

### Deferred to Follow-Up Work

- Record the owner-binding design in `docs/solutions/` with `/ce-compound`
  after it lands (no prior learnings exist for this area).

---

## Context & Research

### Relevant Code and Patterns

- `crates/narsor-engine/src/auth/owner.rs` — `OwnerStore`, `OwnerRecord`
  (versioned, `0600`), `StartupOwnership`, `claim` serialized by one mutex,
  `rebind` with revisions.
- `crates/narsor-auth/src/oidc.rs` — `OidcVerifier::verify` deserializes only
  `iss`, `sub`, `exp`, `iat` into `Claims`; `VerifiedToken { identity,
  expires_at }`; `OidcIdentity::owner_ref()` builds `oidc:<iss>#<sub>`.
- `crates/narsor-server/src/auth_gate.rs` — `require_owner` (`is_owner` by
  identity, `guard_stream` re-checks with a closure), `post_claim`,
  `get_whoami`.
- `crates/narsor-server/src/runtime.rs` — opens `OwnerStore` with
  `owner_subject`; `with_installation_owner` gives queue tasks the owner ref.
- `crates/narsor-server/src/internal_status.rs` — `BootstrapStatus` (admin)
  and `SleepStatus` (gateway) with `owner` and `claimed`.
- `crates/narsor-protocol/src/api.rs` — `WhoAmIResponse`, `OwnerView`,
  `OwnerBindingSource`, `ClaimRequest`.
- `crates/narsor-protocol/src/internal.rs` — `BootstrapStatus`,
  `SleepStatus`, `OwnerIdentity`.
- `crates/narsor-engine/src/auth/settings.rs` and
  `crates/narsor-shared/src/config/settings.rs` — `SettingKey::OwnerSubject`
  (`server.owner_subject`), `SecuritySettings`, `NetworkPlan`.
- `crates/narsor-gateway/src/wake_gate.rs` (`may_wake`),
  `crates/narsor-gateway/src/decision.rs` (sleep only when `claimed`),
  `crates/narsor-gateway/src/supervisor.rs` (`owner_of` reads `owner-iss` /
  `owner-sub` from the state ConfigMap), `crates/narsor-gateway/src/kube.rs`.
- `crates/narsor-admin/src/values.rs` (`instance_values`, owned keys),
  `crates/narsor-admin/src/commands/add.rs` (prints the claim code and
  `auth claim`), `upgrade.rs` (`upgrade_values` copies `user`, `namespace`,
  `owner` from the release), `list.rs` (CLAIMED column), `claim_code.rs`,
  `crates/narsor-admin/src/config.rs` (`deny_unknown_fields`),
  `crates/narsor-admin/src/main.rs`.
- `deploy/helm/narsor-instance/templates/_helpers.tpl` and `values.yaml` —
  `server.ownerSubject` renders `owner_subject`.
- `src/cli/remote.rs` — `AuthCommand`, `login_command`, `login_with_prompt`,
  `LoginSummary`, `TerminalPrompt`; `src/cli/prompt.rs` — crossterm raw-mode
  prompts with `is_available()`.
- `src/cli/commands/tui.rs` — the TUI connects and runs; no sign-in step.
- `crates/narsor-web/src/gateway.rs` — `is_proxied` allowlist (tests assert
  that `/auth/v1/claim` is **not** proxied today);
  `crates/narsor-web/ui/js/main.js`, `ui/signin.js`, `api.js`, `store.js`;
  Node tests in `crates/narsor-web/ui-tests/`.
- Integration tests: `tests/integration/auth_login.rs`,
  `gateway_login.rs`, `internal_status.rs`, `server_listeners.rs`,
  `web_ui.rs`, fake issuer in `oidc_issuer_support.rs`.

### Institutional Learnings

- `docs/solutions/conventions/removing-a-field-from-serde-wire-and-persisted-types-2026-11-18.md`
  — new fields on wire and persisted types must be additive with serde
  defaults; old owner records must still load (store test with the old
  shape); note update order in `docs/operations/updates.md`; web UI changes
  need the Node tests.
- `docs/solutions/conventions/test-network-features-through-trait-seams-not-tcp-servers-2026-10-31.md`
  — split CLI output into pure `-> String` functions; test routes with
  `tower::oneshot`.
- `docs/solutions/security-issues/untrusted-agent-text-unclosed-brace-scan-quadratic-2026-10-18.md`
  — strip control characters from identity-provider text (`sub`, email)
  before printing.
- `docs/solutions/security-issues/untrusted-control-plane-reaches-user-git-and-harness-logins-2026-10-25.md`
  — no secret in argv of child processes or in error text.
- `docs/solutions/design-patterns/tui-modal-confirmation-keyboard-contract.md`
  — relevant only if the TUI field becomes an in-screen modal (not chosen).

### External References

- None. The work extends local patterns (OIDC verifier, owner store, admin
  values) that are well established in the repository.

---

## Key Technical Decisions

- **KTD1. Three flat server settings next to `owner_subject`:**
  `server.owner_claim` (default `sub`), `server.owner_value`,
  `server.owner_match` (`first_binding` default | `every_request`).
  `owner_subject` stays and means "claim `sub`, first binding, bound at
  start". Setting both `owner_subject` and `owner_value` is a configuration
  error. `owner_claim` and `owner_match` are validated even without
  `owner_value`; only their effect is absent then. Rationale: flat keys follow the existing `SettingKey` pattern, and
  R17 needs `owner_subject` unchanged.
- **KTD2. `owner_claim: sub` in first-binding mode binds at start**, exactly
  like `owner_subject` (the `(iss, sub)` is known without a token). Only a
  different claim waits for the first matching token. Rationale: R2's
  default must behave like `owner_subject`, and the instance can sleep at
  once.
- **KTD3. `VerifiedToken` carries the verified claim set** (a JSON object of
  the whole payload, read after the signature and the registered claims
  pass). The owner logic reads the configured claim by name. Only a JSON
  string matches; for the claim `email`, `email_verified` must be JSON
  `true` as well, so a self-registered, unverified address cannot match.
  The claim set is never logged (`Debug` stays redacted). Rationale: one
  verifier serves the server and the gateway; the rule needs any claim name.
- **KTD4. `OwnerStore` decides ownership from the verified token, not from
  the identity alone.** One entry point (directional name `authorize`)
  returns "owner, with the owner ref to scope to" or "not owner". In first
  binding with a non-`sub` claim, the first match writes the record under
  the store's lock (so of two concurrent matching tokens exactly one binds).
  `require_owner` **and `get_whoami`** use this entry point, so the first
  `whoami` of a matching token binds and answers `owner: true` (AE1).
  `guard_stream` re-checks with the token's claims.
- **KTD5. The owner record remembers the rule that bound it.** New optional
  record field `rule: {claim, value}` (serde default, so version-1 records
  load) and a new `OwnerBindingSource::Rule`. At start in first-binding mode,
  a recorded owner counts only if its rule equals the configured rule and its
  issuer is the configured issuer. Otherwise the server has no owner until a
  token matches, and the next binding gets `revision + 1`. A rule never
  issues a claim code. Rationale: the configuration is the authority, as
  with `owner_subject`; a corrected value (via remove/add or a manual chart
  edit) never keeps a stale owner.
- **KTD6. Every-request mode scopes tasks to the rule, not to the caller.**
  The gate inserts an owner ref derived from the rule (directional form:
  `oidc-rule:<iss>#<claim>=<value>`, with claim and value percent-encoded so
  `#` and `=` in them stay unambiguous; a prefix that no `(iss, sub)` ref can
  produce). The installation owner of queue tasks uses the same ref. The
  owner record file is not used in this mode. Consequence: a change of mode
  makes earlier tasks unreachable (their owner ref differs). The mode is
  therefore pinned for each instance (KTD9) and changes only with
  `remove`/`add`; the docs say so. Rationale: R3 — when the
  value moves from Alice to Bob, Bob gets the instance and its tasks.
- **KTD7. Additive wire fields only.**
  `WhoAmIResponse.owner_rule: Option<{claim, match, your_value, bound}>`;
  `BootstrapStatus.owner_rule: Option<{match, bound}>`;
  `SleepStatus::Idle.owner_rule: Option<{iss, claim, value}>`. All with
  `#[serde(default, skip_serializing_if = "Option::is_none")]`, so old
  clients and old gateways keep working. The value of the owner is never in
  `whoami` — only the caller's own value of the claim.
- **KTD8. Gateway wake in every-request mode compares the claim.** At sleep
  the gateway stores `owner-claim` and `owner-value` in the state ConfigMap
  (next to `owner-iss` / `owner-sub`), and `may_wake` accepts a token of
  that issuer whose claim equals the value. The fleet's awake-state owner
  (`set_owner` / `fleet.owner`, used by `proxy.rs` to count owner activity)
  carries the same `(iss, sub) | rule` type, filled from
  `SleepStatus::Idle.owner_rule`, so a non-matching token never keeps an
  every-request instance awake.
- **KTD9. Chart and admin values; the rule is pinned per instance.**
  `admin.yaml` gets an optional `owner: {claim, match}` section (defaults
  `sub`, `first_binding`). `instance add` writes `owner.claim`,
  `owner.match` and `owner.value` (empty without `--owner`) as owned keys,
  so admin `values` can never supply them. `upgrade_values` already copies
  the whole `owner` key from the release, so the claim, the mode and the
  value survive an upgrade (R5) and a changed `admin.yaml` cannot re-rule
  the fleet (R7). `upgrade` prints a notice when `admin.yaml` differs from
  the pinned claim or mode. The chart renders `owner_claim` /
  `owner_value` / `owner_match` only when `owner.value` is not empty, and
  fails rendering when `server.ownerSubject` and `owner.value` are both
  set. A rerun of `instance add` for a started instance does not change the
  chart (today's behavior); it prints that the owner rule stays when
  `--owner` differs.
- **KTD10. The CLI claim step lives in `auth login`.** New options
  `--claim-code-stdin` (documented form) and `--claim-code <CODE>`
  (documented as visible in `ps` and the shell history). The hidden prompt
  uses crossterm raw mode without echo (reuse `src/cli/prompt.rs`). The
  decision of what to do after sign-in is a pure function of the `whoami`
  answer and the input mode, so it is unit-testable. One stdin owner per
  run: the gateway sign-in's `TerminalPrompt` starts a reader thread that
  holds stdin, so the claim step reads its line (stdin form and non-raw
  fallback) through that same prompt object, passed on from
  `login_with_prompt`. The crossterm hidden prompt is used only when no
  reader thread was started.
- **KTD11. TUI: pre-screen claim, then the full screen.** `cli::commands::tui`
  runs the same post-sign-in step as `auth login` for a remote target before
  `crate::tui::run`. A non-owner gets the "assigned to another identity"
  message and the TUI does not open, with exit code 1 because the requested
  interface could not start (`auth login` exits 0 because its job — the
  sign-in — succeeded).
- **KTD12. Web UI: `POST /auth/v1/claim` joins the narsor-web allowlist**
  (exact path, POST only). The UI calls `whoami` at start; with
  `claimed: false` and no rule it renders a claim form; after success it
  starts the normal view. No CSRF surface is added: the browser sends its
  token in the `Authorization` header from tab storage (no cookies), and
  server mode keeps its Host/Origin checks. In server mode narsor-web
  forwards its own upstream token, so the claim binds the identity that
  started narsor-web; the docs say so.

---

## Open Questions

### Resolved During Planning

- How the claim name and mode reach the server (origin, deferred): KTD1,
  KTD9.
- How the owner record shows which rule bound it, and a changed value or mode
  between restarts: KTD5, KTD6.
- How every-request reaches the gateway wake check and the task owner: KTD6,
  KTD8.
- Where the TUI and the web UI find the "no owner" state and send the code:
  `whoami.claimed` and `whoami.owner_rule`; KTD11, KTD12.
- How the server says "assigned to another identity" without the owner's
  value: KTD7 (`your_value` only).
- Can the web UI see "no owner" and send a claim (origin assumption): yes,
  through `whoami` (already proxied) and the new allowlisted claim route.

### Deferred to Implementation

- Exact names of the new types and methods (`authorize`, `OwnerRule`, view
  structs).
- Whether `SettingKey` needs env-var names for the new keys: follow what
  `OwnerSubject` has.
- Whether the hidden prompt fits in `src/cli/prompt.rs` as a new function or
  needs a small module.
- The exact JS state shape for the claim form in `store.js`.

---

## High-Level Technical Design

*This illustrates the intended approach and is directional guidance for
review, not implementation specification. The implementing agent should
treat it as context, not code to reproduce.*

Ownership decision per request (server):

| Configuration | Recorded owner | Token | Result |
| --- | --- | --- | --- |
| none (code path) | none | any valid | not owner; `claimed: false`; code accepted by `/auth/v1/claim` |
| none | `(iss, sub)` | same `(iss, sub)` | owner, ref = identity |
| `owner_subject` or rule `sub`/first | bound at start | same `sub` | owner |
| rule `X`/first | none, or record of another rule | claim `X` == value | bind `(iss, sub)` with `bound_by: rule`, then owner |
| rule `X`/first | record of this rule | same `(iss, sub)` | owner (claim no longer consulted) |
| rule `X`/first | record of this rule | other `sub`, claim `X` == value | not owner (AE2) |
| rule `X`/every | ignored | claim `X` == value | owner, ref = rule ref (AE3) |
| any rule | — | no match | not owner; `whoami.owner_rule.your_value` = caller's claim (AE5) |

Client step after sign-in (CLI, TUI, web):

```mermaid
flowchart TD
    A[whoami] --> B{owner?}
    B -- yes --> Z[Owner: yes / open view]
    B -- no --> C{owner_rule?}
    C -- yes --> D[Assigned to another identity; show claim name and your value]
    C -- no --> E{claimed?}
    E -- yes --> F[Owned by another identity]
    E -- no --> G{code source}
    G -- stdin / option --> H[POST /auth/v1/claim]
    G -- terminal / field --> I[hidden prompt / form] --> H
    G -- none --> J[print next step, exit 0]
    H -- ok --> Z
    H -- refused --> K[login kept; claim failed; how to retry]
```

---

## Implementation Units

```mermaid
flowchart LR
    U1 --> U3
    U2 --> U3
    U3 --> U4
    U4 --> U5
    U4 --> U6
    U4 --> U7
    U7 --> U8
    U4 --> U9
    U5 --> U10
    U6 --> U10
    U7 --> U10
    U8 --> U10
    U9 --> U10
```

### U1. Verified token carries its claims

**Goal:** `OidcVerifier::verify` returns the verified claim set with the
identity, and a helper reads one claim as a string.

**Requirements:** R2, R3, R14

**Dependencies:** None

**Files:**
- Modify: `crates/narsor-auth/src/oidc.rs`
- Test: `crates/narsor-auth/src/oidc.rs` (unit tests module), `tests/integration/oidc_issuer_support.rs` (if the fake issuer needs extra claims)

**Approach:**
- Deserialize the payload once into the registered `Claims` plus the full
  JSON object; keep all current checks (algorithms, `aud`, `iat`, empty
  `sub`) unchanged.
- `VerifiedToken` gets the claims; a method returns `Some(&str)` only for a
  JSON string value of the named claim.

**Patterns to follow:** existing `Claims` and `VerifiedToken` in the same
file.

**Test scenarios:**
- Happy path: a token with `email: "alice@example.com"` verifies, and the
  claim helper returns that string.
- Edge case: a claim that is a number, an array or absent returns `None`.
- Error path: a token that fails signature verification still fails (no
  claims leak into a rejected path).

**Verification:** all existing verifier tests pass; the new accessor works
for string claims only.

### U2. Server owner-rule settings

**Goal:** the server reads and checks `server.owner_claim`,
`server.owner_value` and `server.owner_match`.

**Requirements:** R2, R3, R17

**Dependencies:** None

**Files:**
- Modify: `crates/narsor-shared/src/config/settings.rs`
- Modify: `crates/narsor-engine/src/auth/settings.rs`
- Test: `crates/narsor-engine/src/auth/settings.rs` (tests module), `tests/integration/server_config.rs`

**Approach:**
- Add three `SettingKey`s next to `OwnerSubject`, with the same scope and
  validation style. `owner_match` accepts `first_binding` and
  `every_request`.
- `SecuritySettings` and `NetworkPlan` get an owner configuration value
  (directional: none | subject | rule). `validate` names the conflict of
  `owner_subject` with `owner_value`, an empty claim name, and owner
  settings in trusted mode (as `owner_subject` is handled today).
- `owner_claim: sub` + `first_binding` normalizes to the subject form
  (KTD2).

**Patterns to follow:** `OwnerSubject` handling in both files;
`SecurityConfigError` listing every problem.

**Test scenarios:**
- Happy path: `owner_claim: email`, `owner_value: a@x`, no match key → rule
  with first binding.
- Happy path: `owner_value: abc` alone → subject `abc` (same plan as
  `owner_subject: abc`).
- Error path: `owner_subject` and `owner_value` both set → a configuration
  error that names both keys.
- Error path: `owner_match: sometimes` → rejected with the allowed values.

**Verification:** `narsor config show` lists the new keys; existing config
tests are unchanged.

### U3. Owner store applies the rule

**Goal:** `OwnerStore` opens with the owner configuration and decides
ownership from a verified token in both modes.

**Requirements:** R3, R4, R6, R8, R13, R17

**Dependencies:** U1, U2

**Files:**
- Modify: `crates/narsor-engine/src/auth/owner.rs`
- Modify: `crates/narsor-engine/src/auth/mod.rs`
- Modify: `crates/narsor-protocol/src/api.rs` (`OwnerBindingSource::Rule`)
- Test: `crates/narsor-engine/src/auth/owner.rs` (tests module) or `crates/narsor-engine/tests/` following where owner tests live today

**Execution note:** Start with a store test that loads a version-1 owner
record without the `rule` field.

**Approach:**
- `open` takes the owner configuration instead of `configured_subject`. The
  subject form keeps today's behavior. The rule form never issues a claim
  code and removes a leftover claim file.
- First binding: keep the recorded owner only if its `rule` equals the
  configured rule and its issuer is the configured issuer (no
  `IssuerMismatch` stop in rule mode; log a warning and wait). Bind lazily
  on the first matching token, under the lock, with `bound_by: Rule` and the
  rule stored in the record.
- Every request: the decision compares the claim on each call; the owner
  ref is the rule ref (KTD6). Add a function for the installation owner ref
  used by queue tasks that works in both modes.
- `claim` refuses whenever a rule is configured.
- Expose rule state for status routes: mode, bound or not.

**Patterns to follow:** existing `claim` serialization and `write_owner`
revisions; `OidcIdentity::owner_ref` for the ref format.

**Test scenarios:**
- Covers AE1. Rule `email`/first: token of Alice with the matching email →
  owner; the record holds Alice's `(iss, sub)` with `bound_by: rule`.
- Covers AE2. After AE1, a token with the same email but another `sub` →
  not owner; Alice's token whose email changed → still owner.
- Covers AE3. Rule `email`/every: Alice matches, then a token of Bob with
  that email → owner; Alice's token with a new email → not owner; both get
  the same rule owner ref.
- Covers AE6. Rule with a value nobody has → no owner, no claim code,
  status "rule, not bound".
- Edge: restart with a record bound by another rule value → no owner;
  the next binding has `revision + 1`.
- Edge: two concurrent matching tokens of different `sub` in first binding
  → exactly one becomes owner.
- Edge: version-1 record (no `rule`) with `owner_subject` configured → loads
  and stays owner (R17).
- Error path: `claim` with any code while a rule is configured → refused.

**Verification:** existing owner/claim behavior is unchanged without a rule;
new scenarios pass.

### U4. Server routes and status use the rule

**Goal:** the owner gate, `whoami`, the claim route, the admin bootstrap
status and the gateway sleep status reflect the rule.

**Requirements:** R3, R4, R6, R8, R14

**Dependencies:** U3

**Files:**
- Modify: `crates/narsor-server/src/auth_gate.rs`
- Modify: `crates/narsor-server/src/internal_status.rs`
- Modify: `crates/narsor-server/src/runtime.rs`
- Modify: `crates/narsor-protocol/src/api.rs` (`WhoAmIResponse.owner_rule`)
- Modify: `crates/narsor-protocol/src/internal.rs` (`BootstrapStatus.owner_rule`, `SleepStatus::Idle.owner_rule`)
- Test: `crates/narsor-server/src/auth_gate.rs` tests, `tests/integration/internal_status.rs`, `tests/integration/server_listeners.rs`, `crates/narsor-protocol/src/api.rs` and `internal.rs` serde tests

**Approach:**
- `require_owner` uses the store decision and inserts the returned owner
  ref; `guard_stream` re-checks with the original verified token.
- `whoami` computes `owner` through the same binding store decision as
  `require_owner` (KTD4), then fills `owner_rule` with the claim name, the
  mode, the caller's own value (control characters removed) and whether the
  rule is bound after this call.
- `runtime.rs` opens the store with the new configuration and gives queue
  tasks the installation owner ref from the store.
- Bootstrap status: `claimed` stays "somebody owns it"; `owner_rule` tells
  the admin that there is a rule and whether it is bound; `claim_code` is
  `None` with a rule.
- Sleep status: every-request → `claimed: true`, `owner: None`,
  `owner_rule: {iss, claim, value}`.

**Patterns to follow:** existing `get_whoami`, `sleep_status`,
`fetch_bootstrap_status` consumers; additive serde fields per the serde
convention.

**Test scenarios:**
- Covers AE5. Rule for Alice; Carol's token → owner routes `403`; `whoami`
  has `owner: false` and `owner_rule.your_value` = Carol's email, and the
  body contains no part of Alice's value.
- Covers AE1. Unbound `email` rule; Alice's **first** call is `whoami` →
  `owner: true`, the owner record is written, and owner routes answer
  `200` afterwards.
- Error path: rule `email`; a token with the matching address and
  `email_verified: false` (or no `email_verified`) → `owner: false`.
- Happy path: every-request sleep status contains `owner_rule` and
  `claimed: true`.
- Edge: an old-shape `WhoAmIResponse` / `SleepStatus` JSON (without
  `owner_rule`) still deserializes; serialization without a rule omits the
  field.
- Integration: an open event stream of Alice closes after the rule stops
  matching her (every-request) — only if the existing stream tests make
  this cheap; otherwise covered by the store test.

**Verification:** `cargo test --workspace` passes; trusted mode and the
code path responses are byte-for-byte as before.

### U5. Gateway wakes for the rule in every-request mode

**Goal:** a sleeping every-request instance wakes for any token whose
configured claim equals the value.

**Requirements:** R3 (AE3)

**Dependencies:** U4

**Files:**
- Modify: `crates/narsor-gateway/src/wake_gate.rs`
- Modify: `crates/narsor-gateway/src/decision.rs`
- Modify: `crates/narsor-gateway/src/supervisor.rs`
- Modify: `crates/narsor-gateway/src/fleet.rs`
- Modify: `crates/narsor-gateway/src/kube.rs` (new state keys)
- Test: same files' tests modules

**Approach:**
- `Action::Sleep` and `Phase::Asleep` carry an owner that is either
  `(iss, sub)` or a rule `(iss, claim, value)`. At sleep, write
  `owner-claim` / `owner-value` with the existing keys; `owner_of` reads
  them back.
- `may_wake` compares the rule against the verified token's claim.
- The awake-state owner in `fleet.rs` (`set_owner` / `owner`) uses the same
  owner type, filled in `supervisor.rs` from `SleepStatus::Idle.owner_rule`;
  `proxy.rs` then counts only matching tokens as owner activity.

**Patterns to follow:** existing `owner_of`, `may_wake` and decision tests.

**Test scenarios:**
- Covers AE3. Asleep with rule `email=alice@x`: Bob's token with that email
  → wake allowed; Alice's token with another email → `NotOwner`.
- Awake every-request instance: a valid token with a non-matching claim
  does not count as owner activity.
- Happy path: the `(iss, sub)` owner path is unchanged.
- Edge: state ConfigMap with `owner-claim` but no `owner-value` → treated
  as no owner recorded (same rule as today for half-written keys).

**Verification:** gateway tests pass; a sleeping first-binding instance
behaves as before.

### U6. Chart and narsor-admin carry the owner value

**Goal:** `instance add --owner`, platform `owner` settings, upgrade
preservation, list status and claim-code message.

**Requirements:** R1, R2, R4, R5, R7, R8

**Dependencies:** U4

**Files:**
- Modify: `deploy/helm/narsor-instance/values.yaml`
- Modify: `deploy/helm/narsor-instance/templates/_helpers.tpl`
- Modify: `crates/narsor-admin/src/config.rs`
- Modify: `crates/narsor-admin/src/values.rs`
- Modify: `crates/narsor-admin/src/main.rs`
- Modify: `crates/narsor-admin/src/commands/add.rs`
- Modify: `crates/narsor-admin/src/commands/list.rs`
- Modify: `crates/narsor-admin/src/commands/claim_code.rs`
- Test: `crates/narsor-admin/src/values.rs` tests, `crates/narsor-admin/src/commands/tests.rs`, `crates/narsor-admin/src/commands/upgrade.rs` tests, `tests/integration/deploy_manifests.rs`

**Approach:**
- `AdminConfig` gets optional `owner: {claim, match}` with defaults;
  `instance_values` always writes `owner.claim`, `owner.match` and
  `owner.value` (empty without `--owner`). `upgrade` keeps the release's
  `owner` key (existing code) and prints a notice when `admin.yaml` differs
  from the pinned claim or mode.
- `add` output: with an owner value — URL and `narsor-cli auth login` only;
  without — URL, the code, and `narsor-cli auth login` (it asks for the
  code). The value is sanitized before printing.
- `list` CLAIMED column: `yes`, `no`, or `not yet bound` only for a
  first-binding rule with no recorded owner; an every-request rule shows
  `yes`.
- `claim-code`: with a rule, "the instance has an owner rule; there is no
  claim code".
- Chart: render the three server keys when `owner.value` is set; `fail`
  when `server.ownerSubject` is set too.

**Patterns to follow:** `admin_values_cannot_override_owned_keys`,
`upgrade_steps_table`, the `FakeCluster` tests in `commands/tests.rs`.

**Test scenarios:**
- Covers AE1. `add alice --owner alice@example.com` with `owner: {claim:
  email}` → values contain `owner.value` and `owner.claim: email`; output
  has no claim code and no `auth claim`.
- Covers AE4. `upgrade` of that instance → the new values keep
  `owner.value`, `owner.claim` and `owner.match`, also after `admin.yaml`
  changes its `owner` section; the run prints the difference notice.
- Covers AE6. `list` with a status "rule, not bound" → `not yet bound`.
- Happy path: `claim-code` for an instance with a rule → the rule message.
- Edge: admin `values` cannot supply `owner.value` or `owner.claim`, also
  for an instance added without `--owner`.
- Chart: rendering with `owner.value` emits `owner_claim`, `owner_value`,
  `owner_match`; with both `ownerSubject` and `owner.value` it fails.

**Verification:** admin tests pass; chart rendering tests pass.

### U7. `auth login` claims in the same step; `whoami` shows the claim

**Goal:** the CLI asks for, reads or skips the claim code after sign-in and
reports rule mismatches.

**Requirements:** R9, R10, R12, R13, R14

**Dependencies:** U4

**Files:**
- Modify: `src/cli/remote.rs`
- Modify: `src/cli/prompt.rs` (hidden input)
- Test: `src/cli/remote.rs` tests module, `tests/integration/auth_login.rs`

**Approach:**
- `LoginSummary` takes the full `whoami` answer fields it needs
  (`owner_rule`, `mode`).
- A pure function decides the next step from the summary and the code
  source (option, stdin, terminal, none) and renders the text; a thin
  wrapper does the I/O.
- `--claim-code-stdin` reads one line; `--claim-code` takes the value; both
  conflict with each other. Interactive: hidden prompt, three attempts.
- One stdin owner (KTD10): the claim step gets the prompt object of
  `login_with_prompt`, so a gateway sign-in's reader thread and the claim
  read never compete for stdin.
- Wrong code → login file stays, message names `narsor-cli auth login` or
  `auth claim` to retry, exit 1.
- `whoami` prints `Owner claim: <claim> = <your value>` when a rule exists.
- All provider text goes through the existing sanitizer.

**Patterns to follow:** `login_with_prompt` and `TerminalPrompt` (a trait
for input so tests inject answers), `src/cli/prompt.rs` raw mode.

**Test scenarios:**
- Covers AE7. Unclaimed instance, code from stdin → claim sent, output ends
  with `Owner: yes`.
- Covers AE8. Wrong code → login file still present, exit code 1, message
  says the claim failed and how to retry.
- Covers AE5. Rule present, not owner → message "assigned to another
  identity", shows `email = carol@…`, exit 0.
- Edge: no terminal and no code → prints the next step, exit 0, no claim
  sent.
- Edge: already owner → no prompt, no claim.
- Integration: gateway sign-in code and claim code piped as two lines of
  one stdin stream → both are read, the claim succeeds.

**Verification:** `tests/integration/auth_login.rs` passes with the fake
issuer; `auth claim` behaves as before.

### U8. TUI asks for the code before the full screen

**Goal:** the TUI against a remote server claims an unowned instance or
reports a mismatch before it opens.

**Requirements:** R11, R12, R14

**Dependencies:** U7

**Files:**
- Modify: `src/cli/commands/tui.rs`
- Test: `src/cli/commands/tui.rs` tests or `tests/integration/auth_login.rs` (shared decision function from U7)

**Approach:** call `whoami` for a remote target; reuse U7's decision and
prompt; on success or owner, run `crate::tui::run`; on mismatch, print the
message and stop with exit 1; local targets skip the step.

**Test scenarios:**
- Covers AE5 for TUI: the decision for a non-matching rule yields the
  mismatch text with the claim value (reuses U7's pure function).
- Edge: a local (trusted) target never calls the claim step.

**Verification:** the TUI still opens for a local daemon and for an owner.

### U9. Web UI shows a claim form

**Goal:** the web UI claims an unowned instance after it connects.

**Requirements:** R11, R12, R14

**Dependencies:** U4

**Files:**
- Modify: `crates/narsor-web/src/gateway.rs` (allowlist `POST /auth/v1/claim`)
- Modify: `crates/narsor-web/ui/js/api.js`
- Modify: `crates/narsor-web/ui/js/main.js`
- Create: `crates/narsor-web/ui/js/ui/claim.js`
- Modify: `crates/narsor-web/ui/js/ui/signin.js` (mismatch reason with the claim value)
- Test: `crates/narsor-web/src/gateway.rs` tests, `crates/narsor-web/ui-tests/api.test.mjs`, new `crates/narsor-web/ui-tests/claim.test.mjs`, `tests/integration/web_ui.rs`

**Approach:**
- `is_proxied` accepts `/auth/v1/claim` only for POST (method check in the
  proxy); dot-segment tests keep refusing paths that resolve elsewhere.
- `main.js` calls `whoami` before it starts the store; `claimed: false` and
  no `owner_rule` → render the claim form; success → start; refusal → stay
  on the form with the message; mismatch with a rule → sign-in page with
  "assigned to another identity, your <claim> is <value>".

**Patterns to follow:** `SignIn` component, `Api` methods, existing Node
tests.

**Test scenarios:**
- Covers AE9. API: `claim(code)` posts `{claim_code}` to `/auth/v1/claim`.
- Covers AE9. Decision: whoami `{owner:false, claimed:false}` → claim form;
  `{owner:true}` → app; `{owner:false, owner_rule:{…}}` → mismatch message.
- Allowlist: `POST /auth/v1/claim` proxied; `GET /auth/v1/claim` and
  `/auth/v1/claim/x` refused.

**Verification:** Node UI tests and `web_ui` integration tests pass.

### U10. Documentation

**Goal:** describe both onboarding paths, the owner value format and the
risks.

**Requirements:** R3, R10, R15, R16, R17

**Dependencies:** U5, U6, U7, U8, U9

**Files:**
- Modify: `docs/install/kubernetes.md` ("Hand the instance over")
- Modify: `docs/operations/narsor-admin.md`
- Modify: `docs/operations/server.md`, `docs/operations/instance-chart.md`
- Modify: `docs/user/connecting.md`, `docs/user/cli.md`, `docs/user/tui.md`, `docs/user/web.md`
- Modify: `docs/operations/updates.md` (update order: gateway before servers for every-request)

**Approach:** write in English, ASD-STE style like the existing pages. State:
the value is the configured claim of the platform issuer; how a user finds
it (`auth whoami`); the claim must be in the access token and must be
verified by the issuer or not editable by the user (`sub` is the safe
default; `email` needs `email_verified`); every-request moves the instance
with the claim value; the owner settings are pinned for each instance and a
mode change needs `remove`/`add` (earlier tasks become unreachable);
`--claim-code` shows in `ps`; in narsor-web server mode the claim binds the
identity that started narsor-web.

**Test expectation:** none -- documentation only; `tests/integration/docs_links.rs` must still pass.

**Verification:** links check passes; each requirement R15-R16 has a
paragraph.

---

## System-Wide Impact

- **Interaction graph:** verifier (U1) → owner store (U3) → server gate,
  whoami, queue owner, status routes (U4) → gateway sleep/wake (U5) and
  admin list/claim-code (U6) → clients (U7-U9).
- **Error propagation:** a failed claim never deletes the stored login.
- **State lifecycle risks:** owner record gets a new optional field; old
  records load. A record bound by another rule stays on disk but does not
  count.
- **API surface parity:** CLI, TUI and web all use `whoami` + `claim`.
- **Integration coverage:** fake-issuer tests with extra claims prove the
  path from token to owner decision.
- **Unchanged invariants:** trusted mode; code path without a rule;
  `owner_subject`; `auth claim`; claim code changes at each restart.

---

## Risks & Dependencies

| Risk | Mitigation |
| --- | --- |
| The configured claim is not in the access token at some providers | Docs say how to check (`whoami` shows `your_value` empty); `whoami` prints that the claim is missing |
| Every-request moves the instance with a mutable claim | Default stays first binding; documented warning (R3) |
| An old gateway with a new server lets any valid token wake an every-request instance | Wake only — the server still refuses non-owners; docs ask to update the gateway first |
| Allowlisting the claim route in narsor-web widens its surface | Exact path, POST only; the claim binds only the forwarded token's identity |
| Rule-derived owner ref changes task scoping in every-request mode | Separate prefix; tests on queue owner and gate ref |

---

## Sources & References

- **Origin document:** [docs/brainstorms/2026-12-17-one-step-user-onboarding-requirements.md](../brainstorms/2026-12-17-one-step-user-onboarding-requirements.md)
- Related plans: `docs/plans/2026-12-16-001-feat-gateway-confidential-oidc-login-plan.md`
