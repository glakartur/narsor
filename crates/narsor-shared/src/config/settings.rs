//! What settings exist, what they are worth when nothing says otherwise, and
//! how to name where a value came from.
//!
//! This module is the single source of truth for the configuration surface and
//! it does no input or output at all: the cascade ([`super::cascade`]) finds a
//! file, the parser ([`super::file`]) reads one, and resolution
//! ([`super::resolve`]) layers them — but all three ask *this* module which
//! keys exist, what their environment variables are called, and what the
//! built-in value is.
//!
//! [`Source`] is deliberately a mirror of
//! [`WorkflowOrigin`](crate::workflows::WorkflowOrigin): a variant that carries
//! the concrete thing (a path, a variable name, a flag name), a `label()` for
//! the word in a table, and a `Display` that renders "word (concrete)". R8 is
//! the reason it carries the concrete thing rather than a category: an operator
//! asking where a value came from needs the path of the file that was actually
//! read, not the word "file".

use std::fmt;
use std::path::{Path, PathBuf};

use narsor_protocol::harness::{CLAUDE_CODE, HARNESSES};

/// Extra harness arguments by harness name; each value is a sequence of argv tokens.
pub type AgentArgs = std::collections::BTreeMap<String, Vec<String>>;

/// Environment variable runners may receive from a backend's configuration
/// map: the derived name of `runner.agent_args` (see
/// [`SettingKey::env_var`]; a unit test keeps the two equal).
pub const AGENT_ARGS_ENV: &str = "NARSOR_RUNNER__AGENT_ARGS";

/// Canonical configuration key for a known harness name or id.
pub fn agent_args_key(harness: &str) -> Option<&'static str> {
    HARNESSES
        .iter()
        .find(|known| known.short_name == harness || known.id == harness)
        .map(|known| known.short_name)
}

/// Arguments configured for a harness name or id.
pub fn agent_args_for<'a>(args: &'a AgentArgs, harness: &str) -> &'a [String] {
    agent_args_key(harness)
        .and_then(|key| args.get(key))
        .map_or(&[], Vec::as_slice)
}

/// Prefix of every environment variable that carries a setting.
///
/// `ORCHESTRATOR_ACTION_ID` lives outside this prefix on purpose: it is a
/// contract towards workflow scripts, not a setting (see
/// [`ACTION_ID_ENV_VAR`](crate::engine::actions::ACTION_ID_ENV_VAR)).
pub const ENV_PREFIX: &str = "NARSOR_";

/// What is printed instead of the value of a sensitive setting.
pub const MASK: &str = "********";

/// The logging levels a setting may name, in increasing verbosity.
///
/// A closed set rather than a full `EnvFilter` directive: `RUST_LOG` is the
/// tool for directives, and it wins over this setting anyway (D-K).
pub const LOG_LEVELS: [&str; 6] = [LOG_OFF, "error", "warn", "info", "debug", "trace"];

/// The level that turns logging off entirely.
///
/// Load-bearing rather than cosmetic: it is the value that decides whether a
/// subscriber is installed at all, which is what keeps an unconfigured run
/// silent (D-N).
/// Model tiers from the cheapest to the strongest. A workflow and the
/// conductor name a tier; each harness maps it to a model name.
pub const MODEL_TIERS: [&str; 4] = ["small", "medium", "large", "max"];

/// Efforts from the cheapest to the strongest.
pub const EFFORT_SCALE: [&str; 4] = ["low", "medium", "high", "max"];

pub const LOG_OFF: &str = "off";

/// The variable that carries a full `tracing` filter directive.
///
/// It belongs to the registry rather than to the resolver because this module
/// is where the names of the variables live. It beats `NARSOR_GLOBAL__LOG_LEVEL`
/// because it is the more precise instrument: it takes per-target directives
/// such as `narsor::engine=debug`, where the setting takes a bare level. There
/// is no sense in the sharper tool losing (D-K).
pub const RUST_LOG: &str = "RUST_LOG";

/// How a duration setting spells "no limit at all".
///
/// Writable in the file so that a value inherited from `/etc/narsor/` can be
/// revoked rather than only replaced.
pub const NO_LIMIT: &str = "none";

/// How often the terminal interface re-reads the daemon when nothing says
/// otherwise (KTD16): often enough that a waiting task is noticed without
/// `r`, rarely enough that an idle interface does not hammer the daemon.
pub const DEFAULT_TUI_REFRESH_SECS: u64 = 10;

/// `server.controller`: the server starts its own local controller.
pub const SERVER_CONTROLLER_LOCAL: &str = "local";

/// `server.controller`: a controller enrolls from outside (on another
/// machine, in a container or in the cluster).
pub const SERVER_CONTROLLER_EXTERNAL: &str = "external";

/// Where a local task's tools find HOME when nothing says otherwise: the
/// daemon's own, so a harness runs with the subscription login it has on
/// the console — the way local tasks ran before they went through the
/// runner.
pub const DEFAULT_LOCAL_HOME: &str = "host";

/// The local HOME modes, as `narsor-runner --home` spells them.
pub const LOCAL_HOME_MODES: [&str; 2] = ["host", "private"];

/// How the local backend runs a task's runner when nothing says otherwise:
/// as a process on the host, the way local tasks have always run.
pub const DEFAULT_LOCAL_MODE: &str = "process";

/// The local work modes: a host process, or a Docker container.
pub const LOCAL_MODES: [&str; 2] = ["process", "docker"];

/// The container engine of the Docker work mode when nothing says
/// otherwise: rootful Docker, as the work mode has always used.
pub const DEFAULT_LOCAL_ENGINE: &str = "docker";

/// The container engines of the Docker work mode: the `docker` CLI against
/// a rootful daemon, or the `podman` CLI (rootless or rootful).
pub const LOCAL_ENGINES: [&str; 2] = ["docker", "podman"];

/// What a local controller serving a control plane beyond this machine
/// does with a repository address that server sends when nothing says
/// otherwise: it waits for an approval on this computer.
pub const DEFAULT_REMOTE_REPOSITORIES: &str = "approve";

/// The ways a local controller serving a control plane beyond this machine
/// treats the repository addresses that server sends.
pub const REMOTE_REPOSITORY_MODES: [&str; 2] = ["approve", "trust"];

/// The observer worker placements that may be explicitly selected.
pub const OBSERVER_PLACEMENTS: [&str; 2] = ["server", PLACEMENT_TASK_IMAGE];

/// The placement in which a controller runs the observer worker from the
/// published task image.
pub const PLACEMENT_TASK_IMAGE: &str = "task_image";

/// How often the task image is checked for updates when nothing says
/// otherwise (`client.image.check_interval`): one day.
pub const DEFAULT_IMAGE_CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;

/// How `client.image.check_interval` may also spell "no automatic check".
pub const IMAGE_CHECK_OFF: &str = "off";

/// How long a task waits in a transient state (input needed, failed)
/// before the server frees its slot, when nothing says otherwise.
pub const DEFAULT_SLOT_RELEASE_GRACE_SECS: u64 = 300;

/// How much a read of the task's details adds to that wait, when nothing
/// says otherwise.
pub const DEFAULT_SLOT_RELEASE_READ_EXTENSION_SECS: u64 = 180;

/// The idle time after which a reader no longer extends that wait, when
/// nothing says otherwise.
pub const DEFAULT_SLOT_READER_IDLE_SECS: u64 = 120;

/// How long a task that stopped on a usage limit without a known reset
/// time waits before it is tried again, when nothing says otherwise.
pub const DEFAULT_USAGE_WAIT_RETRY_SECS: u64 = 900;

/// The safety margin after a reported usage-limit reset before the task is
/// resumed, when nothing says otherwise.
pub const DEFAULT_USAGE_WAIT_MARGIN_SECS: u64 = 60;

/// The longest slot-release or usage-wait period: one day.
pub const MAX_SLOT_PERIOD_SECS: u64 = 86_400;

/// The built-in `global.root` (R23): the directory every unconfigured run
/// has always used.
pub const DEFAULT_ROOT: &str = "./.narsor";

/// The server's security mode when nothing says otherwise (R36): the local
/// daemon's loopback-only random-token mode, which is what every
/// installation ran before network mode existed.
pub const SERVER_MODE_TRUSTED: &str = "trusted";

/// The networked mode (R35): OIDC users, one installation owner, TLS
/// terminated by a trusted proxy.
pub const SERVER_MODE_NETWORK: &str = "network";

/// Where the server listens when nothing says otherwise: a loopback port the
/// system picks, so several local daemons never collide.
pub const DEFAULT_SERVER_BIND: &str = "127.0.0.1:0";

/// No TLS policy: only valid in trusted mode, whose socket never leaves the
/// machine.
pub const TLS_TERMINATION_NONE: &str = "none";

/// TLS is terminated by a reverse proxy at one of `server.tls.trusted_proxies`; the
/// server accepts only connections from those addresses that say the client
/// spoke HTTPS.
pub const TLS_TERMINATION_PROXY: &str = "proxy";

/// The owner claim when nothing says otherwise: the subject, which an issuer
/// never reassigns.
pub const DEFAULT_OWNER_CLAIM: &str = "sub";

/// `server.owner_match`: the first token that matches the owner rule binds
/// its `(iss, sub)` as the owner, and the rule is not consulted again.
pub const OWNER_MATCH_FIRST_BINDING: &str = "first_binding";

/// `server.owner_match`: every request compares its token's claim with the
/// owner value, so the instance follows the value.
pub const OWNER_MATCH_EVERY_REQUEST: &str = "every_request";

/// Where `narsor-web` listens when nothing says otherwise: a fixed loopback
/// port, so the address of the browser interface can be bookmarked.
pub const DEFAULT_WEB_BIND: &str = "127.0.0.1:8484";

/// `web.upstream` naming the local daemon of the state directory, which
/// `narsor-web` discovers or launches like the CLI and the TUI do.
pub const WEB_UPSTREAM_LOCAL: &str = "local";

/// `narsor-web` holds the token of the server itself and gives the browser
/// a session token of its own; only on a loopback address.
pub const WEB_TOKEN_SERVER: &str = "server";

/// `narsor-web` passes the browser's own token to the server unchanged.
pub const WEB_TOKEN_PASSTHROUGH: &str = "passthrough";

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

/// A top-level root of the configuration tree: `global` or the service that
/// owns the settings below it.
///
/// A setting belongs to exactly one section, the first segment of its path.
/// A binary reads `global` plus its own sections (see [`super::scope`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Section {
    /// Settings every binary reads.
    Global,
    /// `narsor-server`.
    Server,
    /// `narsor-controller local`.
    Controller,
    /// `narsor-runner`.
    Runner,
    /// The terminal interface (`narsor`, and `narsor-cli tui`).
    Tui,
    /// `narsor-web`.
    Web,
    /// `narsor-cli`; it has no setting of its own yet.
    Cli,
    /// The clients (`narsor`, `narsor-cli`, `narsor-web`): which server they
    /// talk to.
    Client,
}

impl Section {
    /// Every section, in the order `config show` prints them.
    pub const ALL: [Section; 8] = [
        Section::Global,
        Section::Server,
        Section::Controller,
        Section::Runner,
        Section::Tui,
        Section::Web,
        Section::Cli,
        Section::Client,
    ];

    /// The root key as it is written in the file.
    pub fn name(self) -> &'static str {
        match self {
            Section::Global => "global",
            Section::Server => "server",
            Section::Controller => "controller",
            Section::Runner => "runner",
            Section::Tui => "tui",
            Section::Web => "web",
            Section::Cli => "cli",
            Section::Client => "client",
        }
    }

    /// The prefix of the environment variables of this section's settings
    /// (`NARSOR_SERVER__`).
    pub fn env_prefix(self) -> String {
        format!("{ENV_PREFIX}{}__", self.name().to_uppercase())
    }

    /// The section written under this root key, if there is one.
    pub fn from_name(name: &str) -> Option<Section> {
        Section::ALL
            .into_iter()
            .find(|section| section.name() == name)
    }
}

impl fmt::Display for Section {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

// ---------------------------------------------------------------------------
// The registry
// ---------------------------------------------------------------------------

/// Keys of the flat layout that were removed rather than moved (R22): no
/// setting replaces them.
pub const REMOVED_FLAT_KEYS: [&str; 3] =
    ["agent_timeout", "escalation_threshold", "default_backend"];

/// Keys of the tree that were removed: ignored, never refused. Those of
/// [`REPLACED_KEYS`] also give a startup warning.
pub const REMOVED_KEYS: [&str; 3] = [
    "server.defaults.backend",
    "server.bootstrap_enrollment.backend",
    "controller.local.docker.update_interval",
];

/// Removed keys of the tree that another setting replaces, with that
/// setting: a configuration that still sets one gets a startup warning that
/// names the replacement.
pub const REPLACED_KEYS: [(&str, SettingKey); 1] = [(
    "controller.local.docker.update_interval",
    SettingKey::ClientImageCheckInterval,
)];

/// Whether the dotted path `path` is a section that holds only removed
/// keys now (`controller.local.docker`): read, so the removed keys in it are
/// ignored rather than refused.
pub fn is_removed_group(path: &str) -> bool {
    REMOVED_KEYS.iter().any(|key| {
        key.strip_prefix(path)
            .is_some_and(|rest| rest.starts_with('.'))
    })
}

/// The environment variable of the dotted path `key` (see
/// [`SettingKey::env_var`]).
pub fn env_var_of(key: &str) -> String {
    let segments: Vec<String> = key.split('.').map(str::to_uppercase).collect();
    format!("{ENV_PREFIX}{}", segments.join("__"))
}

/// Every setting this version has.
///
/// An enum rather than a table of strings: the compiler then refuses a match
/// that forgets a setting, which is what keeps `config show` complete (R7) as
/// the set grows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SettingKey {
    /// The base directory of an installation; relative server directories
    /// are joined to it. `--root` sets it.
    GlobalRoot,
    /// The logging level, when `RUST_LOG` does not say otherwise.
    LogLevel,
    /// Where the workflow definitions and the repository registry are read
    /// from. Shareable between processes, and mountable read-only. Relative
    /// to `global.root` unless absolute.
    CatalogDir,
    /// The state root: every binary keeps its state in a directory of its
    /// own below it (`narsor-server/`, `narsor-controller-local/`, …).
    /// Relative to `global.root` unless absolute.
    StateDir,
    /// The work root: every binary keeps its work (task storage, workloads)
    /// in a directory of its own below it. Local scratch. Relative to
    /// `global.root` unless absolute.
    WorkDir,
    /// The agent harness used by an `agent` action that names none itself.
    AgentHarness,
    /// Most tasks processed at once, across all backends; `none` for no limit.
    MaxConcurrentTasks,
    /// How long a task waits in a transient state before its slot is freed.
    SlotReleaseGrace,
    /// How much a read of the task's details adds to that wait.
    SlotReleaseReadExtension,
    /// The idle time after which a reader no longer extends that wait.
    SlotReaderIdle,
    /// How long a task that stopped on a usage limit without a known reset
    /// time waits before it is tried again.
    UsageWaitRetry,
    /// The safety margin after a reported usage-limit reset before the task
    /// is resumed.
    UsageWaitMargin,
    /// The user profile a new remote task uses when its request names none
    /// (R16).
    DefaultProfile,
    /// Host directories a local-backend task may use as its workspace
    /// (absolute paths). Empty refuses every local workspace: a task is
    /// copied into its own storage, so which host directories it may read is
    /// the owner's decision.
    LocalWorkspaceRoots,
    /// `trusted` (loopback, random token) or `network` (OIDC, one owner).
    ServerMode,
    /// Which controller runs the server's tasks: `local` (the server starts
    /// its own local controller) or `external` (one enrolls from outside).
    /// A trusted server defaults to `local`; a network server has no default.
    ServerController,
    /// The address the daemon's API listens on.
    ServerBind,
    /// The address of the second, internal listener in network mode
    /// (controller, runner and observer routes, no trusted-proxy check);
    /// empty means there is none.
    ServerInternalBind,
    /// The OIDC issuer network mode trusts, matched exactly.
    OidcIssuer,
    /// The audience every accepted token must carry.
    OidcAudience,
    /// The public OIDC client id `narsor-cli auth login` uses; empty means
    /// the server publishes no login configuration.
    OidcClientId,
    /// The scopes the login asks for; empty means `openid offline_access`.
    OidcClientScopes,
    /// Extra authorization request parameters of the login, `key=value`.
    OidcClientExtraParams,
    /// The loopback redirect URI of the login; empty means
    /// `http://127.0.0.1/callback` on an ephemeral port.
    OidcClientRedirectUri,
    /// The OIDC subject that owns the installation (R38); unset means the
    /// first identity presenting the one-time claim code becomes the owner.
    OwnerSubject,
    /// The token claim the owner rule compares with `server.owner_value`;
    /// `sub` by default.
    OwnerClaim,
    /// The value of `server.owner_claim` that makes a token the owner's;
    /// unset means no owner rule.
    OwnerValue,
    /// How the owner rule applies: `first_binding` (the first matching
    /// identity becomes the owner) or `every_request` (each request is
    /// compared).
    OwnerMatch,
    /// Who terminates TLS in network mode: `proxy` (or `none` in trusted mode).
    TlsTermination,
    /// Addresses (or CIDR ranges) of the TLS-terminating proxies.
    TrustedProxies,
    /// Browser origins allowed to call the API; empty denies every
    /// cross-origin request.
    CorsAllowedOrigins,
    /// The name the bootstrap-enrolled controller identity gets.
    BootstrapEnrollmentName,
    /// The file holding the pre-shared bootstrap enrollment code.
    BootstrapEnrollmentCodeFile,
    /// The file holding the secret the platform gateway presents on the
    /// internal status routes; empty means those routes do not exist.
    GatewaySecretFile,
    /// Whether the server starts the observer worker and supervises it, with
    /// a key it makes at each start (D5).
    ObserverEnabled,
    /// The API's URL the observer worker and its scripts use; empty is the
    /// server's own listening address, which network mode cannot use (its
    /// requests must come through the TLS proxy).
    ObserverServerUrl,
    /// The directory with the automations' secrets: one file per secret name,
    /// flat. Empty: the default directory below `server.state`
    /// ([`crate::automation_secrets::AutomationSecretsDir`]).
    ObserverSecretsDir,
    /// Where automation scripts run: `server` on the host/server worker, or
    /// `task_image` in the published image of `runtime-automation`, which the
    /// controller runs. Empty selects automatically from the controller's
    /// image capability.
    ObserverPlacement,
    /// The system user observer scripts run as; must not be the server's.
    ObserverScriptUser,
    /// `true` runs observer scripts as the server's own user, without
    /// isolation: for a trial only.
    ObserverInsecureSameUser,
    /// Where HOME points for a local task's tools: `host` (the daemon's own,
    /// harness logins included) or `private` (on the task storage). Read on
    /// every runner start.
    LocalHome,
    /// `codex`'s configuration directory for local tasks (`CODEX_HOME`);
    /// empty leaves it to the harness.
    LocalCodexHome,
    /// Claude Code's configuration directory for local tasks
    /// (`CLAUDE_CONFIG_DIR`); empty leaves it to the harness.
    LocalClaudeConfigDir,
    /// The Claude Code profile local tasks bring their configuration
    /// directory up to date with before every start; empty, or the
    /// configuration directory itself, copies nothing.
    LocalClaudeProfileSource,
    /// How the local backend runs a task's runner: `process` (on the host)
    /// or `docker` (in a container). Read when the controller starts.
    LocalMode,
    /// The container engine of the Docker work mode: `docker` or `podman`.
    /// Read when the controller starts.
    LocalEngine,
    /// `true` lets the local controller a network server starts run tasks
    /// in the process work mode.
    LocalInsecureProcessMode,
    /// Host directories a task of this local controller may use as its
    /// workspace; not set: `server.local_workspace_roots`.
    LocalControllerWorkspaceRoots,
    /// The catalogue this local controller reads `profiles/` from when it
    /// assembles a task's environment, and `runtime/runtime-runner.yaml` and
    /// `runtime/runtime-automation.yaml` when it confirms the host files of
    /// tasks and of automation scripts; empty: the catalogue of the server
    /// that starts it (`server.catalog`).
    LocalControllerCatalog,
    /// What a local controller serving a control plane beyond this machine
    /// does with a repository address that server sends: `approve` (a new
    /// address waits for an approval on this computer) or `trust` (every
    /// address is cloned). Read when the controller starts.
    LocalRemoteRepositories,
    /// Extra command-line arguments of the harness runs, listed by harness
    /// (`claude: [--flag]`). They win over the same arguments Narsor works
    /// out itself.
    AgentArgs,
    /// The model tier (`small`, `medium`, `large`, `max`) the conductor runs
    /// on; empty is the harness's own default.
    ConductorModel,
    /// The effort (`low`, `medium`, `high`, `max`) the conductor runs with;
    /// empty is the harness's own default.
    ConductorEffort,
    /// How often the terminal interface re-reads the daemon on its own
    /// (KTD16), on top of the refreshes the live stream triggers.
    TuiRefreshInterval,
    /// The address `narsor-web` (the browser interface) listens on.
    WebBind,
    /// The server `narsor-web` passes the API to: `local` (the local daemon)
    /// or the server's URL.
    WebUpstream,
    /// Whose token `narsor-web` sends to the server: `server` (its own) or
    /// `passthrough` (the browser's).
    WebToken,
    /// `true` lets `narsor-web` check the task image for updates on its
    /// own and offer the build.
    WebImageCheck,
    /// The server the clients talk to when neither `--server` nor
    /// `NARSOR_SERVER` names one; empty is the local daemon.
    ClientServer,
    /// The owner's catalogue folder on this computer, which a client compares
    /// with the approved catalogue of the instance; not set: the folder that
    /// `server.catalog` names.
    ClientCatalog,
    /// How often a client checks the task image for updates at most;
    /// `off` (or `none`) turns the automatic check off.
    ClientImageCheckInterval,
    /// The registry prefix a task image is pushed to when the instance
    /// needs a registry image and no build recorded one; empty is not set.
    ClientImageRegistry,
}

impl SettingKey {
    /// Every setting, in the order `config show` prints them: grouped by
    /// section, in the order of [`Section::ALL`].
    pub const ALL: [SettingKey; 62] = [
        SettingKey::GlobalRoot,
        SettingKey::LogLevel,
        SettingKey::CatalogDir,
        SettingKey::StateDir,
        SettingKey::WorkDir,
        SettingKey::AgentHarness,
        SettingKey::MaxConcurrentTasks,
        SettingKey::SlotReleaseGrace,
        SettingKey::SlotReleaseReadExtension,
        SettingKey::SlotReaderIdle,
        SettingKey::UsageWaitRetry,
        SettingKey::UsageWaitMargin,
        SettingKey::DefaultProfile,
        SettingKey::LocalWorkspaceRoots,
        SettingKey::ServerMode,
        SettingKey::ServerController,
        SettingKey::ServerBind,
        SettingKey::ServerInternalBind,
        SettingKey::OidcIssuer,
        SettingKey::OidcAudience,
        SettingKey::OidcClientId,
        SettingKey::OidcClientScopes,
        SettingKey::OidcClientExtraParams,
        SettingKey::OidcClientRedirectUri,
        SettingKey::OwnerSubject,
        SettingKey::OwnerClaim,
        SettingKey::OwnerValue,
        SettingKey::OwnerMatch,
        SettingKey::TlsTermination,
        SettingKey::TrustedProxies,
        SettingKey::CorsAllowedOrigins,
        SettingKey::BootstrapEnrollmentName,
        SettingKey::BootstrapEnrollmentCodeFile,
        SettingKey::GatewaySecretFile,
        SettingKey::ObserverEnabled,
        SettingKey::ObserverServerUrl,
        SettingKey::ObserverSecretsDir,
        SettingKey::ObserverPlacement,
        SettingKey::ObserverScriptUser,
        SettingKey::ObserverInsecureSameUser,
        SettingKey::LocalHome,
        SettingKey::LocalCodexHome,
        SettingKey::LocalClaudeConfigDir,
        SettingKey::LocalClaudeProfileSource,
        SettingKey::LocalMode,
        SettingKey::LocalEngine,
        SettingKey::LocalInsecureProcessMode,
        SettingKey::LocalControllerWorkspaceRoots,
        SettingKey::LocalControllerCatalog,
        SettingKey::LocalRemoteRepositories,
        SettingKey::AgentArgs,
        SettingKey::ConductorModel,
        SettingKey::ConductorEffort,
        SettingKey::TuiRefreshInterval,
        SettingKey::WebBind,
        SettingKey::WebUpstream,
        SettingKey::WebToken,
        SettingKey::WebImageCheck,
        SettingKey::ClientServer,
        SettingKey::ClientCatalog,
        SettingKey::ClientImageCheckInterval,
        SettingKey::ClientImageRegistry,
    ];

    /// The directories that are joined to `global.root` when they are
    /// relative: the three of the server and the catalogue folder of the
    /// clients.
    pub const ROOTS: [SettingKey; 4] = [
        SettingKey::CatalogDir,
        SettingKey::StateDir,
        SettingKey::WorkDir,
        SettingKey::ClientCatalog,
    ];

    /// The path of the setting in the tree, segments joined by `.`.
    ///
    /// The one place a path is spelled: the segments, the section, the
    /// environment variable and every message derive from it.
    pub fn key(self) -> &'static str {
        match self {
            SettingKey::GlobalRoot => "global.root",
            SettingKey::LogLevel => "global.log_level",
            SettingKey::CatalogDir => "server.catalog",
            SettingKey::StateDir => "server.state",
            SettingKey::WorkDir => "server.work",
            SettingKey::AgentHarness => "server.agent_harness",
            SettingKey::MaxConcurrentTasks => "server.max_concurrent_tasks",
            SettingKey::SlotReleaseGrace => "server.slot_release_grace_secs",
            SettingKey::SlotReleaseReadExtension => "server.slot_release_read_extension_secs",
            SettingKey::SlotReaderIdle => "server.slot_reader_idle_secs",
            SettingKey::UsageWaitRetry => "server.usage_wait_retry_secs",
            SettingKey::UsageWaitMargin => "server.usage_wait_margin_secs",
            SettingKey::DefaultProfile => "server.defaults.profile",
            SettingKey::LocalWorkspaceRoots => "server.local_workspace_roots",
            SettingKey::ServerMode => "server.mode",
            SettingKey::ServerController => "server.controller",
            SettingKey::ServerBind => "server.bind",
            SettingKey::ServerInternalBind => "server.internal.bind",
            SettingKey::OidcIssuer => "server.oidc.issuer",
            SettingKey::OidcAudience => "server.oidc.audience",
            SettingKey::OidcClientId => "server.oidc.client_id",
            SettingKey::OidcClientScopes => "server.oidc.client_scopes",
            SettingKey::OidcClientExtraParams => "server.oidc.client_extra_params",
            SettingKey::OidcClientRedirectUri => "server.oidc.client_redirect_uri",
            SettingKey::OwnerSubject => "server.owner_subject",
            SettingKey::OwnerClaim => "server.owner_claim",
            SettingKey::OwnerValue => "server.owner_value",
            SettingKey::OwnerMatch => "server.owner_match",
            SettingKey::TlsTermination => "server.tls.termination",
            SettingKey::TrustedProxies => "server.tls.trusted_proxies",
            SettingKey::CorsAllowedOrigins => "server.cors_allowed_origins",
            SettingKey::BootstrapEnrollmentName => "server.bootstrap_enrollment.name",
            SettingKey::BootstrapEnrollmentCodeFile => "server.bootstrap_enrollment.code_file",
            SettingKey::GatewaySecretFile => "server.gateway_secret_file",
            SettingKey::ObserverEnabled => "server.observer.enabled",
            SettingKey::ObserverServerUrl => "server.observer.server_url",
            SettingKey::ObserverSecretsDir => "server.observer.secrets_dir",
            SettingKey::ObserverPlacement => "server.observer.placement",
            SettingKey::ObserverScriptUser => "server.observer.script_user",
            SettingKey::ObserverInsecureSameUser => "server.observer.insecure_same_user",
            SettingKey::LocalHome => "controller.local.home",
            SettingKey::LocalCodexHome => "controller.local.codex_home",
            SettingKey::LocalClaudeConfigDir => "controller.local.claude_config_dir",
            SettingKey::LocalClaudeProfileSource => "controller.local.claude_profile_source",
            SettingKey::LocalMode => "controller.local.mode",
            SettingKey::LocalEngine => "controller.local.engine",
            SettingKey::LocalInsecureProcessMode => "controller.local.insecure_process_mode",
            SettingKey::LocalControllerWorkspaceRoots => "controller.local.workspace_roots",
            SettingKey::LocalControllerCatalog => "controller.local.catalog",
            SettingKey::LocalRemoteRepositories => "controller.local.remote_repositories",
            SettingKey::AgentArgs => "runner.agent_args",
            SettingKey::ConductorModel => "runner.conductor.model",
            SettingKey::ConductorEffort => "runner.conductor.effort",
            SettingKey::TuiRefreshInterval => "tui.refresh_interval",
            SettingKey::WebBind => "web.bind",
            SettingKey::WebUpstream => "web.upstream",
            SettingKey::WebToken => "web.token",
            SettingKey::WebImageCheck => "web.image_check",
            SettingKey::ClientServer => "client.server",
            SettingKey::ClientCatalog => "client.catalog",
            SettingKey::ClientImageCheckInterval => "client.image.check_interval",
            SettingKey::ClientImageRegistry => "client.image.registry",
        }
    }

    /// The key of the flat layout this setting replaces, `None` for a setting
    /// that had none (`global.root` was only the `--root` flag).
    ///
    /// The one list of the old names: the startup warning about an
    /// un-migrated configuration (R26) and the comments `init` writes (R19)
    /// both read it, so they cannot disagree.
    pub fn former_key(self) -> Option<&'static str> {
        Some(match self {
            SettingKey::GlobalRoot
            | SettingKey::ServerInternalBind
            | SettingKey::OidcClientId
            | SettingKey::OidcClientScopes
            | SettingKey::OidcClientExtraParams
            | SettingKey::OidcClientRedirectUri
            | SettingKey::OwnerClaim
            | SettingKey::OwnerValue
            | SettingKey::OwnerMatch
            | SettingKey::ServerController
            | SettingKey::BootstrapEnrollmentName
            | SettingKey::BootstrapEnrollmentCodeFile
            | SettingKey::GatewaySecretFile
            | SettingKey::LocalMode
            | SettingKey::LocalEngine
            | SettingKey::LocalInsecureProcessMode
            | SettingKey::LocalControllerWorkspaceRoots
            | SettingKey::LocalControllerCatalog
            | SettingKey::LocalRemoteRepositories
            | SettingKey::SlotReleaseGrace
            | SettingKey::SlotReleaseReadExtension
            | SettingKey::SlotReaderIdle
            | SettingKey::UsageWaitRetry
            | SettingKey::UsageWaitMargin
            | SettingKey::WebImageCheck
            | SettingKey::ClientServer
            | SettingKey::ClientCatalog
            | SettingKey::ClientImageCheckInterval
            | SettingKey::ClientImageRegistry => return None,
            SettingKey::LogLevel => "log_level",
            SettingKey::CatalogDir => "catalog_dir",
            SettingKey::StateDir => "state_dir",
            SettingKey::WorkDir => "work_dir",
            SettingKey::AgentHarness => "agent_harness",
            SettingKey::MaxConcurrentTasks => "max_concurrent_tasks",
            SettingKey::DefaultProfile => "default_profile",
            SettingKey::LocalWorkspaceRoots => "local_workspace_roots",
            SettingKey::ServerMode => "server_mode",
            SettingKey::ServerBind => "server_bind",
            SettingKey::OidcIssuer => "oidc_issuer",
            SettingKey::OidcAudience => "oidc_audience",
            SettingKey::OwnerSubject => "owner_subject",
            SettingKey::TlsTermination => "tls_termination",
            SettingKey::TrustedProxies => "trusted_proxies",
            SettingKey::CorsAllowedOrigins => "cors_allowed_origins",
            SettingKey::ObserverEnabled => "observer_worker",
            SettingKey::ObserverServerUrl => "observer_worker_server",
            SettingKey::ObserverSecretsDir => "observer_secrets_dir",
            SettingKey::ObserverPlacement => return None,
            SettingKey::ObserverScriptUser => "observer_script_user",
            SettingKey::ObserverInsecureSameUser => "observer_insecure_same_user",
            SettingKey::LocalHome => "local_home",
            SettingKey::LocalCodexHome => "local_codex_home",
            SettingKey::LocalClaudeConfigDir => "local_claude_config_dir",
            SettingKey::LocalClaudeProfileSource => "local_claude_profile_source",
            SettingKey::AgentArgs => "agent_args",
            SettingKey::ConductorModel => "conductor_model",
            SettingKey::ConductorEffort => "conductor_effort",
            SettingKey::TuiRefreshInterval => "tui_refresh_interval",
            SettingKey::WebBind => "web_bind",
            SettingKey::WebUpstream => "web_upstream",
            SettingKey::WebToken => "web_token",
        })
    }

    /// The segments of the path, from the section down to the leaf.
    pub fn segments(self) -> impl Iterator<Item = &'static str> {
        self.key().split('.')
    }

    /// The section that owns the setting: the first segment of its path.
    pub fn section(self) -> Section {
        let root = self.segments().next().expect("a path has a first segment");
        Section::from_name(root).expect("every path starts with a section")
    }

    /// The setting at this dotted path, if there is one.
    pub fn from_key(key: &str) -> Option<SettingKey> {
        SettingKey::ALL.into_iter().find(|entry| entry.key() == key)
    }

    /// Whether this dotted path names a group of settings (a section or a
    /// mapping inside one) rather than a setting.
    pub fn is_group(path: &str) -> bool {
        SettingKey::ALL.iter().any(|entry| {
            entry
                .key()
                .strip_prefix(path)
                .is_some_and(|rest| rest.starts_with('.'))
        })
    }

    /// The environment variable that carries it: [`ENV_PREFIX`] plus the
    /// upper-cased path segments joined by `__` (`server.oidc.issuer` is
    /// `NARSOR_SERVER__OIDC__ISSUER`).
    ///
    /// Derived mechanically from the path so that the mapping is total (R6)
    /// and so that a new setting cannot arrive without one.
    pub fn env_var(self) -> String {
        env_var_of(self.key())
    }

    /// Whether the value is masked when printed.
    ///
    /// No setting is sensitive in this version; the flag exists because
    /// sensitivity has to be an attribute of the entry rather than a rule
    /// guessed from the key's name (R11).
    pub fn is_sensitive(self) -> bool {
        match self {
            SettingKey::GlobalRoot
            | SettingKey::LogLevel
            | SettingKey::CatalogDir
            | SettingKey::StateDir
            | SettingKey::WorkDir
            | SettingKey::AgentHarness
            | SettingKey::MaxConcurrentTasks
            | SettingKey::SlotReleaseGrace
            | SettingKey::SlotReleaseReadExtension
            | SettingKey::SlotReaderIdle
            | SettingKey::UsageWaitRetry
            | SettingKey::UsageWaitMargin
            | SettingKey::DefaultProfile
            | SettingKey::LocalWorkspaceRoots
            | SettingKey::ServerMode
            | SettingKey::ServerController
            | SettingKey::ServerBind
            | SettingKey::ServerInternalBind
            | SettingKey::OidcIssuer
            | SettingKey::OidcAudience
            | SettingKey::OidcClientId
            | SettingKey::OidcClientScopes
            | SettingKey::OidcClientExtraParams
            | SettingKey::OidcClientRedirectUri
            | SettingKey::OwnerSubject
            | SettingKey::OwnerClaim
            | SettingKey::OwnerValue
            | SettingKey::OwnerMatch
            | SettingKey::TlsTermination
            | SettingKey::TrustedProxies
            | SettingKey::CorsAllowedOrigins
            | SettingKey::BootstrapEnrollmentName
            | SettingKey::BootstrapEnrollmentCodeFile
            | SettingKey::GatewaySecretFile
            | SettingKey::ObserverEnabled
            | SettingKey::ObserverServerUrl
            | SettingKey::ObserverSecretsDir
            | SettingKey::ObserverPlacement
            | SettingKey::ObserverScriptUser
            | SettingKey::ObserverInsecureSameUser
            | SettingKey::LocalHome
            | SettingKey::LocalCodexHome
            | SettingKey::LocalClaudeConfigDir
            | SettingKey::LocalClaudeProfileSource
            | SettingKey::LocalMode
            | SettingKey::LocalEngine
            | SettingKey::LocalInsecureProcessMode
            | SettingKey::LocalControllerWorkspaceRoots
            | SettingKey::LocalControllerCatalog
            | SettingKey::LocalRemoteRepositories
            | SettingKey::AgentArgs
            | SettingKey::ConductorModel
            | SettingKey::ConductorEffort
            | SettingKey::TuiRefreshInterval
            | SettingKey::WebBind
            | SettingKey::WebUpstream
            | SettingKey::WebToken
            | SettingKey::WebImageCheck
            | SettingKey::ClientServer
            | SettingKey::ClientCatalog
            | SettingKey::ClientImageCheckInterval
            | SettingKey::ClientImageRegistry => false,
        }
    }

    /// The value in force when nothing else provides one (R1).
    ///
    /// The logging level is `off` rather than `info` on purpose: with
    /// `RUST_LOG` unset today no subscriber is installed and every subcommand
    /// is silent (see `src/main.rs`). A built-in of `info` would turn logging
    /// on for every command at once and make `tui` create a data directory and
    /// a log file on every run — a change of behaviour no requirement asks for.
    ///
    /// The catalogue is `.`, the root itself (R23). The state and work
    /// roots are `state` and `work` below it (KTD6): every binary keeps its
    /// own directory below them, apart from the catalogue.
    pub fn built_in(self) -> SettingValue {
        match self {
            SettingKey::GlobalRoot => SettingValue::Path(PathBuf::from(DEFAULT_ROOT)),
            // Resolution takes the value of `server.catalog` when nothing sets
            // the folder of the clients (`crate::config::resolve`).
            SettingKey::CatalogDir | SettingKey::ClientCatalog => {
                SettingValue::Path(PathBuf::from("."))
            }
            SettingKey::StateDir => SettingValue::Path(PathBuf::from("state")),
            SettingKey::WorkDir => SettingValue::Path(PathBuf::from("work")),
            SettingKey::AgentHarness => SettingValue::Text(CLAUDE_CODE.to_string()),
            SettingKey::MaxConcurrentTasks => SettingValue::Text("1".to_string()),
            SettingKey::LogLevel => SettingValue::Text(LOG_OFF.to_string()),
            SettingKey::TuiRefreshInterval => {
                SettingValue::Duration(Some(DEFAULT_TUI_REFRESH_SECS))
            }
            SettingKey::DefaultProfile => SettingValue::Text("default".to_string()),
            SettingKey::ServerMode => SettingValue::Text(SERVER_MODE_TRUSTED.to_string()),
            SettingKey::ServerBind => SettingValue::Text(DEFAULT_SERVER_BIND.to_string()),
            SettingKey::TlsTermination => SettingValue::Text(TLS_TERMINATION_NONE.to_string()),
            SettingKey::OwnerClaim => SettingValue::Text(DEFAULT_OWNER_CLAIM.to_string()),
            SettingKey::OwnerMatch => SettingValue::Text(OWNER_MATCH_FIRST_BINDING.to_string()),
            SettingKey::LocalHome => SettingValue::Text(DEFAULT_LOCAL_HOME.to_string()),
            SettingKey::LocalMode => SettingValue::Text(DEFAULT_LOCAL_MODE.to_string()),
            SettingKey::LocalEngine => SettingValue::Text(DEFAULT_LOCAL_ENGINE.to_string()),
            SettingKey::LocalRemoteRepositories => {
                SettingValue::Text(DEFAULT_REMOTE_REPOSITORIES.to_string())
            }
            SettingKey::SlotReleaseGrace => {
                SettingValue::Duration(Some(DEFAULT_SLOT_RELEASE_GRACE_SECS))
            }
            SettingKey::SlotReleaseReadExtension => {
                SettingValue::Duration(Some(DEFAULT_SLOT_RELEASE_READ_EXTENSION_SECS))
            }
            SettingKey::SlotReaderIdle => SettingValue::Duration(Some(DEFAULT_SLOT_READER_IDLE_SECS)),
            SettingKey::UsageWaitRetry => SettingValue::Duration(Some(DEFAULT_USAGE_WAIT_RETRY_SECS)),
            SettingKey::UsageWaitMargin => {
                SettingValue::Duration(Some(DEFAULT_USAGE_WAIT_MARGIN_SECS))
            }
            SettingKey::ObserverEnabled
            | SettingKey::ObserverInsecureSameUser
            | SettingKey::LocalInsecureProcessMode => {
                SettingValue::Text("false".to_string())
            }
            SettingKey::WebBind => SettingValue::Text(DEFAULT_WEB_BIND.to_string()),
            SettingKey::WebUpstream => SettingValue::Text(WEB_UPSTREAM_LOCAL.to_string()),
            SettingKey::WebToken => SettingValue::Text(WEB_TOKEN_SERVER.to_string()),
            SettingKey::WebImageCheck => SettingValue::Text("true".to_string()),
            SettingKey::ClientImageCheckInterval => {
                SettingValue::Duration(Some(DEFAULT_IMAGE_CHECK_INTERVAL_SECS))
            }
            // Empty text is "not set": network mode refuses to start without
            // the ones it needs (`crate::auth::SecuritySettings::validate`).
            SettingKey::OidcIssuer
            | SettingKey::OidcAudience
            | SettingKey::OidcClientId
            | SettingKey::OidcClientScopes
            | SettingKey::OidcClientExtraParams
            | SettingKey::OidcClientRedirectUri
            | SettingKey::OwnerSubject
            | SettingKey::OwnerValue
            | SettingKey::ServerInternalBind
            // Not set: a trusted server's `local`; a network server refuses
            // to start (`narsor-server`'s configuration step).
            | SettingKey::ServerController
            | SettingKey::BootstrapEnrollmentName
            | SettingKey::BootstrapEnrollmentCodeFile
            | SettingKey::GatewaySecretFile
            | SettingKey::AgentArgs
            | SettingKey::ConductorModel
            | SettingKey::ConductorEffort
            | SettingKey::TrustedProxies
            | SettingKey::CorsAllowedOrigins
            | SettingKey::LocalWorkspaceRoots
            | SettingKey::LocalControllerWorkspaceRoots
            | SettingKey::LocalControllerCatalog
            | SettingKey::LocalCodexHome
            | SettingKey::LocalClaudeConfigDir
            | SettingKey::LocalClaudeProfileSource
            | SettingKey::ObserverServerUrl
            | SettingKey::ObserverSecretsDir
            | SettingKey::ObserverPlacement
            | SettingKey::ObserverScriptUser
            | SettingKey::ClientServer
            | SettingKey::ClientImageRegistry => SettingValue::Text(String::new()),
        }
    }

    /// Whether the value is a list, which the file may also write as a YAML
    /// sequence and the environment writes comma-separated.
    pub fn is_list(self) -> bool {
        matches!(
            self,
            SettingKey::TrustedProxies
                | SettingKey::CorsAllowedOrigins
                | SettingKey::LocalWorkspaceRoots
                | SettingKey::LocalControllerWorkspaceRoots
                | SettingKey::OidcClientScopes
                | SettingKey::OidcClientExtraParams
        )
    }

    /// Whether the value is a duration, which the file may also write as a
    /// bare number of seconds or as an explicit null.
    pub fn is_duration(self) -> bool {
        matches!(
            self,
            SettingKey::TuiRefreshInterval | SettingKey::ClientImageCheckInterval
        ) || self.is_slot_period()
    }

    /// Whether the value is a slot-release or usage-wait period: a duration
    /// of 1 to [`MAX_SLOT_PERIOD_SECS`] seconds, without "no limit".
    pub fn is_slot_period(self) -> bool {
        matches!(
            self,
            SettingKey::SlotReleaseGrace
                | SettingKey::SlotReleaseReadExtension
                | SettingKey::SlotReaderIdle
                | SettingKey::UsageWaitRetry
                | SettingKey::UsageWaitMargin
        )
    }

    /// Whether the value is a boolean, which the file may also write as a
    /// YAML `true`/`false`.
    pub fn is_bool(self) -> bool {
        matches!(
            self,
            SettingKey::ObserverEnabled
                | SettingKey::ObserverInsecureSameUser
                | SettingKey::LocalInsecureProcessMode
                | SettingKey::WebImageCheck
        )
    }
}

impl fmt::Display for SettingKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.key())
    }
}

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

/// The value of one setting, in the shape that setting takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingValue {
    /// A filesystem path.
    Path(PathBuf),
    /// A word out of a closed set — a harness name, a logging level.
    Text(String),
    /// A number of seconds, or `None` for "no limit at all".
    Duration(Option<u64>),
}

impl SettingValue {
    /// The path, for the settings that are one.
    pub fn as_path(&self) -> Option<&Path> {
        match self {
            SettingValue::Path(path) => Some(path),
            _ => None,
        }
    }

    /// The text, for the settings that are one.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            SettingValue::Text(text) => Some(text),
            _ => None,
        }
    }

    /// The number of seconds, for the settings that are a duration.
    ///
    /// The outer `Option` says "this is not a duration"; the inner one says
    /// "no limit".
    pub fn as_duration(&self) -> Option<Option<u64>> {
        match self {
            SettingValue::Duration(seconds) => Some(*seconds),
            _ => None,
        }
    }
}

impl fmt::Display for SettingValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SettingValue::Path(path) => write!(formatter, "{}", path.display()),
            SettingValue::Text(text) => formatter.write_str(text),
            SettingValue::Duration(Some(seconds)) => write!(formatter, "{seconds}s"),
            SettingValue::Duration(None) => formatter.write_str(NO_LIMIT),
        }
    }
}

/// Renders a value for a human, masking it when the entry says it is sensitive.
///
/// Takes the flag rather than the [`SettingKey`] so that masking stays an
/// attribute of the entry (R11) and stays testable while no real setting is
/// sensitive.
pub fn render_value(value: &SettingValue, sensitive: bool) -> String {
    if sensitive {
        MASK.to_string()
    } else {
        value.to_string()
    }
}

// ---------------------------------------------------------------------------
// Where a value came from
// ---------------------------------------------------------------------------

/// Where the effective value of one setting came from.
///
/// Each variant carries the concrete thing rather than a category, because the
/// question this whole layer answers is "where did *this* value come from" and
/// "file" alone does not answer it (R8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A command-line flag, by the name the operator typed.
    Flag(&'static str),
    /// An environment variable, by name.
    Env(String),
    /// The configuration file that won the cascade, by path.
    File(PathBuf),
    /// Nothing provided one; this is the value compiled into the binary.
    BuiltIn,
}

impl Source {
    /// The word printed in the source column.
    pub fn label(&self) -> &'static str {
        match self {
            Source::Flag(_) => "flag",
            Source::Env(_) => "env",
            Source::File(_) => "file",
            Source::BuiltIn => "built-in",
        }
    }

    /// The concrete thing behind the word — `None` for a built-in, which has
    /// nothing to name.
    pub fn detail(&self) -> Option<String> {
        match self {
            Source::Flag(flag) => Some((*flag).to_string()),
            Source::Env(name) => Some(name.clone()),
            Source::File(path) => Some(path.display().to_string()),
            Source::BuiltIn => None,
        }
    }
}

impl fmt::Display for Source {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.detail() {
            Some(detail) => write!(formatter, "{} ({})", self.label(), detail),
            None => formatter.write_str(self.label()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_environment_variable_is_derived_from_the_path_and_distinct() {
        let mut names = Vec::new();
        for key in SettingKey::ALL {
            let variable = key.env_var();
            let expected: Vec<String> = key.segments().map(str::to_uppercase).collect();
            assert_eq!(
                variable,
                format!("{ENV_PREFIX}{}", expected.join("__")),
                "{key}: one `__` between each path segment"
            );
            names.push(variable);
        }
        assert_eq!(
            SettingKey::OidcIssuer.env_var(),
            "NARSOR_SERVER__OIDC__ISSUER"
        );
        assert_eq!(
            SettingKey::AgentArgs.env_var(),
            AGENT_ARGS_ENV,
            "the runner contract variable is the derived name of runner.agent_args"
        );

        names.sort();
        let before = names.len();
        names.dedup();
        assert_eq!(
            before,
            names.len(),
            "two settings must not share a variable"
        );
    }

    #[test]
    fn every_path_starts_with_its_section_and_no_leaf_is_also_a_group() {
        for key in SettingKey::ALL {
            assert_eq!(
                key.segments().next(),
                Some(key.section().name()),
                "{key}: the first segment is the section"
            );
            assert_eq!(SettingKey::from_key(key.key()), Some(key));
            assert!(
                !SettingKey::is_group(key.key()),
                "{key} is a setting and also a group of settings"
            );
            for other in SettingKey::ALL {
                if other != key {
                    assert_ne!(other.key(), key.key(), "{key} is registered twice");
                }
            }
        }
        assert!(SettingKey::is_group("server.oidc"));
        assert!(SettingKey::is_group("server"));
        assert!(!SettingKey::is_group("server.oid"));
    }

    #[test]
    fn the_built_in_roots_put_state_and_work_below_the_root() {
        // R23: the root is ./.narsor and the catalogue is the root itself;
        // KTD6: state and work are directories of their own below it.
        assert_eq!(
            SettingKey::GlobalRoot.built_in(),
            SettingValue::Path(PathBuf::from("./.narsor"))
        );
        for (directory, expected) in [
            (SettingKey::CatalogDir, "."),
            (SettingKey::StateDir, "state"),
            (SettingKey::WorkDir, "work"),
        ] {
            assert_eq!(
                directory.built_in(),
                SettingValue::Path(PathBuf::from(expected)),
                "{directory}"
            );
        }
        // D-N: `info` would turn logging on for every subcommand at once.
        assert_eq!(
            SettingKey::LogLevel.built_in(),
            SettingValue::Text("off".to_string())
        );
    }

    #[test]
    fn a_source_renders_its_concrete_origin_and_a_built_in_renders_one_word() {
        let file = Source::File(PathBuf::from("/etc/narsor/config.yaml"));
        assert_eq!(file.to_string(), "file (/etc/narsor/config.yaml)");
        assert_eq!(Source::BuiltIn.to_string(), "built-in");
        assert_eq!(Source::Flag("--root").to_string(), "flag (--root)");
        assert_eq!(
            Source::Env("NARSOR_SERVER__STATE".to_string()).to_string(),
            "env (NARSOR_SERVER__STATE)"
        );
    }

    #[test]
    fn masking_is_an_attribute_of_the_entry_never_a_guess_about_the_value() {
        let value = SettingValue::Text("token-abc123".to_string());
        assert_eq!(render_value(&value, true), MASK);
        assert_eq!(render_value(&value, false), "token-abc123");
    }

    #[test]
    fn a_duration_renders_seconds_or_the_word_for_no_limit() {
        assert_eq!(SettingValue::Duration(Some(1800)).to_string(), "1800s");
        assert_eq!(SettingValue::Duration(None).to_string(), NO_LIMIT);
    }
}
