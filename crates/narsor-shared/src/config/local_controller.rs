//! What the server hands the local controller it starts (R21).
//!
//! The controller owns the `controller` section; the server does not parse
//! it. The server passes on what decides that section instead: the file
//! that won its own cascade (`--config <file>`, or `--no-config` when no file
//! won, so the child cannot find a file that appeared later) and its own
//! variables of the controller's sections (`NARSOR_GLOBAL__*`,
//! `NARSOR_CONTROLLER__*`). Every other `NARSOR_*` variable stays behind.
//!
//! [`resolve`] is what the controller resolves from exactly that, which
//! lets the server check the controller's configuration before it binds
//! its API, and refuse to start on its errors, without starting it.

use std::ffi::OsString;
use std::path::Path;

use super::cascade::ConfigCascade;
use super::check::Problem;
use super::resolve::{self, Environment, Flags, Resolved};
use super::scope::Scope;
use super::settings::{SettingKey, Source, ENV_PREFIX};

/// The controller's scope.
pub const SCOPE: Scope = Scope::CONTROLLER;

/// What a task of a network server's controller in the process work mode
/// can do; follows "a task".
pub const PROCESS_MODE_RISK: &str = "runs as the server's account and can read the server's \
                                     state, other tasks and the automation secrets";

/// The prefixes of the variables the server forwards to its controller:
/// one per section of [`SCOPE`].
pub fn forwarded_prefixes() -> Vec<String> {
    debug_assert!(
        SCOPE.extra().is_empty(),
        "an extra setting of the controller would need its variable forwarded by name"
    );
    SCOPE
        .sections()
        .iter()
        .map(|section| section.env_prefix())
        .collect()
}

/// Whether the server hands the variable `name` to its controller: every
/// variable outside the `NARSOR_` namespace (the child's own preparation
/// decides about those), and of that namespace only the controller's
/// sections.
pub fn is_forwarded(name: &str) -> bool {
    !name.starts_with(ENV_PREFIX)
        || forwarded_prefixes()
            .iter()
            .any(|prefix| name.starts_with(prefix.as_str()))
}

/// The part of `environment` the controller child gets.
pub fn forwarded_environment(environment: &Environment) -> Environment {
    environment
        .iter()
        .filter(|(name, _)| is_forwarded(name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// The controller arguments that name its configuration file: the server's
/// winning `file`, or `--no-config` when none won.
pub fn config_args(file: Option<&Path>) -> Vec<OsString> {
    match file {
        Some(path) => vec!["--config".into(), path.as_os_str().to_owned()],
        None => vec!["--no-config".into()],
    }
}

/// The `narsor-controller local` arguments naming the state and work
/// roots (`server.state`, `server.work`). The controller appends its own
/// directory name to each (KTD7): whoever starts it never constructs its
/// paths.
pub fn root_args(state_root: &Path, work_root: Option<&Path>) -> Vec<OsString> {
    let mut args = vec!["--state-root".into(), state_root.as_os_str().to_owned()];
    if let Some(work_root) = work_root {
        args.push("--work-root".into());
        args.push(work_root.as_os_str().to_owned());
    }
    args
}

/// The controller's configuration from `file` (none: no file at all) and
/// the variables of `environment` the controller reads.
///
/// The controller started with [`config_args`] resolves exactly this, and
/// the server's pre-start check calls it with the same file and its own
/// environment.
pub fn resolve(file: Option<&Path>, environment: &Environment) -> Resolved {
    let cascade = ConfigCascade::with_dirs(file.map(Path::to_path_buf), None, None);
    resolve::resolve_with(
        &Flags::default(),
        &forwarded_environment(environment),
        &cascade,
        SCOPE,
    )
}

/// How the local backend runs a task's runner (`controller.local.mode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LocalMode {
    /// A `narsor-runner` process on the host, as local tasks have always run.
    #[default]
    Process,
    /// A `narsor-runner` in a Docker container on the local daemon, built
    /// from the task image the control plane sealed into the task.
    Docker,
}

impl LocalMode {
    /// The word in configuration.
    pub fn as_str(self) -> &'static str {
        match self {
            LocalMode::Process => "process",
            LocalMode::Docker => "docker",
        }
    }
}

/// The container engine of the Docker work mode (`controller.local.engine`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum ContainerEngine {
    /// The `docker` CLI against a rootful Docker daemon.
    #[default]
    Docker,
    /// The `podman` CLI, rootless or rootful.
    Podman,
}

impl ContainerEngine {
    /// The word in configuration, which is also the CLI program.
    pub fn as_str(self) -> &'static str {
        match self {
            ContainerEngine::Docker => "docker",
            ContainerEngine::Podman => "podman",
        }
    }

    /// The engine whose image store has the daemon id `daemon_id`: Podman
    /// for an id [`podman_daemon_id`] made, else Docker.
    pub fn of_daemon_id(daemon_id: &str) -> Self {
        if daemon_id.starts_with(PODMAN_DAEMON_ID_PREFIX) {
            ContainerEngine::Podman
        } else {
            ContainerEngine::Docker
        }
    }

    /// The engine a configuration word names; `None` for any other word.
    pub fn from_name(name: &str) -> Option<Self> {
        [ContainerEngine::Docker, ContainerEngine::Podman]
            .into_iter()
            .find(|engine| engine.as_str() == name)
    }
}

/// How a Podman daemon id starts; Docker's ids never do.
const PODMAN_DAEMON_ID_PREFIX: &str = "podman-";

/// The file that tells this machine apart from a clone with the same
/// hostname, for [`podman_daemon_id`].
pub const MACHINE_ID_FILE: &str = "/etc/machine-id";

/// The warning for a rootless Podman engine whose user has no systemd
/// linger: logging out, or the user's service manager stopping, then ends
/// the user's containers and with them the running tasks. `None` for
/// Docker, for root, for an unknown user and when linger is on.
/// `linger_marker_exists` asks whether systemd's linger marker of the
/// user (`/var/lib/systemd/linger/<user>`) exists.
pub fn linger_warning(
    engine: ContainerEngine,
    euid: u32,
    user: Option<&str>,
    linger_marker_exists: &dyn Fn(&Path) -> bool,
) -> Option<String> {
    if engine != ContainerEngine::Podman || euid == 0 {
        return None;
    }
    let user = user.filter(|user| !user.is_empty() && !user.contains('/'))?;
    let marker = Path::new("/var/lib/systemd/linger").join(user);
    if linger_marker_exists(&marker) {
        return None;
    }
    Some(format!(
        "rootless Podman runs the task containers in the session of user '{user}', which has \
         no systemd linger: logging out or stopping that session ends the running tasks. Turn \
         linger on with: loginctl enable-linger {user}"
    ))
}

/// [`linger_warning`] for this process: its effective uid, its user
/// (`USER`, else `LOGNAME`) and the real linger marker.
pub fn host_linger_warning(engine: ContainerEngine) -> Option<String> {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .ok();
    linger_warning(engine, euid, user.as_deref(), &|path| path.exists())
}

/// The `podman info --format` template whose output
/// [`podman_daemon_id`] reads.
pub const PODMAN_IDENTITY_FORMAT: &str =
    r#"{"hostname":{{json .Host.Hostname}},"graph_root":{{json .Store.GraphRoot}}}"#;

/// The daemon id of a Podman image store, from this machine's id and the
/// output of `podman info --format` [`PODMAN_IDENTITY_FORMAT`]: `podman-`
/// and 32 hex digits of a SHA-256 over the three. Rootless Podman has no
/// daemon id of its own; the graph root names the user's image store, the
/// machine id and hostname the machine. `None` when the output cannot be
/// read.
pub fn podman_daemon_id(machine_id: &str, identity_output: &str) -> Option<String> {
    use sha2::{Digest as _, Sha256};

    let identity: serde_json::Value = serde_json::from_str(identity_output.trim()).ok()?;
    let hostname = identity["hostname"].as_str()?;
    let graph_root = identity["graph_root"]
        .as_str()
        .filter(|root| !root.is_empty())?;
    let mut hasher = Sha256::new();
    for part in [machine_id.trim(), hostname, graph_root] {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    let hex: String = hasher
        .finalize()
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(format!("{PODMAN_DAEMON_ID_PREFIX}{hex}"))
}

/// What a local controller serving a control plane beyond this machine
/// does with a repository address that server sends
/// (`controller.local.remote_repositories`). Only this computer sets it: no
/// server, API or wire path can change it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum RemoteRepositories {
    /// A new address waits until it is approved on this computer.
    #[default]
    Approve,
    /// Every address the server sends is cloned.
    Trust,
}

impl RemoteRepositories {
    /// The word in configuration.
    pub fn as_str(self) -> &'static str {
        match self {
            RemoteRepositories::Approve => "approve",
            RemoteRepositories::Trust => "trust",
        }
    }
}

/// The repository address mode: `flag` when given, else
/// `controller.local.remote_repositories` (its variable, else the file),
/// else `approve`.
pub fn remote_repositories(
    config: &Resolved,
    flag: Option<RemoteRepositories>,
) -> RemoteRepositories {
    flag.unwrap_or_else(|| match config.text(SettingKey::LocalRemoteRepositories) {
        Some("trust") => RemoteRepositories::Trust,
        _ => RemoteRepositories::Approve,
    })
}

/// The `narsor-controller local` defaults the server passes: `--network-server`,
/// one `--default-workspace-root` per root, `--default-catalog` and
/// `--automation-secrets-dir`.
pub fn default_args(
    network_server: bool,
    workspace_roots: &[String],
    catalog: &std::path::Path,
    automation_secrets: &std::path::Path,
) -> Vec<OsString> {
    let mut args = Vec::new();
    if network_server {
        args.push("--network-server".into());
    }
    args.push("--default-catalog".into());
    args.push(catalog.as_os_str().into());
    for root in workspace_roots {
        args.push("--default-workspace-root".into());
        args.push(root.into());
    }
    args.push("--automation-secrets-dir".into());
    args.push(automation_secrets.as_os_str().into());
    args
}

/// `controller.local.catalog` when it names a directory, else `default`.
pub fn catalog(config: &Resolved, default: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    config
        .text(SettingKey::LocalControllerCatalog)
        .filter(|dir| !dir.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| default.map(std::path::Path::to_path_buf))
}

/// `controller.local.mode` when something set it, else `default`.
pub fn work_mode(config: &Resolved, default: LocalMode) -> LocalMode {
    match config.source(SettingKey::LocalMode) {
        Source::BuiltIn => default,
        _ => config.local_mode(),
    }
}

/// `controller.local.workspace_roots` when something set it (an empty list
/// too), else `default`.
pub fn workspace_roots(config: &Resolved, default: &[String]) -> Vec<String> {
    match config.source(SettingKey::LocalControllerWorkspaceRoots) {
        Source::BuiltIn => default.to_vec(),
        _ => config.list(SettingKey::LocalControllerWorkspaceRoots),
    }
}

/// The work mode of a network server's local controller: Docker by default
/// (R7); the process mode needs the consent (R8), else `Err`.
pub fn network_child_mode(config: &Resolved) -> Result<LocalMode, Problem> {
    let mode = work_mode(config, LocalMode::Docker);
    let consent = SettingKey::LocalInsecureProcessMode;
    if mode == LocalMode::Process && config.text(consent) != Some("true") {
        return Err(Problem::at(
            consent,
            format!(
                "{} is 'process' (from {}) for the local controller of a network server: a \
                 task {PROCESS_MODE_RISK}. Remove {} to run tasks in Docker, or accept the risk \
                 with {consent}: true",
                SettingKey::LocalMode,
                config.source(SettingKey::LocalMode),
                SettingKey::LocalMode,
            ),
        ));
    }
    Ok(mode)
}

/// The rules between the controller's settings that need nothing but the
/// configuration and the work mode the controller uses (see [`work_mode`]):
/// the controller refuses to start on them, its `--check-config` reports
/// them, and a server checks them before it starts its controller.
///
/// A container always runs with a private HOME on task storage (KTD5), so a
/// `host` HOME somebody set explicitly cannot go with Docker mode. The
/// built-in `host` does not count: Docker mode replaces it.
pub fn problems(config: &Resolved, mode: LocalMode) -> Vec<Problem> {
    let mut problems = Vec::new();
    let home_source = config.source(SettingKey::LocalHome);
    if mode == LocalMode::Docker
        && config.text(SettingKey::LocalHome) == Some("host")
        && !matches!(home_source, Source::BuiltIn)
    {
        problems.push(Problem::at(
            SettingKey::LocalHome,
            format!(
                "the work mode is 'docker' ({}) but {} is 'host' (from {home_source}): a \
                 container always runs with a private HOME on task storage. Remove {} or set \
                 it to 'private'",
                SettingKey::LocalMode,
                SettingKey::LocalHome,
                SettingKey::LocalHome,
            ),
        ));
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::file::value_from_text;
    use narsor_protocol::controller::daemon_id_problem;

    fn resolved(variables: &[(&str, &str)]) -> Resolved {
        let environment: Environment = variables
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        resolve(None, &environment)
    }

    #[test]
    fn the_container_engine_is_docker_unless_podman_is_named() {
        for (variables, expected) in [
            (vec![], ContainerEngine::Docker),
            (
                vec![("NARSOR_CONTROLLER__LOCAL__ENGINE", "podman")],
                ContainerEngine::Podman,
            ),
            (
                vec![("NARSOR_CONTROLLER__LOCAL__ENGINE", "docker")],
                ContainerEngine::Docker,
            ),
        ] {
            assert_eq!(
                resolved(&variables).local_engine(),
                expected,
                "{variables:?}"
            );
        }
    }

    #[test]
    fn the_podman_daemon_id_names_the_machine_and_the_image_store() {
        let identity =
            r#"{"hostname":"build-1","graph_root":"/home/u/.local/share/containers/storage"}"#;
        let id = podman_daemon_id("abc123\n", identity).expect("an id");

        assert!(
            id.starts_with("podman-") && id.len() == "podman-".len() + 32,
            "{id}"
        );
        assert_eq!(daemon_id_problem(&id), None, "{id}");
        assert_eq!(podman_daemon_id("abc123", identity), Some(id.clone()));
        let clone = podman_daemon_id("def456", identity).unwrap();
        assert_ne!(clone, id, "a cloned machine with the same hostname differs");
        let other_store = podman_daemon_id(
            "abc123",
            r#"{"hostname":"build-1","graph_root":"/var/lib/containers/storage"}"#,
        )
        .unwrap();
        assert_ne!(other_store, id);
        assert_eq!(podman_daemon_id("abc123", "Error: no podman"), None);
    }

    #[test]
    fn only_rootless_podman_without_linger_is_warned() {
        let lingering = "/var/lib/systemd/linger/u";
        // (engine, effective uid, user, linger marker that exists, warned)
        let cases = [
            (ContainerEngine::Podman, 1000, Some("u"), None, true),
            (
                ContainerEngine::Podman,
                1000,
                Some("u"),
                Some(lingering),
                false,
            ),
            (ContainerEngine::Podman, 0, Some("root"), None, false),
            (ContainerEngine::Docker, 1000, Some("u"), None, false),
            (ContainerEngine::Podman, 1000, None, None, false),
        ];
        for (engine, euid, user, marker, warned) in cases {
            let exists = |path: &Path| marker.is_some_and(|marker| path == Path::new(marker));
            let warning = linger_warning(engine, euid, user, &exists);
            assert_eq!(warning.is_some(), warned, "{engine:?} {euid} {user:?}");
            if let Some(warning) = warning {
                assert!(warning.contains("loginctl enable-linger u"), "{warning}");
            }
        }
    }

    #[test]
    fn an_unknown_container_engine_is_refused_naming_the_allowed_ones() {
        let error = value_from_text(SettingKey::LocalEngine, "lxc").unwrap_err();
        assert!(
            error.contains("docker") && error.contains("podman"),
            "{error}"
        );
    }
}
