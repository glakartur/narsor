//! The server's configuration step: the resolved configuration turned into
//! the settings the daemon starts with, or every problem at once (R7, R8).
//!
//! It runs right after resolution, before the daemon touches anything: the
//! rules that span several settings — network mode needs an issuer, an
//! audience and a TLS policy; the server's own observer worker needs a
//! script user or the waiver, and in network mode a URL — are checked here together with
//! the resolution errors, and so is the configuration of the local
//! controller the server starts (R21).

use narsor_engine::auth::{SecurityPlan, SecuritySettings, ServerMode};
use narsor_engine::config::local_controller::{self, LocalMode};
use narsor_engine::config::settings::{SERVER_CONTROLLER_EXTERNAL, SERVER_CONTROLLER_LOCAL};
use narsor_engine::config::{Environment, Problem, Resolved, SettingKey};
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
    /// The local controller the daemon starts, `None` when an enrolled
    /// controller runs the tasks (`server.controller: external`).
    pub local_controller: Option<LocalControllerPlan>,
    /// The platform administrator made the task egress filter required
    /// (`server.task_egress.required`): the owner cannot turn it off.
    pub task_egress_required: bool,
}

/// How the daemon starts its local controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalControllerPlan {
    /// A network server's controller: it runs tasks in Docker by default
    /// and reaches the control plane on its own loopback listener.
    pub network_server: bool,
    /// A network server's controller runs tasks as processes with the
    /// consent: the daemon warns at start.
    pub process_mode: bool,
    /// Tasks run in Docker, so this controller can run the automation
    /// worker from the published image of `runtime-automation`.
    pub docker_mode: bool,
}

/// `server.controller`: whether the server starts its own local controller
/// (`local`) or an enrolled one runs the tasks (`external`). A trusted
/// server defaults to `local` and refuses `external`; a network server has
/// no default, because an installation with a controller started by hand
/// would otherwise get a second one.
fn starts_local_controller(config: &Resolved, network: bool) -> Result<bool, Problem> {
    let key = SettingKey::ServerController;
    match (config.text(key), network) {
        (Some(SERVER_CONTROLLER_LOCAL), _) | (None, false) => Ok(true),
        (Some(SERVER_CONTROLLER_EXTERNAL), true) => Ok(false),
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

/// The local controller's plan; the errors of its configuration go to
/// `problems`.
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
        process_mode: false,
        docker_mode: false,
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
    plan.process_mode = network && mode == LocalMode::Process;
    plan.docker_mode = mode == LocalMode::Docker;
    problems.extend(
        local_controller::problems(&controller, mode)
            .into_iter()
            .map(|problem| problem.prefixed("local controller: ")),
    );
    plan
}

/// The server's settings from `config`, or every problem, those of the
/// local controller's configuration included.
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
    let bootstrap = bootstrap_plan(config, network)
        .map_err(|found| problems.extend(found))
        .ok();
    let starts_local = starts_local_controller(config, network)
        .map_err(|problem| problems.push(problem))
        .ok();
    let local_controller = (starts_local == Some(true))
        .then(|| local_controller_plan(config, environment, network, &mut problems));
    let controller_runs_worker = local_controller
        .as_ref()
        .is_some_and(|plan| plan.docker_mode);
    let observer = observer_plan(config, needs_url, controller_runs_worker)
        .map_err(|found| problems.extend(found))
        .ok();

    match (security, observer, bootstrap, starts_local) {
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
                task_egress_required: config.task_egress_required(),
            })
        }
        _ => Err(problems),
    }
}
