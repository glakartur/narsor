//! The server's configuration step: the resolved configuration turned into
//! the settings the daemon starts with, or every problem at once (R7, R8).
//!
//! It runs right after resolution, before the daemon touches anything: the
//! rules that span several settings — network mode needs an issuer, an
//! audience and a TLS policy; the observer worker needs a script user or
//! the waiver, and in network mode a URL — are checked here together with
//! the resolution errors. A server that starts its own local controller
//! (`server.controller: local`) also checks that controller's configuration
//! (R21), because a broken `controller` section would otherwise surface
//! only once the API is up.

use narsor_engine::auth::{SecurityPlan, SecuritySettings, ServerMode};
use narsor_engine::config::local_controller::{self, LocalMode};
use narsor_engine::config::settings::{SERVER_CONTROLLER_EXTERNAL, SERVER_CONTROLLER_LOCAL};
use narsor_engine::config::{Environment, Problem, Resolved, SettingKey};
use narsor_engine::environment::ServerController;
use narsor_engine::launch::OwnerDefaults;

use std::path::PathBuf;

use crate::bootstrap::{bootstrap_plan, BootstrapPlan};
use crate::observer_worker::{observer_plan, ObserverPlan};

/// What the daemon starts with, every rule between the settings checked.
#[derive(Debug)]
pub struct ServerSettings {
    /// The security mode, its address and its policies.
    pub security: SecurityPlan,
    /// The observer worker to start, `None` for none.
    pub observer: Option<ObserverPlan>,
    /// The defaults of a task whose request names none.
    pub owner_defaults: OwnerDefaults,
    /// The bootstrap enrollment code to register at start, `None` for none.
    pub bootstrap: Option<BootstrapPlan>,
    /// The file with the secret the internal status routes require, `None`
    /// when those routes do not exist.
    pub gateway_secret_file: Option<PathBuf>,
    /// The local controller the daemon starts (`server.controller: local`),
    /// `None` when a controller enrolls from outside (`external`).
    pub local_controller: Option<LocalControllerPlan>,
}

/// How the daemon starts its local controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalControllerPlan {
    /// Whether the controller is a network server's: it then runs tasks
    /// in Docker unless `controller.local.mode` says otherwise (R7), and
    /// the process mode needs `controller.local.insecure_process_mode`
    /// (R8), which the controller checks again at each start. Otherwise
    /// it keeps its own built-in (`process`), as a trusted server does.
    pub network_server: bool,
    /// Whether the controller gets a listener of its own on `127.0.0.1`
    /// (network mode): whatever `server.bind` and `server.internal.bind`
    /// are, it then reaches the control plane on loopback, where its own
    /// checks trust it.
    pub loopback_listener: bool,
    /// The workspace roots the controller allows when
    /// `controller.local.workspace_roots` is not set:
    /// `server.local_workspace_roots`.
    pub workspace_roots: Vec<String>,
    /// What the daemon logs once when it starts the controller.
    pub warning: Option<String>,
}

impl ServerSettings {
    /// Whether the daemon starts its own local controller
    /// (`server.controller: local`).
    pub fn runs_local_controller(&self) -> bool {
        self.local_controller.is_some()
    }

    /// Which controller runs the server's tasks, as the choice of the
    /// server's one backend record reads it (Phase A).
    pub fn controller(&self) -> ServerController {
        if self.runs_local_controller() {
            ServerController::Local
        } else {
            ServerController::External
        }
    }
}

/// `server.controller`: a trusted server defaults to `local` and refuses
/// `external`; a network server has no default, because an installation
/// with a controller started by hand would otherwise get a second one.
fn server_controller(config: &Resolved, network: bool) -> Result<ServerController, Problem> {
    let key = SettingKey::ServerController;
    match (config.text(key), network) {
        (Some(SERVER_CONTROLLER_LOCAL), _) | (None, false) => Ok(ServerController::Local),
        (Some(SERVER_CONTROLLER_EXTERNAL), true) => Ok(ServerController::External),
        (Some(_), false) => Err(Problem::at(
            key,
            format!(
                "{key} 'external' works only in network mode: a trusted server serves only \
                 this machine and starts its own local controller. Remove {key} or set it to \
                 '{SERVER_CONTROLLER_LOCAL}'"
            ),
        )),
        (_, true) => Err(Problem::at(
            key,
            format!(
                "network mode needs {key}: '{SERVER_CONTROLLER_LOCAL}' (the server starts its \
                 own local controller and runs tasks on this machine) or \
                 '{SERVER_CONTROLLER_EXTERNAL}' (a controller enrolls from another machine, a \
                 container or the cluster)"
            ),
        )),
    }
}

/// The local controller's plan, with the errors of its configuration as
/// the controller will read it from the same file and the variables of
/// `environment` it gets added to `problems`.
fn local_controller_plan(
    config: &Resolved,
    environment: &Environment,
    network: bool,
    problems: &mut Vec<Problem>,
) -> LocalControllerPlan {
    let controller = local_controller::resolve(config.file().path(), environment);
    for error in controller.errors() {
        let problem = Problem::from(error);
        // A file that does not parse is the server's problem as well,
        // and already listed.
        if !problems.contains(&problem) {
            problems.push(problem.prefixed("local controller: "));
        }
    }
    let mut plan = LocalControllerPlan {
        network_server: network,
        loopback_listener: network,
        workspace_roots: config.list(SettingKey::LocalWorkspaceRoots),
        warning: None,
    };
    if !controller.is_ok() {
        return plan;
    }
    let mode = if network {
        match local_controller::network_child_mode(&controller) {
            Ok(mode) => mode,
            Err(problem) => {
                problems.push(problem.prefixed("local controller: "));
                return plan;
            }
        }
    } else {
        local_controller::work_mode(&controller, LocalMode::Process)
    };
    if network && mode == LocalMode::Process {
        plan.warning = Some(format!(
            "the local controller runs tasks in the process work mode ({}: true): a task runs \
             as the server's account and can read the server's state, other tasks and the \
             automation secrets",
            SettingKey::LocalInsecureProcessMode
        ));
    }
    problems.extend(
        local_controller::problems(&controller, mode)
            .into_iter()
            .map(|problem| problem.prefixed("local controller: ")),
    );
    plan
}

/// The server's settings from `config`, or every problem: the resolution
/// errors, the rules between the settings, and — when the server starts
/// its own local controller — the errors of that controller's
/// configuration as the controller will read it from the same file and
/// the variables of `environment` it gets.
pub fn configure(
    config: &Resolved,
    environment: &Environment,
) -> Result<ServerSettings, Vec<Problem>> {
    let mut problems = Problem::of_resolution(config);

    let security_settings = SecuritySettings::from_config(config);
    let network = security_settings.mode == ServerMode::Network;
    let security = security_settings
        .validate()
        .map_err(|error| problems.extend(error.problems))
        .ok();
    let needs_url = network && security_settings.internal_bind.is_none();
    let observer = observer_plan(config, needs_url)
        .map_err(|found| problems.extend(found))
        .ok();
    let bootstrap = bootstrap_plan(config, network)
        .map_err(|found| problems.extend(found))
        .ok();
    let controller = server_controller(config, network)
        .map_err(|problem| problems.push(problem))
        .ok();
    let local_controller = (controller == Some(ServerController::Local))
        .then(|| local_controller_plan(config, environment, network, &mut problems));

    match (security, observer, bootstrap, controller) {
        (Some(security), Some(observer), Some(bootstrap), Some(_)) if problems.is_empty() => {
            Ok(ServerSettings {
                security,
                observer,
                owner_defaults: OwnerDefaults::from_config(config),
                bootstrap,
                gateway_secret_file: config
                    .text(SettingKey::GatewaySecretFile)
                    .map(PathBuf::from),
                local_controller,
            })
        }
        _ => Err(problems),
    }
}
