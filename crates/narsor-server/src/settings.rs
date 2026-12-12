//! The server's configuration step: the resolved configuration turned into
//! the settings the daemon starts with, or every problem at once (R7, R8).
//!
//! It runs right after resolution, before the daemon touches anything: the
//! rules that span several settings — network mode needs an issuer, an
//! audience and a TLS policy; the observer worker needs a script user or
//! the waiver, and in network mode a URL — are checked here together with
//! the resolution errors. A trusted server also checks the configuration of
//! the local controller it will start (R21), because a broken `controller`
//! section would otherwise surface only once the API is up.

use narsor_engine::auth::{SecurityPlan, SecuritySettings, ServerMode};
use narsor_engine::config::{local_controller, Environment, Problem, Resolved};
use narsor_engine::launch::OwnerDefaults;

use std::path::PathBuf;

use narsor_engine::config::SettingKey;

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
}

impl ServerSettings {
    /// Whether the daemon starts the built-in local controller: a trusted
    /// server does, a network server serves remote backends only.
    pub fn runs_local_controller(&self) -> bool {
        matches!(self.security, SecurityPlan::Trusted { .. })
    }

    /// Which controller runs the server's tasks, as the choice of the
    /// server's one backend record reads it (Phase A). Follows
    /// [`Self::runs_local_controller`] until the setting `server.controller`
    /// replaces it (plan `2026-12-12-1522-refactor-one-server-one-backend`,
    /// U4).
    pub fn controller(&self) -> narsor_engine::environment::ServerController {
        if self.runs_local_controller() {
            narsor_engine::environment::ServerController::Local
        } else {
            narsor_engine::environment::ServerController::External
        }
    }
}

/// The server's settings from `config`, or every problem: the resolution
/// errors, the rules between the settings, and — for a trusted server — the
/// errors of the local controller's configuration as the controller will
/// read it from the same file and the variables of `environment` it gets.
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
    if !network {
        let controller = local_controller::resolve(config.file().path(), environment);
        for error in controller.errors() {
            let problem = Problem::from(error);
            // A file that does not parse is the server's problem as well,
            // and already listed.
            if !problems.contains(&problem) {
                problems.push(problem.prefixed("local controller: "));
            }
        }
        if controller.is_ok() {
            problems.extend(
                local_controller::problems(&controller)
                    .into_iter()
                    .map(|problem| problem.prefixed("local controller: ")),
            );
        }
    }

    match (security, observer, bootstrap) {
        (Some(security), Some(observer), Some(bootstrap)) if problems.is_empty() => {
            Ok(ServerSettings {
                security,
                observer,
                owner_defaults: OwnerDefaults::from_config(config),
                bootstrap,
                gateway_secret_file: config
                    .text(SettingKey::GatewaySecretFile)
                    .map(PathBuf::from),
            })
        }
        _ => Err(problems),
    }
}
