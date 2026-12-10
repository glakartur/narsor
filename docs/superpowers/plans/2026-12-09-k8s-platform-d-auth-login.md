# K8s platform, plan D: `narsor-cli auth login` — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A user who knows only the instance URL runs `narsor-cli auth login`,
signs in with the company identity provider, and from then on `narsor-cli`,
the TUI `narsor` and `narsor-web` find a fresh access token without a token
helper.

**Architecture:** The server publishes its public OIDC client settings on an
unauthenticated `GET /auth/v1/client-config`. A small, provider-neutral OIDC
client in `narsor-api-client` (discovery, PKCE with a loopback redirect,
device code when discovery lists it, refresh) writes one `0600` token file
per server URL in the user's cache directory. A new `TokenSource::Login`
reads that file, refreshes it under a file lock before it expires, and is
the default source when no `--token-file`, `--token-command` or
`NARSOR_TOKEN` is given. Provider differences are configuration only:
scopes and extra authorization parameters.

**Tech Stack:** Rust 2021; `reqwest` 0.13 (rustls), `sha2` 0.11, `base64`
0.23, `serde`, `chrono`, `tokio` (all already in `narsor-api-client`);
`axum` 0.8 and `tower` for tests (already workspace dev-dependencies);
`std::fs::File::try_lock` (stable Rust, toolchain 1.100); `rand` 0.10
(already used by `narsor-runner`). **No new crate enters `Cargo.lock`**
(no `oauth2`, `openidconnect`, `webbrowser`, `dirs`).

**Spec:** `docs/superpowers/specs/2026-12-08-k8s-multi-user-platform-design.md`
(section "Part 3 — `narsor-cli auth login`", "Principle: universal and
configurable", decision "One OIDC client for the whole platform"). Plan D of
six (A images, B internal listener + charts, C `narsor-admin` + bootstrap
enrollment, D auth login, E image build + harness profile, F gateway + sleep).

**Depends on:**
- Plan B, only for Task 7: chart `deploy/helm/narsor-instance/` with values
  `oidc.issuer`, `oidc.audience`, and the public listener (`server.bind`,
  port `public` 8080) where `/auth/v1/*` is served. Tasks 1–6 do not depend
  on plan B: today's single listener is the public one.
- Plan C (no code here): `~/.config/narsor/admin.yaml` should hold the four
  client values of Task 1 once and pass them to every instance as the chart
  values Task 7 adds. Plan C owns that wiring.

## Global Constraints

- Everything in English (AGENTS.md); person-facing texts in English.
  Commit format `<gitmoji> [NARSOR] <type>(<scope>): <summary>`; commit
  steps run only when Artur asked for commits in this execution, otherwise
  stage only.
- Universal: no identity provider is assumed. Entra ID, Auth0, CAS and
  Keycloak differ **only** in the values of Task 1's settings; no code path
  names a provider.
- Contract names (cross-plan): endpoint `GET /auth/v1/client-config`,
  unauthenticated, on the public listener, answers
  `{issuer, client_id, scopes: [..], extra_params: {..}}` (plus the
  optional `redirect_uri`, see Task 1); settings `server.oidc.client_id`,
  `server.oidc.client_scopes`, `server.oidc.client_extra_params`.
- The OIDC client is a **public** client: no client secret anywhere.
- PKCE method `S256` only; `state` (32 random bytes, base64url) on every
  authorization request; device code only when the issuer's discovery
  document lists `device_authorization_endpoint`.
- The token file is mode `0600` in a directory of mode `0700`; it is never
  printed, logged or shown in `Debug` (as `TokenSource` does today,
  `crates/narsor-api-client/src/api/token.rs:43-51`).
- The issuer URL must be `https://`; `http://` only for a loopback host
  (same rule as the server, `crates/narsor-engine/src/auth/settings.rs`
  `parse_issuer`). Discovery's `issuer` must equal the configured issuer
  exactly.
- The token sent to the server is the **access token**, never the ID token.
- Token precedence for a remote server: `--token-file`/`NARSOR_TOKEN_FILE`,
  then `--token-command`/`NARSOR_TOKEN_COMMAND`, then `NARSOR_TOKEN`, then
  the login store. Unchanged order for the first three
  (`src/cli/remote.rs:827-844`).
- Integration tests use ephemeral ports and temporary directories and never
  call `set_var` (`tests/integration/main.rs:1-11`).

## Review Focus

1. Two clients (TUI and CLI) find the access token expired at the same time
   and the provider rotates refresh tokens with reuse detection (Auth0,
   Entra): exactly one refresh must reach the issuer, the other client must
   use its result. Pinned by `concurrent_readers_refresh_once` (Task 4).
2. The user is on SSH with no display: the loopback redirect cannot reach
   their browser. Expected: device code when the issuer offers it, else a
   clear message with the URL and `--redirect-uri` advice. Pinned by the
   `choose_flow` table (Task 3).
3. Two instances on one host behind path prefixes
   (`https://narsor.example.com/u/ann`, `/u/bob`): the client config is read
   under the prefix and each instance gets its own token file. Pinned by
   `stores_of_two_path_prefixes_on_one_host_are_separate` (Task 4) and the
   prefix case of `client_config_is_read_under_the_path_prefix` (Task 3).
4. The browser hits the loopback listener with something other than the
   callback first (`/favicon.ico`, a prefetch): login must keep waiting for
   the real callback. Pinned by `stray_requests_do_not_end_the_login`
   (Task 3).
5. The provider issues a token the server does not accept (Keycloak without
   an audience mapper, Entra without the API scope, CAS with opaque access
   tokens): `auth login` must say so at once, not at the next command.
   Pinned by `login_reports_a_token_the_server_rejects` (Task 5).

---

### Task 1: Client settings and their validation

**Files:**
- Modify: `crates/narsor-shared/src/config/settings.rs` (enum `SettingKey`
  near `:287-299`; `ALL` `:363`; `key()` `:427-432`; `former_key()`;
  `is_sensitive()`; `built_in()`; `is_list()`)
- Modify: `crates/narsor-shared/src/config/file.rs` (per-key parse near
  `:723-737`)
- Modify: `crates/narsor-engine/src/auth/settings.rs` (`SecuritySettings`
  `:42-60`, `from_config` `:80-102`, `trusted_plan` network-only list
  `:155-165`, `network_plan` `:202-295`, `NetworkPlan` `:323-335`)
- Modify: `crates/narsor-protocol/src/api.rs` (next to `WhoAmIResponse`
  `:165`)
- Modify: `src/cli/init.rs` (comment table near `:744`)
- Modify: `docs/user/configuration.md` (settings table near `:161`)
- Test: `tests/integration/server_config.rs`

**Interfaces:**
- Produces, in `narsor_protocol::api`:
  ```rust
  #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
  pub struct OidcClientConfig {
      pub issuer: String,
      pub client_id: String,
      pub scopes: Vec<String>,
      pub extra_params: BTreeMap<String, String>,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      pub redirect_uri: Option<String>,
  }
  ```
- Produces `SettingKey::{OidcClientId, OidcClientScopes,
  OidcClientExtraParams, OidcClientRedirectUri}` with keys
  `server.oidc.client_id`, `server.oidc.client_scopes`,
  `server.oidc.client_extra_params`, `server.oidc.client_redirect_uri`
  (env `NARSOR_SERVER__OIDC__CLIENT_ID`, …). `former_key()` is `None` for
  all four; built-in value empty text; scopes and extra params are lists.
- Produces `NetworkPlan.client: Option<OidcClientConfig>` — `Some` exactly
  when `server.oidc.client_id` is set; `issuer` copied from
  `server.oidc.issuer`; `extra_params` parsed from `key=value` items.

Values (decisions of this plan):
- `client_scopes` empty publishes `[]`; the CLI then asks for
  `openid offline_access` (Task 5). Each scope: non-empty, no whitespace,
  no control character, no `"` or `\`.
- `client_extra_params` items are `key=value`; key matches
  `[A-Za-z0-9_.-]+`; the reserved keys `client_id`, `redirect_uri`,
  `response_type`, `scope`, `state`, `code_challenge`,
  `code_challenge_method` are refused (they would override the flow).
  The environment form is comma-separated, so a value cannot hold a comma
  there (documented).
- `client_redirect_uri`: `http://` with host `127.0.0.1`, `localhost` or
  `[::1]`, a non-empty path, no query or fragment, port optional (absent or
  `0` = an ephemeral port). Unset publishes nothing; the CLI then uses
  `http://127.0.0.1/callback`.

- [ ] **Step 1: Write the failing tests** in
  `tests/integration/server_config.rs`, table-driven on
  `ConfigFile::new(..).server_problems(&[])` (the helper the file already
  uses, `:57-88`):
  - `client_settings_are_refused_where_they_cannot_work` — cases, each
    asserting the named path appears in the problems:
    trusted mode with `oidc.client_id: narsor-cli` → `server.oidc.client_id`;
    network mode with `client_scopes: [openid]` but no `client_id` →
    `server.oidc.client_scopes`;
    `client_extra_params: [state=x]` → `server.oidc.client_extra_params`;
    `client_extra_params: [audience]` (no `=`) →
    `server.oidc.client_extra_params`;
    `client_redirect_uri: https://example.com/cb` →
    `server.oidc.client_redirect_uri`;
    `client_scopes: ["open id"]` → `server.oidc.client_scopes`.
  - `a_complete_network_client_config_is_accepted` — a full network config
    plus `client_id: narsor-cli`, `client_scopes: [openid, offline_access,
    "api://narsor/.default"]`, `client_extra_params:
    ["audience=https://narsor.example.com"]`, `client_redirect_uri:
    "http://127.0.0.1:8400/callback"` → no problems, and the validated
    `NetworkPlan.client` equals the expected `OidcClientConfig` (issuer
    from `server.oidc.issuer`, `extra_params` =
    `{"audience": "https://narsor.example.com"}`).

- [ ] **Step 2: Run** `cargo test --test integration server_config` —
  expected FAIL (unknown setting keys).

- [ ] **Step 3: Add the protocol type and the four setting keys** with the
  values above; per-key parsing in `file.rs` beside `CorsAllowedOrigins`
  (`split_list`, validate each item, join with `,`); `init.rs` comment
  entries ("OIDC client id the CLI login uses; empty publishes no login
  configuration." and one line each for the other three); rows in
  `docs/user/configuration.md`.

- [ ] **Step 4: Cross-checks in `SecuritySettings`** — add the four fields;
  `trusted_plan` refuses them as network-only (same message shape as
  `:166-177`); `network_plan` refuses scopes/extra params/redirect URI
  without a client id and builds `NetworkPlan.client`.

- [ ] **Step 5: Run** `cargo test --test integration server_config` and
  `cargo test -p narsor-shared -p narsor-engine` — expected PASS (existing
  tests that count `SettingKey::ALL` or list every key are updated, not
  deleted).

- [ ] **Step 6: Commit** — `🔧 [NARSOR] feat(config): OIDC client settings for the CLI login`.

### Task 2: `GET /auth/v1/client-config`

**Files:**
- Modify: `crates/narsor-server/src/api.rs` (`ApiServices` `:232-251`, its
  `Debug` `:253-263`)
- Modify: `crates/narsor-server/src/auth_gate.rs` (identity routes
  `:331-342`)
- Modify: `crates/narsor-server/src/api/routes.rs` (`router` `:89-138`)
- Modify: `crates/narsor-server/src/runtime.rs` (take the client config
  out of the plan before `server_security` consumes it, `:108-115`; pass
  it in `ApiServices` at `:182-189`)
- Modify: `docs/sources/narsor-owner-api-wire-reference.md` (identity
  section)
- Test: `crates/narsor-server/src/auth_gate.rs` (`#[cfg(test)] mod tests`,
  `tower::ServiceExt::oneshot`, as `crates/narsor-server/src/api.rs` tests
  do)

**Interfaces:**
- Consumes: `OidcClientConfig`, `NetworkPlan.client` (Task 1).
- Produces: `ApiServices.oidc_client: Option<OidcClientConfig>`;
  `pub fn client_config_routes<S>(config: Option<OidcClientConfig>) -> Router<S>`
  in `auth_gate.rs`, merged by `routes::router` outside the owner gate.
  The trusted-proxy layer still covers it (it is outermost in
  `api.rs:358-366`), so it is reachable only through the proxy, like
  `/auth/v1/claim`.
- Wire: `200 application/json` with the `OidcClientConfig` JSON and
  `Cache-Control: no-store`; `404` with no body when `None` (trusted mode
  or no `client_id`). No `Authorization` header is read.

- [ ] **Step 1: Write the failing test**
  `client_config_is_public_and_absent_without_a_client_id` (table):
  `Some(config)` → `200`, body deserializes to `config`, header
  `cache-control: no-store`, request carries no `Authorization`;
  `None` → `404`, empty body.

- [ ] **Step 2: Run** `cargo test -p narsor-server client_config` —
  expected FAIL.

- [ ] **Step 3: Implement** the route and the wiring above.

- [ ] **Step 4: Run** `cargo test -p narsor-server` — expected PASS.

- [ ] **Step 5: Commit** — `✨ [NARSOR] feat(server): publish the OIDC client settings for the CLI login`.

### Task 3: The OIDC login client (discovery, PKCE + loopback, device code)

**Files:**
- Create: `crates/narsor-api-client/src/api/login/mod.rs` (module doc,
  `LoginError`, re-exports)
- Create: `crates/narsor-api-client/src/api/login/discovery.rs`
- Create: `crates/narsor-api-client/src/api/login/pkce.rs`
- Create: `crates/narsor-api-client/src/api/login/loopback.rs`
- Create: `crates/narsor-api-client/src/api/login/flows.rs`
- Modify: `crates/narsor-api-client/src/lib.rs` (`pub mod login;` inside
  `pub mod api`, `:14-33`)
- Create: `tests/integration/oidc_issuer_support.rs` (in-process fake
  issuer)
- Create: `tests/integration/auth_login.rs`
- Modify: `tests/integration/main.rs` (declare both modules)

**Interfaces:**
- Consumes: `OidcClientConfig` (Task 1); `normalize_base_url`
  (`crates/narsor-api-client/src/api/client.rs:1344`, make it
  `pub(crate)`).
- Produces (all in `narsor_api_client::api::login`, re-exported as
  `narsor::api::login`):
  ```rust
  pub enum LoginError { Config(String), Issuer(String), Denied(String),
      Expired, DeviceUnsupported, TimedOut, Io(String) }   // Display: one English sentence
  pub struct ProviderMetadata { pub issuer: String, pub authorization_endpoint: String,
      pub token_endpoint: String, pub device_authorization_endpoint: Option<String>,
      pub revocation_endpoint: Option<String> }
  pub async fn fetch_client_config(server_url: &str) -> Result<Option<OidcClientConfig>, LoginError>;
  pub async fn discover(issuer: &str) -> Result<ProviderMetadata, LoginError>;
  pub enum LoginFlow { AuthorizationCode, DeviceCode }
  pub struct FlowEnvironment { pub ssh_session: bool, pub display: bool }
  impl FlowEnvironment { pub fn from_process() -> Self }   // SSH_CONNECTION, DISPLAY/WAYLAND_DISPLAY; macOS: display = true
  pub fn choose_flow(device_requested: bool, metadata: &ProviderMetadata,
      env: &FlowEnvironment) -> Result<LoginFlow, LoginError>;
  pub struct TokenSet { pub access_token: String, pub refresh_token: Option<String>,
      pub expires_at: DateTime<Utc> }                      // Debug redacts both tokens
  pub struct DevicePrompt { pub verification_uri: String,
      pub verification_uri_complete: Option<String>, pub user_code: String }
  pub async fn authorization_code_login(metadata: &ProviderMetadata, client: &OidcClientConfig,
      open: &(dyn Fn(&str) + Send + Sync), timeout: Duration) -> Result<TokenSet, LoginError>;
  pub async fn device_login(metadata: &ProviderMetadata, client: &OidcClientConfig,
      show: &(dyn Fn(&DevicePrompt) + Send + Sync), timeout: Duration) -> Result<TokenSet, LoginError>;
  pub(crate) async fn token_request(endpoint: &str, form: &[(&str, &str)]) -> Result<TokenSet, LoginError>;
  pub const DEFAULT_SCOPES: [&str; 2] = ["openid", "offline_access"];
  pub const DEFAULT_REDIRECT_URI: &str = "http://127.0.0.1/callback";
  ```

Behaviour the signatures leave open:
- `fetch_client_config`: `GET {normalized server}/auth/v1/client-config`
  without a token; `404` → `Ok(None)`; other non-2xx → `Issuer`. The
  path prefix of the server URL is kept.
- `discover`: `GET {issuer}/.well-known/openid-configuration`, no
  redirects, 10 s timeout; `issuer` in the document must equal the
  argument exactly; every endpoint must be `https://` (or `http://` on a
  loopback host when the issuer is one).
- `choose_flow`: requested and no device endpoint → `DeviceUnsupported`;
  requested → `DeviceCode`; `ssh_session && !display` and a device endpoint
  → `DeviceCode`; else `AuthorizationCode`.
- `authorization_code_login`: bind the loopback listener on the redirect
  URI's host (for `localhost` both `127.0.0.1` and `[::1]`) and port (0 =
  ephemeral); the URI sent keeps the host as configured and the bound
  port. Authorization request: `response_type=code`, `client_id`,
  `redirect_uri`, `scope` (space-joined; `DEFAULT_SCOPES` when the list is
  empty), `state`, `code_challenge`, `code_challenge_method=S256`, then
  every `extra_params` entry. `open` gets the full URL; the caller also
  prints it. The listener reads at most 8 KiB of request head, answers any
  path other than the redirect path with `404` and keeps waiting; on the
  redirect path a wrong `state` or an `error=` parameter ends the login
  (`Denied` with the provider's `error`/`error_description`, control
  characters stripped) and answers an English page; success answers
  "Narsor login finished. You can close this window." Code exchange:
  `grant_type=authorization_code`, `code`, `redirect_uri`, `client_id`,
  `code_verifier`.
- `device_login`: RFC 8628 — POST `client_id`, `scope` and `extra_params`
  to the device endpoint; poll the token endpoint at `interval` (default
  5 s); `authorization_pending` → continue; `slow_down` → interval + 5 s;
  `access_denied` → `Denied`; `expired_token` or `timeout` → `TimedOut`.
- `token_request`: form POST, no redirects, 10 s timeout. `expires_at` =
  now + `expires_in`; without `expires_in`, the `exp` claim of the access
  token when it is a JWT (payload decoded without verification, only for
  scheduling), else now + 300 s. OAuth error JSON `invalid_grant` →
  `Expired`; other errors → `Issuer("<error>: <description>")`.

Fake issuer (`tests/integration/oidc_issuer_support.rs`): an axum app on
`127.0.0.1:0` with `FakeIssuer::start(options: FakeIssuerOptions) -> FakeIssuer`;
options `device: bool`, `rotate_refresh_tokens: bool`,
`access_token_lifetime: i64`; routes `/.well-known/openid-configuration`,
`/authorize` (records query, answers `302` to `redirect_uri?code=..&state=..`),
`/token` (verifies `code_verifier` against the recorded challenge; for
`refresh_token` with rotation, a reused refresh token revokes the family and
answers `invalid_grant`), `/device`, `/revoke`; accessors `issuer() -> String`,
`authorize_params() -> Vec<BTreeMap<String,String>>`, `token_calls(grant: &str) -> usize`,
`approve_device()`. Its "browser" helper `follow(url: &str)` GETs the
authorization URL with redirects disabled and then GETs the `Location`.

- [ ] **Step 1: Write the failing tests** in `tests/integration/auth_login.rs`:
  - `authorization_code_login_sends_pkce_and_extra_params` — fake issuer,
    client with `extra_params {"audience": "https://narsor.example"}` and
    empty scopes; `open` spawns `follow`. Assert: `TokenSet` holds the
    issued access and refresh tokens; the recorded authorize query has
    `code_challenge_method=S256`, `audience=https://narsor.example`,
    `scope=openid offline_access`; the fake verified the verifier (a wrong
    one would have answered `invalid_grant`).
  - `stray_requests_do_not_end_the_login` — `open` first GETs
    `/favicon.ico` on the redirect host and port (expects `404`), then
    follows; login succeeds.
  - `a_denied_or_forged_callback_ends_the_login` (table): callback with
    `error=access_denied` → `LoginError::Denied` containing
    `access_denied`; callback with a different `state` → `Denied`.
  - `choose_flow` table: (requested, device endpoint, ssh, display) →
    `(true,false,_,_)` `DeviceUnsupported`; `(true,true,_,_)` `DeviceCode`;
    `(false,true,true,false)` `DeviceCode`; `(false,false,true,false)`
    `AuthorizationCode`; `(false,true,false,true)` `AuthorizationCode`.
  - `device_login_polls_until_approved` — fake with `device: true`
    answering `authorization_pending` once and `slow_down` once before
    approval; `show` receives the user code; result has an access token;
    `token_calls("urn:ietf:params:oauth:grant-type:device_code") == 3`.
    The fake announces `interval: 1` and `slow_down` adds 5 s, so the test
    takes about 7 s of real time (no paused clock: the fake runs on real
    sockets).
  - `discovery_must_name_the_configured_issuer` — fake document with
    `issuer` + `/other` → `LoginError::Issuer`.
  - `client_config_is_read_under_the_path_prefix` — axum stub serving
    `/u/ann/auth/v1/client-config`; `fetch_client_config("http://127.0.0.1:<p>/u/ann")`
    returns the config; the same stub without the route → `Ok(None)`.

- [ ] **Step 2: Run** `cargo test --test integration auth_login` — expected
  FAIL (module missing).

- [ ] **Step 3: Implement** `pkce.rs` (add `rand = "0.10"` to
  `crates/narsor-api-client/Cargo.toml` — the version
  `crates/narsor-runner/Cargo.toml:14` already uses, so no new crate in
  `Cargo.lock`; verifier and `state` = base64url without padding of
  `rand::random::<[u8; 32]>()`, as `crates/narsor-runner/src/runner/operations.rs:117`;
  challenge = base64url(SHA-256(verifier))), `discovery.rs`,
  `loopback.rs`, `flows.rs`.

- [ ] **Step 4: Run** `cargo test --test integration auth_login` —
  expected PASS.

- [ ] **Step 5: Commit** — `✨ [NARSOR] feat(api-client): provider-neutral OIDC login flows`.

### Task 4: The login store and `TokenSource::Login`

**Files:**
- Create: `crates/narsor-api-client/src/api/login/store.rs`
- Modify: `crates/narsor-api-client/src/api/token.rs` (`TokenSource`
  `:30-41`, `Debug` `:43-51`, `is_refreshable` `:55`, `read` `:59`,
  `TokenCell::new/current/refresh` `:120-160`)
- Modify: `crates/narsor-api-client/src/api/connect.rs` (`:40-74`)
- Modify: `crates/narsor-web/src/main.rs` (`upstream` `:150-180`,
  `token_source` `:197-209`)
- Test: `tests/integration/auth_login.rs`

**Interfaces:**
- Consumes: `TokenSet`, `ProviderMetadata`, `token_request`, `LoginError`
  (Task 3).
- Produces:
  ```rust
  pub struct StoredLogin { pub server_url: String, pub issuer: String, pub client_id: String,
      pub token_endpoint: String, pub revocation_endpoint: Option<String>,
      pub scopes: Vec<String>, pub tokens: TokenSet }      // JSON, field "version": 1
  pub fn default_login_dir() -> Option<PathBuf>;           // $XDG_CACHE_HOME/narsor/login or $HOME/.cache/narsor/login
  pub fn login_path(dir: &Path, server_url: &str) -> Result<PathBuf, LoginError>;
      // <dir>/<first 32 hex chars of SHA-256(normalized server URL)>.json
  pub fn save_login(path: &Path, login: &StoredLogin) -> Result<(), LoginError>;
  pub fn load_login(path: &Path) -> Result<Option<StoredLogin>, LoginError>;
  pub fn remove_login(path: &Path) -> Result<bool, LoginError>;
  pub async fn fresh_access_token(path: &Path, rejected: Option<&str>) -> Result<String, LoginError>;
  pub fn choose_token_source(explicit: Option<TokenSource>, login_dir: Option<&Path>,
      server_url: &str) -> Option<TokenSource>;
  // token.rs
  pub enum TokenSource { Static(String), File(PathBuf), Command(String), Login(PathBuf) }
  ```

Behaviour the signatures leave open:
- `save_login`: directory created `0700`; temp file `create_new` with mode
  `0600`, `sync_all`, `rename` — the pattern of
  `crates/narsor-api-client/src/api/connection_profile.rs:100-135`.
- `load_login`: `None` when missing; refuses (`Io`) a file that is not a
  regular file, is not owned by the current uid, or has any group/other
  permission bit; size cap 64 KiB.
- `fresh_access_token`: returns the stored access token when it expires
  more than 60 s from now and differs from `rejected`; otherwise takes an
  exclusive lock on `<file>.lock` (`File::try_lock`, retried every 100 ms
  for up to 30 s), **re-reads** the file (another process may have
  refreshed), and if still stale POSTs `grant_type=refresh_token`,
  `refresh_token`, `client_id`, `scope` (stored scopes, space-joined) to
  the stored token endpoint, keeps the old refresh token when the answer
  has none, saves, unlocks. No refresh token, or `Expired` → error text
  "the login for <server> has expired or was revoked; run
  `narsor-cli auth login`".
- `TokenSource::Login`: `is_refreshable` true; `TokenCell` does not cache
  it — `current()` calls `fresh_access_token(path, None)` on every request
  (one small file read), `refresh(rejected)` calls
  `fresh_access_token(path, Some(rejected))` and reports `true` when the
  token changed. `LoginError` maps to `ClientError::Credential(<sentence>)`.
  `Debug` prints `Login(<path>)`.
- `choose_token_source`: `explicit` wins; else `Login(path)` when that
  file exists; else `None`.
- `connect`: `choose_token_source(target.token.clone(),
  default_login_dir().as_deref(), &server)`; the missing-token message adds
  "or run `narsor-cli auth login`". This makes the store the default for
  `narsor-cli` and the TUI (`src/cli/commands/tui.rs:25` uses `connect`).
- `narsor-web`: with `web.token: server` and no explicit source, the same
  `choose_token_source` for the upstream URL; message updated the same way.

- [ ] **Step 1: Write the failing tests** in `tests/integration/auth_login.rs`:
  - `a_saved_login_is_private_and_round_trips` — `save_login` then
    `load_login` returns an equal value; file mode `0o600`, directory
    `0o700`; after `chmod 0644`, `load_login` is an error naming the path.
  - `stores_of_two_path_prefixes_on_one_host_are_separate` —
    `login_path(dir, ".../u/ann") != login_path(dir, ".../u/bob")` and
    `login_path(dir, ".../u/ann/") == login_path(dir, ".../u/ann")`.
  - `an_expired_token_is_refreshed_and_saved` — store with `expires_at`
    in the past against the fake issuer; `fresh_access_token` returns a
    new token; the file holds it and the rotated refresh token.
  - `concurrent_readers_refresh_once` — fake with
    `rotate_refresh_tokens: true`; two `fresh_access_token` calls joined
    concurrently both succeed with the same token;
    `token_calls("refresh_token") == 1`.
  - `a_revoked_login_asks_for_a_new_login` — fake answers `invalid_grant`;
    the error text contains `narsor-cli auth login`.
  - `explicit_sources_win_over_the_login_store` (table on
    `choose_token_source`): explicit `File` + existing store → `File`;
    none + existing store → `Login(path)`; none + no store → `None`.
  - `a_rejected_token_is_refreshed_even_before_expiry` — an `ApiClient`
    with `TokenSource::Login` against an axum stub that answers `401` to
    the first token and `200` to the refreshed one: the call succeeds.

- [ ] **Step 2: Run** `cargo test --test integration auth_login` —
  expected FAIL.

- [ ] **Step 3: Implement** `store.rs`, the `TokenSource` variant, the
  `TokenCell` changes, `connect` and `narsor-web`.

- [ ] **Step 4: Run** `cargo test --workspace` — expected PASS
  (exhaustive `match`es on `TokenSource` elsewhere get the new arm).

- [ ] **Step 5: Commit** — `✨ [NARSOR] feat(api-client): login token store as the default token source`.

### Task 5: `narsor-cli auth login` and `auth logout`

**Files:**
- Modify: `src/cli/remote.rs` (`AuthCommand` `:782-791`, `auth` `:2269-2310`,
  module doc `:12-15`)
- Modify: `crates/narsor-api-client/src/api/connect.rs` (extract
  `pub fn resolve_server(target: &ServerTarget) -> Result<Option<String>, String>`
  from `connect` `:45-51`)
- Modify: `docs/user/cli.md`, `docs/user/remote.md`
- Test: `tests/integration/auth_login.rs`

**Interfaces:**
- Consumes: Tasks 3 and 4.
- Produces:
  ```rust
  AuthCommand::Login {
      #[arg(long)] issuer: Option<String>,
      #[arg(long = "client-id")] client_id: Option<String>,
      #[arg(long = "scope")] scopes: Vec<String>,          // repeatable; replaces the server's list
      #[arg(long = "extra-param", value_name = "KEY=VALUE")] extra_params: Vec<String>, // merged over the server's
      #[arg(long = "redirect-uri")] redirect_uri: Option<String>,
      #[arg(long)] device: bool,
      #[arg(long = "no-browser")] no_browser: bool,
  },
  AuthCommand::Logout,
  pub(crate) async fn login(server: &str, options: LoginOptions, login_dir: &Path,
      open: &(dyn Fn(&str) + Send + Sync)) -> Result<LoginSummary>;   // testable core, no env
  pub(crate) struct LoginSummary { pub subject: Option<String>, pub owner: bool, pub claimed: bool }
  ```

Behaviour:
- `auth login` and `auth logout` need a remote server (`resolve_server`);
  none → usage error "auth login needs --server, NARSOR_SERVER or a
  connection profile". They do not build the token client first (the
  `auth` function today calls `client()` before matching, `:2276`).
- Login: client config = server's `client-config`, then each given flag
  replaces that field (`--extra-param` merges by key, validated like Task 1);
  missing issuer or client id after that → usage error naming the flags
  and saying the instance publishes no login configuration. Discover,
  `choose_flow(device, …, FlowEnvironment::from_process())`. Authorization
  code: print "Open this URL to sign in:" and the URL on stderr; unless
  `--no-browser`, try `xdg-open` (Linux) or `open` (macOS) with null stdio
  and ignore failures. Device: print the verification URI and user code.
  Timeout 300 s. Save the login, then call `whoami` with
  `TokenSource::Login(path)`: success prints "Signed in as <sub> at <iss>."
  and, when `claimed` is false, "This instance has no owner yet: run
  `narsor-cli auth claim <code>`."; `Unauthorized` keeps the file but fails
  with "Signed in, but <server> rejects the token: check that the access
  token's audience is server.oidc.audience (scopes or extra parameters of
  the login configuration)."
- Logout: load the store; if it has a refresh token and a
  `revocation_endpoint`, POST RFC 7009 revocation (`token`,
  `token_type_hint=refresh_token`, `client_id`), failure only warned;
  remove the file; print "Signed out of <server>." or "Not signed in to
  <server>.".

- [ ] **Step 1: Write the failing tests** in `tests/integration/auth_login.rs`
  (an axum stub plays the Narsor server: `client-config` pointing at the
  fake issuer and `/auth/v1/whoami`):
  - `login_stores_the_token_and_reports_the_identity` — `whoami` answers
    `200` for the issued token → `LoginSummary { subject: Some(..),
    owner: false, claimed: false }`; the store file exists.
  - `login_reports_a_token_the_server_rejects` — `whoami` answers `401` →
    error text contains `server.oidc.audience`.
  - `login_without_published_config_needs_issuer_and_client_id` — stub
    answers `404` on `client-config`, no flags → usage error naming
    `--issuer` and `--client-id`.
  - `logout_revokes_and_removes_the_login` — after a login, logout leaves
    no file and the fake recorded one revocation.

- [ ] **Step 2: Run** `cargo test --test integration auth_login` —
  expected FAIL.

- [ ] **Step 3: Implement** the commands; update the module doc of
  `remote.rs` (the token-source paragraph) and `docs/user/cli.md`,
  `docs/user/remote.md` (setup = `NARSOR_SERVER`, `auth login`,
  `auth claim` once, `narsor`).

- [ ] **Step 4: Run** `cargo test --workspace` — expected PASS
  (`tests/integration/cli_english_sweep.rs` included).

- [ ] **Step 5: Manual check** — `cargo build --workspace --bins`, then
  against Keycloak or the kind setup's issuer if available:
  `narsor-cli --server <url> auth login --no-browser`, open the printed
  URL, expect "Signed in as …"; `narsor-cli auth whoami` works with no
  token variables set.

- [ ] **Step 6: Commit** — `✨ [NARSOR] feat(cli): auth login and auth logout`.

### Task 6: Operator documentation with provider examples

**Files:**
- Create: `docs/operations/oidc-login.md`
- Modify: `docs/operations/remote-backends.md` (§2 "Network mode" settings
  block `:121-136`, "Tokens for clients" `:186-193`, command list `:956`)
- Modify: `docs/operations/installation.md` (link where network mode is
  set up)
- Test: `tests/integration/docs_links.rs` (existing link check)

Content of `docs/operations/oidc-login.md`:
1. What the CLI does (authorization code + PKCE on a loopback redirect;
   device code only when discovery lists it; refresh; token file
   `~/.cache/narsor/login/<hash>.json` `0600`; precedence of token
   sources); register **one public client** (no secret).
2. The four settings with a full YAML example and their env names; the
   redirect URI rule (port `0`/absent = ephemeral; a fixed port when the
   provider matches ports exactly).
3. Worked examples, each: client registration steps, the server's
   `issuer`/`audience`, the four client settings, a token check
   (`narsor-cli auth login` → `auth whoami`):
   - **Entra ID** — "Mobile and desktop applications" platform, redirect
     `http://localhost/callback` (Entra ignores the port of localhost
     redirect URIs), "Allow public client flows" on for device code;
     expose an API `api://<app-id>` with a scope; `audience` =
     `api://<app-id>` (or the app id, per `accessTokenAcceptedVersion`);
     `client_scopes: [openid, offline_access, "api://<app-id>/<scope>"]`;
     issuer `https://login.microsoftonline.com/<tenant>/v2.0`; access
     restricted by "Assignment required" plus a group.
   - **Auth0** — Native application, callback
     `http://127.0.0.1:8400/callback`, Refresh Token grant and rotation on,
     Device Code grant optional; an API with identifier
     `https://narsor.example.com`; `client_extra_params:
     ["audience=https://narsor.example.com"]`; issuer with the trailing
     `/` exactly as discovery shows it.
   - **CAS** — OIDC service definition (public, no secret, PKCE),
     `serviceId` matching `http://127.0.0.1:8400/callback`,
     `supportedGrantTypes` `authorization_code`, `refresh_token`, JWT
     access tokens enabled (`jwtAccessToken: true`), audience as
     configured; scopes `openid offline_access`.
   - **Keycloak** — public client, standard flow, PKCE `S256`, OAuth 2.0
     Device Authorization Grant optional, redirect
     `http://127.0.0.1:8400/callback`; an audience mapper (or client
     scope) adding `narsor-api` to the access token; issuer
     `https://<host>/realms/<realm>`.
   Each example ends with "check against your provider version" and lists
   the one setting that differs between providers.
4. Troubleshooting table: "rejects the token" (audience), browser cannot
   reach the loopback (SSH: `--device` or forward the fixed port),
   `invalid_grant` on refresh (rotation/reuse, log in again), clock skew.

- [ ] **Step 1: Write** the document and the links above.
- [ ] **Step 2: Run** `cargo test --test integration docs_links` —
  expected PASS.
- [ ] **Step 3: Commit** — `📝 [NARSOR] docs(auth): login configuration for Entra ID, Auth0, CAS and Keycloak`.

### Task 7: Instance chart values for the login configuration

Runs only after plan B's `deploy/helm/narsor-instance/` exists.

**Files:**
- Modify: `deploy/helm/narsor-instance/values.yaml` (`oidc` block)
- Modify: the server Deployment template of that chart (env)
- Modify: the chart's render test added by plan B (whatever file plan B
  names for `helm template` assertions)

**Interfaces:**
- Consumes: plan B values `oidc.issuer`, `oidc.audience`.
- Produces: values `oidc.clientId` (default `""`), `oidc.clientScopes`
  (default `[]`), `oidc.clientExtraParams` (map, default `{}`),
  `oidc.clientRedirectUri` (default `""`), rendered as
  `NARSOR_SERVER__OIDC__CLIENT_ID`, `…__CLIENT_SCOPES` (comma-joined),
  `…__CLIENT_EXTRA_PARAMS` (`key=value` comma-joined, keys sorted),
  `…__CLIENT_REDIRECT_URI`; an empty value renders no env entry.

- [ ] **Step 1: Write the failing render assertion** — with
  `oidc.clientId=narsor-cli`, `oidc.clientExtraParams.audience=https://n`,
  the server container env has `NARSOR_SERVER__OIDC__CLIENT_ID=narsor-cli`
  and `NARSOR_SERVER__OIDC__CLIENT_EXTRA_PARAMS=audience=https://n`;
  with defaults, none of the four variables is present.
- [ ] **Step 2: Run** plan B's chart test — expected FAIL.
- [ ] **Step 3: Implement** the values and the env entries.
- [ ] **Step 4: Run** the chart test and `cargo test --workspace` —
  expected PASS.
- [ ] **Step 5: Commit** — `🔧 [NARSOR] feat(helm): login configuration values for the instance chart`.

---

## Self-review

- Spec coverage: PKCE + loopback (Task 3), device code only with
  `device_authorization_endpoint` (Task 3 `choose_flow`), configuration
  issuer/client id/scopes/extra params (Tasks 1, 5), refreshable `0600`
  store as default source for CLI, TUI and web (Task 4), unauthenticated
  endpoint (Task 2), fake-issuer tests (Tasks 3–5), docs for four
  providers (Task 6), "the admin config holds them once" (Task 7 + plan C
  note). `auth claim` unchanged.
- Types: `OidcClientConfig`, `TokenSet`, `ProviderMetadata`, `LoginError`,
  `TokenSource::Login(PathBuf)`, `fresh_access_token`,
  `choose_token_source` are spelled the same in every task.
- Proportion: signatures and test assertions only; no function bodies.
