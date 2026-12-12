//! Bootstrap enrollment (`server.bootstrap_enrollment`): at every start a
//! network server registers a pre-shared one-time code, so its first
//! controller enrolls without an owner.
//!
//! The code lives in a file (a mounted Secret). It is read only while the
//! server has no controller identity, and it is never logged. The code
//! enrolls the server's one controller; the former
//! `server.bootstrap_enrollment.backend` is ignored with a warning.

use std::path::{Path, PathBuf};

use narsor_engine::config::{Problem, Resolved, SettingKey};
use narsor_engine::controller_protocol::{BootstrapOutcome, ProtocolService};

/// What the server registers at start, every rule between the settings
/// checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapPlan {
    /// The name the enrolled controller identity gets.
    pub name: Option<String>,
    /// The file that holds the code.
    pub code_file: PathBuf,
}

/// The bootstrap plan of `config`: `None` when no key is set, or every
/// problem between the keys.
pub fn bootstrap_plan(
    config: &Resolved,
    network: bool,
) -> Result<Option<BootstrapPlan>, Vec<Problem>> {
    let name = config.text(SettingKey::BootstrapEnrollmentName);
    let code_file = config.text(SettingKey::BootstrapEnrollmentCodeFile);
    if name.is_none() && code_file.is_none() {
        return Ok(None);
    }
    let code_key = SettingKey::BootstrapEnrollmentCodeFile;
    if !network {
        return Err(vec![Problem::at(
            code_key,
            format!(
                "{code_key} works only in network mode; a trusted server enrolls its own \
                 local controller"
            ),
        )]);
    }
    let Some(code_file) = code_file else {
        return Err(vec![Problem::at(
            code_key,
            format!(
                "{} needs {code_key}, the file that holds the code",
                SettingKey::BootstrapEnrollmentName
            ),
        )]);
    };
    Ok(Some(BootstrapPlan {
        name: name.map(str::to_string),
        code_file: PathBuf::from(code_file),
    }))
}

/// What the start-up registration did, kept for the internal status route.
#[derive(Debug, Clone)]
pub struct BootstrapReport {
    /// The registration's outcome; `None` when it did not run.
    pub registered: Option<BootstrapOutcome>,
    /// Why it did not run or failed, for a person.
    pub problem: Option<String>,
}

/// Registers the plan's code with `control`. Reads the code file only when
/// the server has no controller yet; a missing or empty file is a warning,
/// not a start failure (the Secret may be gone after the enrollment).
pub fn register(control: &ProtocolService, plan: &BootstrapPlan) -> BootstrapReport {
    let report = |registered, problem| BootstrapReport {
        registered,
        problem,
    };
    match control.has_controller().map_err(|error| error.to_string()) {
        Ok(true) => {
            tracing::info!(
                "bootstrap enrollment: the server has a controller; the code is ignored"
            );
            return report(Some(BootstrapOutcome::ControllerExists), None);
        }
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(%error, "bootstrap enrollment: cannot read the controllers");
            return report(None, Some(error));
        }
    }
    let code = match read_code(&plan.code_file) {
        Ok(code) => code,
        Err(problem) => {
            tracing::warn!(%problem, "bootstrap enrollment: no code registered");
            return report(None, Some(problem));
        }
    };
    match control.register_bootstrap_enrollment(plan.name.clone(), &code) {
        Ok(outcome) => {
            tracing::info!(?outcome, "bootstrap enrollment");
            report(Some(outcome), None)
        }
        Err(error) => {
            let problem = error.to_string();
            tracing::warn!(%problem, "bootstrap enrollment: the code was refused");
            report(None, Some(problem))
        }
    }
}

fn read_code(path: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let code = text.trim();
    if code.is_empty() {
        return Err(format!("{} is empty", path.display()));
    }
    Ok(code.to_string())
}
