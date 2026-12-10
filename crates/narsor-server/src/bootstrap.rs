//! Bootstrap enrollment (`server.bootstrap_enrollment`): at every start a
//! network server registers a pre-shared one-time code for one named
//! backend, so that backend's first controller enrolls without an owner.
//!
//! The code lives in a file (a mounted Secret). It is read only while the
//! backend has no controller identity, and it is never logged.

use std::path::{Path, PathBuf};

use narsor_engine::config::{Problem, Resolved, SettingKey};
use narsor_engine::controller_protocol::{BootstrapOutcome, ProtocolService};
use narsor_engine::domain::BackendId;

/// What the server registers at start, every rule between the settings
/// checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapPlan {
    /// The backend the code enrolls a controller for.
    pub backend: String,
    /// The name the enrolled controller identity gets.
    pub name: Option<String>,
    /// The file that holds the code.
    pub code_file: PathBuf,
}

/// The bootstrap plan of `config`: `None` when no key is set, or every
/// problem between the three keys.
pub fn bootstrap_plan(
    config: &Resolved,
    network: bool,
) -> Result<Option<BootstrapPlan>, Vec<Problem>> {
    let backend = config.text(SettingKey::BootstrapEnrollmentBackend);
    let name = config.text(SettingKey::BootstrapEnrollmentName);
    let code_file = config.text(SettingKey::BootstrapEnrollmentCodeFile);
    if backend.is_none() && name.is_none() && code_file.is_none() {
        return Ok(None);
    }
    let backend_key = SettingKey::BootstrapEnrollmentBackend;
    let mut problems = Vec::new();
    if !network {
        problems.push(Problem::at(
            backend_key,
            format!(
                "{backend_key} works only in network mode; a trusted server enrolls its own \
                 local controller"
            ),
        ));
        return Err(problems);
    }
    match backend {
        None => problems.push(Problem::at(
            backend_key,
            format!(
                "{} and {} need {backend_key}, the backend the code enrolls a controller for",
                SettingKey::BootstrapEnrollmentCodeFile,
                SettingKey::BootstrapEnrollmentName
            ),
        )),
        Some(id) if id == narsor_engine::environment::BackendRecord::LOCAL_ID => {
            problems.push(Problem::at(
                backend_key,
                format!("{backend_key}: 'local' cannot be bootstrapped; name a remote backend"),
            ))
        }
        Some(_) => {}
    }
    if backend.is_some() && code_file.is_none() {
        problems.push(Problem::at(
            SettingKey::BootstrapEnrollmentCodeFile,
            format!(
                "{backend_key} needs {}, the file that holds the code",
                SettingKey::BootstrapEnrollmentCodeFile
            ),
        ));
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(Some(BootstrapPlan {
        backend: backend.expect("checked above").to_string(),
        name: name.map(str::to_string),
        code_file: PathBuf::from(code_file.expect("checked above")),
    }))
}

/// What the start-up registration did, kept for the internal status route.
#[derive(Debug, Clone)]
pub struct BootstrapReport {
    /// The backend of the plan.
    pub backend: String,
    /// The registration's outcome; `None` when it did not run.
    pub registered: Option<BootstrapOutcome>,
    /// Why it did not run or failed, for a person.
    pub problem: Option<String>,
}

/// Registers the plan's code with `control`. Reads the code file only when
/// the backend has no controller yet; a missing or empty file is a warning,
/// not a start failure (the Secret may be gone after the enrollment).
pub fn register(control: &ProtocolService, plan: &BootstrapPlan) -> BootstrapReport {
    let report = |registered, problem| BootstrapReport {
        backend: plan.backend.clone(),
        registered,
        problem,
    };
    let has_controller = BackendId::parse(&plan.backend)
        .map_err(|error| error.to_string())
        .and_then(|id| {
            control
                .backend_has_controller(&id)
                .map_err(|e| e.to_string())
        });
    match has_controller {
        Ok(true) => {
            tracing::info!(backend = %plan.backend, "bootstrap enrollment: the backend has a controller; the code is ignored");
            return report(Some(BootstrapOutcome::ControllerExists), None);
        }
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(backend = %plan.backend, %error, "bootstrap enrollment: cannot read the controllers");
            return report(None, Some(error));
        }
    }
    let code = match read_code(&plan.code_file) {
        Ok(code) => code,
        Err(problem) => {
            tracing::warn!(backend = %plan.backend, %problem, "bootstrap enrollment: no code registered");
            return report(None, Some(problem));
        }
    };
    match control.register_bootstrap_enrollment(&plan.backend, plan.name.clone(), &code) {
        Ok(outcome) => {
            tracing::info!(backend = %plan.backend, ?outcome, "bootstrap enrollment");
            let problem = matches!(outcome, BootstrapOutcome::BackendMissing).then(|| {
                format!(
                    "the backend '{}' is not declared in the catalogue",
                    plan.backend
                )
            });
            report(Some(outcome), problem)
        }
        Err(error) => {
            let problem = error.to_string();
            tracing::warn!(backend = %plan.backend, %problem, "bootstrap enrollment: the code was refused");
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
