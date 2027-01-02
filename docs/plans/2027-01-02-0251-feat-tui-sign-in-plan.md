---
title: Sign In from the TUI - Plan
type: feat
date: 2027-01-02
topic: tui-sign-in
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-brainstorm
execution: code
---

# Sign In from the TUI - Plan

## Goal Capsule

- **Objective:** A person whose login to the server is missing, expired or
  revoked signs in (and claims an unowned instance) without leaving the TUI,
  and then goes on working in the same view.
- **Means:** The TUI supplies its own prompt and `show` callbacks to the
  existing login flows of `narsor-cli auth login`; there is no second login
  implementation (KTD1, KTD6).
- **Product authority:** GitHub issue #323, with the scope confirmed by its
  author on 2027-01-02. The Product Contract wins on behaviour; the KTDs win on mechanism.
- **Open blockers:** None.
- **Execution profile:** One pull request, units U1–U7 in the order of the Sequencing section. No project rule asks for a split.
- **Stop conditions:** Stop and ask when a unit would change the login wire protocol, the login store format, or the stdout/stderr text of `narsor-cli auth login` (R18). Stop when a cause cannot be classified without a new server answer.
- **Who finishes:** `ce-work` implements and verifies locally; committing and the PR follow the repository rules in `AGENTS.md`.

## Product Contract

### Summary

The TUI gets a "not signed in" state and a sign-in screen. The sign-in screen
runs the browser, device-code and gateway login flows and the claim step. After
a sign-in the TUI connects without a restart.

### Problem Frame

Today an expired login looks the same as a server that is down: the header
shows `✖ no connection`, no attempt is scheduled, and every action that
changes state is blocked. The only way out is to quit, run
`narsor-cli auth login`, and start the TUI again. With no login at all, the TUI
does not open. The claim step of an unowned instance runs at the terminal
before the full screen.

### Actors

- A1. User — a person who runs `narsor` against a remote server and signs in
  with the instance's identity provider (the "user" role of
  `docs/install/kubernetes.md`).

### Requirements

**Sign-in state**

- R1. The header has a "not signed in" state, separate from `no connection`.
  It names the cause: `login missing`, `login expired or revoked`, or
  `token rejected`.
- R2. When a fixed token source supplies the token (`NARSOR_TOKEN`,
  `--token-file`/`NARSOR_TOKEN_FILE`, `--token-command`/`NARSOR_TOKEN_COMMAND`)
  and the server rejects it, the header names that source and the TUI offers
  no interactive sign-in.
- R3. While the TUI is not signed in, the actions that change state stay
  blocked, with the reason "not signed in".

**Entering the sign-in**

- R4. With a missing login, the TUI opens and shows the sign-in screen. It
  does not stop with a message on the command line.
- R5. When the login expires or is revoked while the TUI is open (a `401`
  that a refresh cannot fix), the TUI shows the sign-in screen. The current
  view, the selected task, drafts and forms stay.

**Sign-in flows**

- R6. The sign-in screen uses the login configuration that the instance
  publishes. Without one, it tells the user to run `narsor-cli auth login`
  with `--issuer` and `--client-id`.
- R7. Browser flow (authorization code with PKCE): the TUI opens the browser
  and shows the address as text, then waits for the result.
- R8. Device-code flow: the TUI shows the address and the code, then waits.
- R9. Gateway login: the TUI shows the address and has a field for the code
  that the gateway page shows.
- R10. The TUI selects the flow with the rules of the CLI: the device code
  on an SSH session without a display, when the issuer offers it. A key
  changes to the device code when the issuer offers it, the same as
  `--device`.
- R11. The login timeout is the one of the CLI (300 s).

**Claim step**

- R12. The claim step runs inside the TUI in all cases. The terminal claim
  before the full screen is removed.
- R13. After a sign-in on an instance without an owner, the TUI asks for the
  claim code in a field. A correct code makes the user the owner.
- R14. A person who does not own a claimed instance sees "you do not own this
  instance" and can sign in again with another account or quit.

**Cancel, failure, success**

- R15. Esc cancels the sign-in. The TUI stays "not signed in" and offers the
  sign-in again.
- R16. A timeout or an error of the sign-in shows the cause and offers a
  retry.
- R17. After a successful sign-in (and claim, when needed), the TUI connects
  without a restart, and the blocked actions become available.

**Shared code and docs**

- R18. The CLI and the TUI use the same login code. The sign-in functions
  give the text for the person to the caller, and they do not write to the
  terminal themselves. The output of `narsor-cli auth login` stays the same.
- R19. `docs/user/tui.md` and `docs/user/connecting.md` describe the sign-in
  and the claim in the TUI. The old descriptions ("prints the reason and does
  not open") are updated.

### Key Flows

- F1. Start without a login.
  **Trigger:** `narsor` with a remote server and no stored login.
  **Steps:** the TUI opens → header "not signed in: login missing" → sign-in
  screen → flow per R10 → claim per R13 when the instance has no owner →
  connect. **Covers R1, R4, R6–R13, R17.**
- F2. Login expires during work.
  **Trigger:** a request gets a `401` that a refresh cannot fix.
  **Steps:** header "not signed in: login expired or revoked" → sign-in
  screen over the current view → sign-in → connect; the view and drafts are
  as before. **Covers R1, R3, R5, R17.**
- F3. Cancel or fail.
  **Trigger:** Esc, a timeout, or an error during the sign-in.
  **Steps:** the TUI stays "not signed in"; the cause shows (for a timeout
  or an error); the sign-in and a retry are offered. **Covers R15, R16.**

### Acceptance Examples

- AE1. **Covers R1, R4.** Given no stored login, when the TUI starts, the
  process does not exit, the header shows "not signed in: login missing", and
  the sign-in screen is visible.
- AE2. **Covers R1, R5.** Given a TUI that is open, when a request gets a `401`
  that cannot be refreshed, the header shows "not signed in: login expired or
  revoked" (not `no connection`), the sign-in screen opens, and the view and
  drafts stay.
- AE3. **Covers R7, R8, R10.** Given an SSH session without a display and an
  issuer with a device endpoint, the screen shows the device address and
  code. In other conditions it shows the browser address as text and calls
  the opener.
- AE4. **Covers R9.** Given the gateway login, the screen shows the address,
  and a typed code completes the login.
- AE5. **Covers R15, R16.** Esc during the sign-in gives "not signed in" with
  the sign-in offered again. A timeout or an error shows the cause and offers
  a retry.
- AE6. **Covers R3, R17.** After a successful sign-in, the header shows `live`
  without a restart, and the actions that were blocked are allowed.
- AE7. **Covers R12–R14.** On an instance without an owner, the TUI asks for
  the claim code after the sign-in, and a correct code makes the user the
  owner and connects. On a claimed instance that the user does not own, the
  TUI shows the reason and the choices "sign in again" and "quit".
- AE8. **Covers R2.** Given a rejected token from `NARSOR_TOKEN` (or a token
  file or command), the header names that source and no interactive sign-in
  is offered.
- AE9. **Covers R18.** The output of `narsor-cli auth login` is unchanged;
  its existing tests pass.
- AE10. **Covers R19.** The two user documents describe the sign-in in the
  TUI, and the `docs_links` test passes.

### Key Decisions

- The claim step moves into the TUI in all cases; a non-owner sees the reason
  and can sign in again or quit.
  (session-settled: user-directed — chosen over keeping today's terminal claim
  before the full screen for a valid login at start, and over exiting the TUI
  to run `narsor-cli auth login`: one place for the claim, and no exit from
  the TUI.)
- One header text covers "expired" and "revoked": the provider answers
  `invalid_grant` for both, so the TUI cannot tell them apart.
  (session-settled: user-approved — proposed with the limit shown in place of
  separate "expired" and "revoked" texts from the issue.)
- The token file and the token command are treated like `NARSOR_TOKEN`: a
  rejected token names the source, and no interactive sign-in is offered.
  (session-settled: user-approved — proposed as the extension of the issue's
  `NARSOR_TOKEN` rule to every fixed source.)
- The TUI takes no login options; it uses the published configuration.
  (session-settled: user-approved — proposed in place of copying
  `--issuer`/`--client-id`/`--scope` into the TUI.)

### Scope Boundaries

**Out of scope**

- OIDC sign-in in the web UI (it takes a pasted token).
- Login options in the TUI (`--issuer`, `--client-id`, `--scope`,
  `--extra-param`, `--redirect-uri`).
- Sign-out from the TUI.
- Changes to the local daemon mode, which needs no sign-in.
- A new login implementation, or changes to the login wire protocol.

**Deferred to Follow-Up Work**

- Sign-out from the TUI, and the OIDC sign-in in the web UI (out of scope above).
- `narsor-web` still runs its claim step before it starts; moving it into the web UI is separate work.

**Considered and not built**

- A cap on claim-code attempts in the TUI. Each attempt is a deliberate key press, and `narsor-cli auth login` can be run again without a limit, so a cap adds no protection. Evidence that would change this: a server-side rate limit that the TUI must respect.
- A retry loop for a fixed token source. The periodic read (`tui.refresh_interval`) already re-reads a token file or command and returns to `live` when the new token works.

### Assumptions

- "The view the user had" is the in-memory state of the TUI (selected task,
  open screen, drafts, forms). It is not kept across a process restart.
- The browser opener is the one of the CLI (`xdg-open` or `open`). When it
  fails, the user opens the address that the screen shows.

### Outstanding Questions

The three questions deferred to planning are resolved in the Planning Contract:

- A `401` from the event stream and from a single request reach the state of R5 in the same way: KTD3 and KTD5.
- The sign-in functions give their text to the caller, and the CLI output stays the same: KTD1.
- The claim step is shared as a decision (`next_step`, `step_text`, one claim call); the terminal and the TUI each own their prompt: KTD7.

### Sources / Research

- GitHub issue #323.
- `crates/narsor-api-client/src/api/login/flows.rs` — `choose_flow`,
  `FlowEnvironment`, `authorization_code_login`, `device_login`.
- `crates/narsor-api-client/src/api/login/gateway.rs` — `gateway_login`,
  `CodePrompt`.
- `src/cli/remote.rs` — `login_with_prompt`, `public_client_sign_in`,
  `gateway_sign_in`, `claim_step`, `claim_before_tui`.
- `src/cli/commands/tui.rs` — the claim before the full screen.
- `crates/narsor-api-client/src/api/connect.rs` — the "no token" stop.
- `src/tui/connection.rs` — the link states of the header.
- `crates/narsor-api-client/src/api/token.rs` — `TokenSource::Login` re-reads the login file on every request, so a client made before the sign-in works after it (KTD4).
- `crates/narsor-shared/src/api_error.rs` — `ClientError`; today a missing or expired login is only `Credential(String)` (KTD3).
- `src/tui/task_app/mod.rs` — `mark_failure`, `on_stream`, `note_transport`, `EventFeed::ensure_open`; the refresh apply clears `stream_ended`, which reopens the stream.
- `docs/solutions/design-patterns/tui-modal-confirmation-keyboard-contract.md` — a modal window takes every key, shows only its keys, and is drawn on the too-small path too (KTD6).
- `docs/solutions/conventions/tui-content-never-touches-a-frame-2026-12-26.md` — a new framed window uses `Styles::padded` and `Block::inner`.
- `docs/solutions/design-patterns/tui-bracketed-paste-into-text-fields-2026-10-18.md` — a paste goes to the field being typed in.

**Product Contract preservation:** restructured, no scope change: R1–R19, the flows, AE1–AE10 and the Key Decisions are unchanged. The Outstanding Questions now point to the KTDs that resolve them, and Scope Boundaries gained the follow-up and considered-not-built lists.

---

## Planning Contract

### Key Technical Decisions

- KTD1. **The login functions report through a notice, and the CLI renders today's text from it.** A new `SignInNotice` value (browser address, device address and code, gateway address) goes to a `notify` callback that `login_with_prompt`, `public_client_sign_in` and `gateway_sign_in` take in place of their `eprintln!` calls. The browser notice carries whether the issuer offers a device code and whether the session is SSH without a display. A new `src/cli/sign_in_text.rs` (the repository's `*_text.rs` pattern) turns a notice into the exact lines the CLI prints today, and the CLI's `notify` writes them to stderr. `TerminalPrompt::ask` keeps its own text: it is the CLI's `CodePrompt`, not one of the three functions. Governs R18.
- KTD2. **`login_with_prompt` returns a typed error with one extra case: no published login configuration.** The TUI must show R6's text, which differs from the CLI's `pass --issuer and --client-id`. A `SignInError` with `NotPublished` and `Failed(CliError)` converts into the same `CliError` the CLI gives today (same message, same usage exit code). Rejected: a second `fetch_client_config` in the TUI before the login, which doubles a request and can disagree with the one the login makes.
- KTD3. **A login that needs a new sign-in is its own `ClientError` variant.** `ClientError::LoginNeeded { missing: bool, detail }` in `narsor-shared`, produced in `token.rs` from `LoginError::NeedsLogin` (expired or revoked) and from a new `LoginError::Missing` (no login file). Its `Display` is the current `no usable API token: {detail}` and `LoginError::Missing` displays the current "there is no login in …" text, so no CLI message changes. `error_kind` keeps `credential`. The two exhaustive matches that list `Credential(_)` (`crates/narsor-controller-runtime/src/controller.rs`, `src/cli/commands/daemon_access.rs`) add the variant to the same arm. Rejected: reading the login file in the TUI to guess the cause, which cannot tell an unreachable token endpoint (`LoginError::Issuer`, a transport problem) from an expired login.
- KTD4. **The TUI keeps one `ApiClient` for the whole session.** For a remote server without any token source, `src/cli/commands/tui.rs` makes the client over `TokenSource::Login(<login path of the server>)` although the file does not exist yet. The first request fails with `LoginNeeded { missing: true }`. A sign-in writes that file, and the same client (and the catalogue client built over it) works at the next request. `crate::api::connect` stays as it is, so CLI commands keep their `no token for …` message. Without a login directory (no `HOME` or `XDG_CACHE_HOME`) the TUI stops with today's message.
- KTD5. **The connection gets a `SignedOut(SignInCause)` state, and one classifier feeds it.** `SignInCause` is `LoginMissing`, `LoginExpired`, `TokenRejected(TokenOrigin)`, `NotOwner` or `Unclaimed`. `TokenOrigin` is the stored login or a fixed source; a fixed source is `NARSOR_TOKEN`, `--token-file/NARSOR_TOKEN_FILE` or `--token-command/NARSOR_TOKEN_COMMAND`, known from `ServerTarget.token` when the TUI starts. The classifier maps an error and the credential source to a cause:

  | Error | Stored login | Fixed source | Local daemon |
  | --- | --- | --- | --- |
  | `LoginNeeded { missing: true }` | `LoginMissing` | — | — |
  | `LoginNeeded { missing: false }` | `LoginExpired` | — | — |
  | `Unauthorized` | `TokenRejected(stored login)` | `TokenRejected(source)` | none (unchanged) |
  | `Credential(_)` | none (unchanged) | none (unchanged) | none (unchanged) |
  | `Forbidden` while `SignedOut(NotOwner)` or `SignedOut(Unclaimed)` | keeps that state | keeps that state | — |

  An expired or revoked stored login never reaches the TUI as `Unauthorized`: after a `401`, `ApiClient::send` refreshes, and a dead refresh token gives `LoginNeeded { missing: false }`. So `Unauthorized` with a stored login means the server refused a fresh token (for example a wrong audience), which a new sign-in does not fix: it is R1's `token rejected`. A `Credential` error from a fixed source is a token file or command that gave no token; the server rejected nothing, so R2 does not apply and today's handling stays. The `Forbidden` row keeps the owner phases on screen while the periodic read (`tui.refresh_interval`) keeps getting `403` from the owner gate.

  `mark_failure`, the non-transport branch of `on_stream` and `note_transport` ask the classifier first. A classified failure sets `SignedOut`, ends the stream, and adds no notification: the header carries it. A successful read still sets `live`. Header texts: `✖ not signed in: login missing`, `✖ not signed in: login expired or revoked`, `✖ not signed in: token rejected` (stored login), `✖ not signed in: token rejected (NARSOR_TOKEN)` (the fixed source named), `✖ not the owner of this instance`, `✖ no owner yet: claim code needed`. The mutation gate gives `<header text without the icon>: an action that changes state is blocked`, for example `not signed in: login missing: an action that changes state is blocked` (R3) and `not the owner of this instance: an action that changes state is blocked`.
- KTD6. **The sign-in screen is a modal window in its own slot, with a job that talks to it over channels.** `TaskApp` gets `sign_in: Option<SignInScreen>` apart from `overlay`, so an open comment form or action panel stays under it (R5). While it is shown it takes every key and paste and the bar shows only its keys. The login runs as one spawned task that calls `login_with_prompt` with a `notify` that sends `SignInNotice` over an unbounded channel, and with a `CodePrompt` that sends a code request and waits on a oneshot answer. The loop in `src/tui/mod.rs` selects on that channel. Esc aborts the task: the loopback listener and the device polling end with it. The job's `open` is the CLI's `open_browser` (stdio to null, so the full screen is safe). The device key `d` restarts the job with `device: true`, as `--device` does. It is offered only in the Browser phase, which has no text field: for the public client when the browser notice says the issuer offers a device code, and for the gateway's browser address always, where `device: true` means the typed code (`CodeDelivery::choose`). The GatewayCode phase has a text field and no device key. The screen writes its own hint (`d  enter a code instead`, `d  use a device code`), not the CLI's `start again with --device`. The rejected alternative was the `Background` job map: it gives one outcome at the end and cannot carry a notice or a question during the login.
- KTD7. **The claim step is shared as a decision; each surface owns its input.** The TUI uses `next_step` and `step_text` from `src/cli/remote.rs` and a shared claim call (today's `send_claim`, made `pub(crate)` with a typed result: accepted, refused, trusted mode). The CLI keeps `claim_step` and `TerminalPrompt` unchanged. `claim_before_tui` is removed. Governs R12–R14.
- KTD8. **The owner check runs inside the TUI before the first read of a remote server.** After the first draw, a remote TUI asks `whoami` as a job. An owner starts the reads as today. A non-owner or an unclaimed instance opens the sign-in screen at its claim phase or its not-owner phase. A `LoginNeeded` or a `401` opens it at the start phase. A transport error starts the reads as today (the same rule as `claim_before_tui`). After a sign-in, the `LoginSummary` of `login_with_prompt` is the owner check; no second `whoami` runs.
- KTD9. **The screen opens by itself once per loss of the login.** It opens at start with a missing login and when the state changes from signed in to `SignedOut(LoginMissing)` or `SignedOut(LoginExpired)`. It does not open by itself for `TokenRejected` with a stored login, because a new sign-in usually gets the same refusal; `L` still opens it. After Esc the sign-in stays offered (R15): the header says not signed in and the bar shows `L  sign in`. After Esc, later failed reads (the periodic refresh keeps failing) do not open it again; `L` opens it. `L` is a new global key, not taken in a text field. With a fixed source, `L` shows a notice that names the source and opens nothing (R2).

### High-Level Technical Design

The sign-in screen's phases and keys:

```mermaid
stateDiagram-v2
    [*] --> Offer: login missing or lost (KTD9)
    Offer --> Starting: Enter or L
    Starting --> Browser: browser notice
    Starting --> Device: device notice
    Starting --> GatewayCode: code request (typed gateway code)
    Starting --> Failed: error or no published configuration
    Browser --> Starting: d (device code offered)
    Browser --> Connected: login done, owner
    Device --> Connected: login done, owner
    GatewayCode --> GatewayCode: wrong code ("This is not the code…")
    GatewayCode --> Connected: login done, owner
    Browser --> Claim: login done, no owner yet
    Device --> Claim: login done, no owner yet
    GatewayCode --> Claim: login done, no owner yet
    Browser --> NotOwner: owned by another or assigned to another
    Claim --> Claim: refused code
    Claim --> Connected: accepted code
    Claim --> NotOwner: Esc (not claimed)
    NotOwner --> Starting: Enter (sign in again)
    Failed --> Starting: Enter (retry)
    Browser --> Dismissed: Esc (job aborted)
    Device --> Dismissed: Esc
    GatewayCode --> Dismissed: Esc
    Failed --> Dismissed: Esc
    Offer --> Dismissed: Esc
    Starting --> Dismissed: Esc (job aborted)
    NotOwner --> Dismissed: Esc (header stays not the owner, actions blocked)
    Dismissed --> Offer: L
    Connected --> [*]: header connecting, then live
```

Device and GatewayCode also go to NotOwner on the same summaries as Browser; the diagram shows one edge to keep it readable. `q` on the non-text phases (Offer, Browser, Device, Failed, NotOwner) opens the view menu on Quit, as everywhere.

How a lost login reaches the screen, from any request:

```mermaid
sequenceDiagram
    participant R as read, mutation or event stream
    participant C as ApiClient (TokenSource::Login)
    participant A as TaskApp
    participant S as sign-in job
    R->>C: request
    C-->>R: 401, refresh fails: LoginNeeded { missing: false }
    R->>A: mark_failure / on_stream / note_transport
    A->>A: classifier: SignedOut(LoginExpired), stream ended
    A->>A: open sign-in screen (first loss only)
    A->>S: spawn login_with_prompt(notify, prompt)
    S-->>A: SignInNotice over the channel
    S->>S: save_login (same file as the client reads)
    S-->>A: LoginSummary (owner?)
    A->>A: Connecting, start_refresh; refresh clears stream_ended
    A->>C: next reads use the new token
```

### Assumptions

- The TUI shows two extra header texts for the owner phases (`not the owner of this instance`, `no owner yet: claim code needed`). R1 names three causes for "not signed in"; a non-owner is signed in, so reusing "not signed in" would be wrong. Not taken: `no connection` (today's text, which R1 exists to replace).
- Esc on the claim field leads to the not-owner phase with "Not claimed" and the choices enter the code again, sign in again, and quit. Not taken: closing the screen, which would leave an unclaimed instance with no visible way back except `L`.
- The claim-code field is masked, as the CLI's hidden prompt is; the gateway code is shown, as the CLI shows it. The screen draws its own one-line field over `TextBuffer` (`src/tui/form/buffer.rs`) because the form engine has no masked field. Not taken: a masked field type in the form engine, which no other form needs.
- The TUI takes any number of claim codes (see Considered and not built). The CLI keeps its three attempts.
- The screen shows URLs and codes as plain text with unsafe characters removed (`without_unsafe_chars`), not as OSC 8 links. The login module already strips control characters from provider texts.
- "No published configuration" offers Enter as "check again" (the owner check of KTD8), so a user who ran `narsor-cli auth login --issuer … --client-id …` in another terminal continues without a restart. Not taken: only the message, which would force a restart.
- A mutation refused with `401` keeps its form or draft the way any refused send does today; the plan adds no draft handling. U4 verifies it with one test.
- Pipeline run without a person: no `awaiting_input` was needed. The decisions that touch a contract (KTD2, KTD3) are internal Rust types of the workspace, not a wire or file format, and keep every CLI message.

### Sequencing

U1 and U2 are independent. U3 needs U2. U6 needs U2. U4 needs U1, U3 and U6. U5 needs U4. U7 comes last.

```mermaid
flowchart LR
    U1 --> U4
    U2 --> U3 --> U4
    U2 --> U6 --> U4
    U4 --> U5 --> U7
```

### System-Wide Impact

- **Auth boundary:** no new credential path. The TUI writes the same login file, with the same mode and lock, through `save_login`. Tokens never reach the screen or the problem log; `TokenSet` and `TokenSource` keep their redacting `Debug`.
- **Other clients of `ClientError`:** the controller runtime and the daemon access command add the new variant to their existing `Credential(_)` arm, so their behaviour does not change.
- **Terminal safety:** the opener runs with stdio to null. A login job that is still running when the TUI ends is aborted with the app, which closes the loopback listener.

### Risks

| Risk | Mitigation |
| --- | --- |
| The CLI text drifts during the move to notices (R18). | U1 starts with a characterization test of every current stderr text, written before the refactor. |
| Periodic reads keep failing while signed out and spam the bar or reopen the screen. | KTD5 adds no notification for classified failures; KTD9 opens the screen once per loss. U3 and U4 test both. |
| A failed refresh because the token endpoint is unreachable reads as "expired". | KTD3 maps only `NeedsLogin` and `Missing` to `LoginNeeded`; other login errors stay `Credential`, which the classifier leaves unchanged. |

---

## Implementation Units

### U1. Sign-in notices out of the login functions

- **Goal:** `login_with_prompt`, `public_client_sign_in` and `gateway_sign_in` write nothing to the terminal; the CLI prints the same lines from the notices.
- **Requirements:** R18, AE9; KTD1, KTD2.
- **Dependencies:** none.
- **Files:** `src/cli/sign_in_text.rs` (new), `src/cli/mod.rs`, `src/cli/remote.rs`, `tests/integration/auth_login.rs`, `tests/integration/gateway_login.rs`.
- **Approach:**
  1. Write the characterization test of the current texts first, from the `eprintln!` strings in `remote.rs`.
  2. Add `SignInNotice` and its terminal rendering in `sign_in_text.rs`.
  3. Add a `notify` parameter to the three functions and replace each `eprintln!` with a notice.
  4. Make `login_with_prompt` return `SignInError` (KTD2) and convert it to `CliError` in `login_command` and `login`.
  5. The CLI callers (`login_command`, `login`) pass a `notify` that writes `terminal_text` to stderr.
- **Execution note:** Characterization first: the text test passes on the current strings before any signature changes.
- **Patterns to follow:** `src/cli/task_text.rs`, `src/cli/egress_text.rs` (pure text functions with table tests).
- **Test scenarios:**
  - `src/cli/sign_in_text.rs` `terminal_text_is_what_auth_login_printed` (table): the browser notice without SSH gives `Open this URL to sign in:\n<url>`; with SSH and no display it adds the `--redirect-uri … ssh -L 8400:127.0.0.1:8400` paragraph; a device notice with a complete URI gives `Open <complete> to sign in, or open <uri> and enter the code <code>.`; without it, `Open <uri> and enter the code <code> to sign in.`; the gateway notice gives the `If the browser is on another computer, start again with --device.` text. Covers AE9.
  - `tests/integration/auth_login.rs` `login_reports_the_browser_address_through_the_notice`: `login_with_prompt` against `FakeIssuer` and `narsor_server(publish: true)` calls `notify` once with the browser notice whose URL is the one `open` got, and `device_offered` matches the issuer's metadata.
  - `tests/integration/auth_login.rs` `login_without_published_config_needs_issuer_and_client_id` (existing, updated): the error is `SignInError::NotPublished`, and its `CliError` message is the current text.
  - The existing tests of `auth_login.rs` and `gateway_login.rs` pass with a no-op `notify`. Covers AE9.
- **Verification:** `narsor-cli auth login` prints the same stderr lines as before; no `eprintln!` remains in the three functions.

### U2. A typed "login needed" client error

- **Goal:** A client over the login store reports a missing login and an expired or revoked login as `ClientError::LoginNeeded`, with unchanged message text.
- **Requirements:** R1, R5 (enabling); KTD3.
- **Dependencies:** none.
- **Files:** `crates/narsor-shared/src/api_error.rs`, `crates/narsor-api-client/src/api/login/mod.rs`, `crates/narsor-api-client/src/api/login/store.rs`, `crates/narsor-api-client/src/api/token.rs`, `crates/narsor-api-client/src/api/client.rs`, `crates/narsor-controller-runtime/src/controller.rs`, `src/cli/commands/daemon_access.rs`, `tests/integration/auth_login.rs`.
- **Approach:**
  1. Add `LoginError::Missing { path }` and return it from `load_existing`; its `Display` is today's text for that case.
  2. Add `ClientError::LoginNeeded { missing, detail }`; `Display` as `Credential`.
  3. In `TokenSource::read` and `TokenCell::refresh` for `Login`, map `Missing` and `NeedsLogin` to `LoginNeeded`; every other login error stays `Credential`.
  4. Add the variant to `error_kind` (`credential`) and to the two matches that list `Credential(_)`.
- **Patterns to follow:** the redaction rules in `token.rs` (no token in any error).
- **Test scenarios:**
  - `tests/integration/auth_login.rs` `a_client_over_the_login_store_says_why_a_sign_in_is_needed` (table): no login file gives `LoginNeeded { missing: true }`; a login whose refresh the `FakeIssuer` answers with `invalid_grant` gives `LoginNeeded { missing: false }`; both `to_string()` values equal the current `no usable API token: …` texts.
  - `tests/integration/auth_login.rs` `an_unreachable_token_endpoint_is_not_a_lost_login`: an expired access token with a token endpoint that refuses the connection gives `Credential`, not `LoginNeeded`.
- **Verification:** The CLI messages for a missing or revoked login are the same; the workspace builds with the new variant in every exhaustive match.

### U3. The "not signed in" state in the header

- **Goal:** The header and the mutation gate show the sign-in cause, separate from `no connection`, for every request path.
- **Requirements:** R1, R2, R3, AE2 (header part), AE8; KTD5.
- **Dependencies:** U2.
- **Files:** `src/tui/connection.rs`, `src/tui/task_app/sign_in.rs` (new: `SignInCause`, `FixedSource`, `CredentialSource`, the classifier), `src/tui/task_app/mod.rs`.
- **Approach:**
  1. Add `LinkState::SignedOut(SignInCause)`, its status text and its gate reason in `connection.rs`.
  2. Add `CredentialSource` (stored login with its path, fixed source, local daemon) to `TaskApp`, set once at start (U6 supplies it).
  3. Call the classifier first in `mark_failure`, the non-transport branch of `on_stream` and `note_transport`.
  4. On a classified failure: set `SignedOut`, set `stream_ended`, add no notification.
- **Patterns to follow:** the existing `Waking` state and its test in `connection.rs`.
- **Test scenarios:**
  - `src/tui/connection.rs` `signed_out_names_its_cause_and_blocks_mutations` (table over the five causes, with the stored login and the three fixed sources for `TokenRejected`): the icon is `✖`, the text is the KTD5 text (for example `not signed in: token rejected (--token-file/NARSOR_TOKEN_FILE)`), the role is `Problem`, and the gate reason is that text followed by `: an action that changes state is blocked` (so the owner causes never say `not signed in`). Covers AE8.
  - `src/tui/task_app/sign_in.rs` `classifier_maps_errors_by_credential_source` (table, the KTD5 table as rows): includes the unchanged rows (`Credential` with a stored login or a fixed source, `Unauthorized` on the local daemon give no cause), `Unauthorized` with a stored login giving `TokenRejected(stored login)`, and `Forbidden` keeping `NotOwner` and `Unclaimed`.
  - `src/tui/task_app/mod.rs` tests `a_lost_login_on_the_event_stream_is_not_no_connection`: a live app with a stored-login source takes `Some(Err(LoginNeeded { missing: false }))` from the stream; the header says `not signed in: login expired or revoked`, `stream_ended()` is true, and no `event stream ended` notification is shown. Covers AE2.
  - Same module, `a_transport_failure_while_signed_in_still_retries`: an `Unavailable` error after data keeps the `retrying (…)` state.
  - Same module, `a_good_read_after_a_rejected_token_file_is_live_again`: a `TokenRejected` app takes a successful list read and shows `live`.
- **Verification:** No path that gets a `401` from a remote server with a stored login shows `no connection`.

### U6. A TUI client without a login

- **Goal:** `narsor` with a remote server and no token source opens the full screen.
- **Requirements:** R4, AE1; KTD4.
- **Dependencies:** U2.
- **Files:** `src/cli/commands/tui.rs`, `src/tui/mod.rs` (`run` takes the `CredentialSource`), `tests/integration/auth_login.rs`.
- **Approach:**
  1. In `tui.rs`, for a remote target: use `choose_token_source`; when it gives nothing, use `TokenSource::Login(login_path(dir, server))`.
  2. Derive `CredentialSource` from `ServerTarget.token` (Static → `NARSOR_TOKEN`, File, Command) or the login path, and pass it to `tui::run`.
  3. The local daemon path keeps `crate::api::connect`.
- **Test scenarios:**
  - `tests/integration/auth_login.rs` `a_tui_client_without_a_login_needs_a_sign_in_and_then_works`: the client that `tui.rs` builds (through an extracted function) for a server with no login fails its first `whoami` with `LoginNeeded { missing: true }`; after `save_login` of a valid login at that path, the same client's `whoami` succeeds. Covers AE1 (client part) and AE6 (no restart).
- **Verification:** `narsor --server <url>` with no login opens the screen; `narsor-cli task list --server <url>` with no login prints the unchanged `no token for …` message.

### U4. The sign-in screen and its job

- **Goal:** The TUI shows the sign-in screen, runs the browser, device-code and gateway flows, and connects without a restart.
- **Requirements:** R4–R11, R15–R17, AE1, AE2 (screen part), AE3, AE4, AE5, AE6; KTD6, KTD8, KTD9.
- **Dependencies:** U1, U3, U6.
- **Files:** `src/tui/task_app/sign_in.rs`, `src/tui/task_app/mod.rs`, `src/tui/task_app/layout.rs`, `src/tui/keymap.rs`, `src/tui/mod.rs`, `tests/integration/tui_sign_in.rs` (new), `tests/integration/main.rs`, `tests/integration/oidc_issuer_support.rs` (the `narsor_server` and `claim_server` helpers move here from `auth_login.rs` so both test files use them; the single integration crate rule of `docs/solutions/conventions/single-integration-test-crate-and-lean-target-2026-11-01.md` applies).
- **Approach:**
  1. Add `SignInScreen` with the phases of the High-Level Technical Design and the key handling of each phase.
  2. Add the job (KTD6): spawn, notice channel, `CodePrompt` over a oneshot, abort on Esc and when the app drops.
  3. Select on the notice channel in the loop of `src/tui/mod.rs`; run the owner check of KTD8 in place of the immediate first read for a remote server.
  4. Add the modal routing in `on_key_inner` and `on_paste`, before the view menu.
  5. Render the window with `Styles::padded`, on the normal path and on the too-small path; the bar shows only the phase's keys.
  6. Add `L` (`Action::SignIn`, `Context::Global`) to the keymap and its help text.
  7. On success: set `Connecting`, then `start_refresh`, `start_usage_if_due` and `start_catalogue`.
- **Patterns to follow:** `Overlay::Confirm` routing and the quit confirmation (modal contract); `background.rs` for abort on drop; `help_window.rs` for a centred window.
- **Test scenarios:**
  - `src/tui/task_app/sign_in.rs` `a_missing_login_opens_the_screen_at_start`: an app with a stored-login source whose owner check answers `LoginNeeded { missing: true }` shows the screen in Offer, and the header says `not signed in: login missing`. Covers AE1.
  - Same module, `the_screen_opens_over_the_view_and_keeps_the_draft`: an app with a comment form holding text takes a lost-login failure; the screen opens; Esc closes it; the comment form and its text are still there. Covers AE2.
  - Same module, `each_notice_shows_its_address` (table): a browser notice shows the URL text and the `d` hint only when `device_offered` is true; a device notice shows the address and the code; a gateway code request shows the address and an empty code field. Covers AE3, AE4 (screen part).
  - Same module, `a_typed_gateway_code_goes_to_the_login`: in GatewayCode, typed text and Enter resolve the pending oneshot with that text; a second request with `again` shows `This is not the code. Compare it with the page and try again.`
  - Same module, `esc_cancels_and_the_screen_stays_closed_until_l`: Esc aborts the job (its abort handle is finished), the header still says not signed in, a later failed read does not reopen the screen, and `L` opens it in Offer. Esc in Offer, Starting and NotOwner closes the screen the same way (Starting also aborts the job). Covers AE5.
  - Same module, `a_failed_login_shows_the_cause_and_retries` (table): a job that ends with the login timeout shows its message `The login was not finished in time.` (the `Failed` text); `NotPublished` shows the R6 text naming `narsor-cli auth login --issuer … --client-id …`; Enter starts a new job. Covers AE5.
  - Same module, `a_fixed_token_source_offers_no_sign_in`: with `TokenRejected(NARSOR_TOKEN)`, no screen opens and `L` only shows a notice naming `NARSOR_TOKEN`. Covers AE8.
  - Same module, `a_refused_mutation_keeps_its_form`: a new-task form sent while the client answers `401` leaves the form with its values, and the header says not signed in.
  - `src/tui/task_app/layout.rs` test `the_sign_in_window_is_drawn_on_a_too_small_terminal`: a 20×6 buffer with the screen open contains its title and the bar shows only its keys.
  - `tests/integration/tui_sign_in.rs` `a_device_code_sign_in_connects_without_a_restart`: an app over a client with no login, a `FakeIssuer` with a device endpoint and `narsor_server(publish: true, accept: true)`, with `FlowEnvironment { ssh_session: true, display: false }`; the job shows the device notice with the fake's user code; after the fake approves, the app state is Connecting and the next list read makes it `live`; a mutation is then allowed. Covers AE3, AE6.
  - `tests/integration/tui_sign_in.rs` `a_typed_gateway_code_completes_the_sign_in`: with the `gateway_login.rs` platform and no display, the screen shows the gateway address; the code that the gateway page gives, typed into the field, completes the login and the header becomes `live`. Covers AE4.
- **Verification:** AE1–AE6 hold by hand against a local server with a fake issuer: start without a login, cancel, retry, sign in, and act.

### U5. The claim step inside the TUI

- **Goal:** The claim and the not-owner reason run in the sign-in screen; the terminal claim before the full screen is gone.
- **Requirements:** R12, R13, R14, AE7; KTD7, KTD8.
- **Dependencies:** U4.
- **Files:** `src/cli/remote.rs`, `src/cli/commands/tui.rs`, `src/tui/task_app/sign_in.rs`, `tests/integration/auth_login.rs`, `tests/integration/tui_sign_in.rs`.
- **Approach:**
  1. Remove `claim_before_tui` and its call in `tui.rs`.
  2. Make the claim call `pub(crate)` with a typed result.
  3. Map `next_step(summary, CodeSource::Terminal)` to phases: `Owner` connects; `AskForCode` opens Claim; `OwnedByAnother` and `AssignedToAnother` open NotOwner with `you do not own this instance` and the `step_text` lines.
  4. In Claim: Enter sends the masked code; a refused code shows `This is not the claim code. Try again.`; an accepted code connects.
- **Patterns to follow:** `claim_step` in `remote.rs` for the texts; `tests/integration/auth_login.rs` `claim_server` for the fake ownership.
- **Test scenarios:**
  - `src/tui/task_app/sign_in.rs` `the_owner_check_picks_the_phase` (table over `LoginSummary` values): owner gives Connected; unclaimed gives Claim and the header `no owner yet: claim code needed`; claimed by another gives NotOwner with `This instance is owned by another identity.`; an owner rule gives NotOwner with the `Owner claim: <claim> = <value>` line. Covers AE7.
  - Same module, `a_refused_claim_code_asks_again_and_esc_gives_not_claimed`: a refused answer keeps Claim with the retry text and an empty field; Esc leads to NotOwner with "Not claimed" and the three choices.
  - Same module, `sign_in_again_from_not_owner_starts_a_new_login`: Enter in NotOwner starts a job; `q` opens the view menu on Quit. Covers AE7.
  - `tests/integration/tui_sign_in.rs` `a_correct_claim_code_makes_the_tui_user_the_owner`: with the `claim_server` fake (unclaimed), a sign-in leads to Claim; the right code gives ownership on the fake and the header becomes `live`. Covers AE7.
  - The existing claim tests in `tests/integration/auth_login.rs` (`a_claim_code_on_stdin_makes_the_login_the_owner`, `a_refused_claim_code_keeps_the_login_and_fails_the_command`, `the_claim_step_sends_no_code_when_it_cannot_or_need_not_claim`) pass unchanged.
- **Verification:** `narsor` on an unclaimed instance opens the full screen and asks for the code there; nothing is asked on the plain terminal first.

### U7. User documentation

- **Goal:** The user and operator documents describe the sign-in and the claim in the TUI; old descriptions are updated.
- **Requirements:** R19, AE10.
- **Dependencies:** U5.
- **Files:** `docs/user/tui.md`, `docs/user/connecting.md`, `docs/operations/oidc-login.md`, `docs/dev/components.md`.
- **Approach:** Follow `docs/dev/writing-docs.md`: the TUI sign-in lives in one place (`docs/user/tui.md`), other pages link to it.
  1. `docs/user/tui.md`: replace the paragraph "Before the full screen opens, … prints the reason and does not open" with a short "Sign in" section: when the screen opens, the three flows and their keys (`Enter`, `d`, `Esc`, `L`), the claim field, the not-owner choices, and the fixed-source case. Add the new header states to the "Connection" section as a table.
  2. `docs/user/connecting.md`: change "`narsor` (the TUI) and `narsor-web` do the same before they open…" so that only `narsor-web` claims before it opens, and the TUI asks inside its screen, with a link to the TUI section.
  3. `docs/operations/oidc-login.md`: the troubleshooting row for `invalid_grant` on refresh adds "or press `L` in the TUI".
  4. `docs/dev/components.md`: the row `narsor-cli` → `narsor-gateway` (login host) names `narsor` as a caller too.
- **Test scenarios:** Test expectation: none beyond `tests/integration/docs_links.rs` — documentation only; the links test catches a broken anchor to the new TUI section.
- **Verification:** `grep -rn "does not open" docs/user docs/operations` finds no description of the TUI claim; `docs_links` passes. Covers AE10.

---

## Verification Contract

| Check | Command | Proves |
| --- | --- | --- |
| Whole workspace | `cargo test --workspace` | Every unit and the existing `auth login` tests (AE9). |
| Login and TUI sign-in | `cargo test --test integration -- auth_login gateway_login tui_sign_in` | U1, U2, U4, U5, U6 end to end with the fake issuer and the gateway platform. |
| Documentation links | `cargo test --test integration -- docs_links` | U7 (AE10). |
| Build of the binaries | `cargo build --workspace --bins` | The `narsor` and `narsor-cli` binaries build next to each other. |

No `#[ignore]`d test is needed: every new test uses the fake issuer and in-process servers.

## Definition of Done

- AE1–AE10 hold, each through the test that names it (`Covers AE<N>.`).
- `cargo test --workspace` passes.
- No `eprintln!` remains in `login_with_prompt`, `public_client_sign_in` or `gateway_sign_in`; `claim_before_tui` is gone.
- The CLI messages for a missing token, a missing login and a revoked login are byte-for-byte the same as before.
- The four documents of U7 are updated, and no document still says that the TUI claims before the full screen or does not open.
- Code from abandoned attempts is removed from the diff.
