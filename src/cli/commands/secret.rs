//! `secret set`: stores a secret for the tasks, in the token store of the
//! local controller (KTD10), or for the automations, in the directory the
//! server hands their worker (`server.observer.secrets_dir`, else its
//! default).
//!
//! Both are below the daemon's state root unless configured otherwise.
//! `narsor-cli` resolves the root and the setting from the same configuration
//! as the daemon and runs the `narsor-controller` installed next to it with
//! them; the controller finds the store, so `narsor-cli` never constructs a
//! path. The value goes through stdin only: it never appears on a command
//! line or in the output.

use std::ffi::OsString;
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::api::launch::sibling_executable;
use crate::config::local_controller;
use narsor_protocol::controller::RuntimeKind;

use super::{CliError, Result};

/// The binary that owns the token store.
pub const CONTROLLER_BINARY: &str = "narsor-controller";

/// The `narsor-controller` arguments that store secret `name` of `runtime`
/// for the daemon whose state root is `state_dir` and whose configured
/// directory of the automations' secrets is `automation_secrets`; the value
/// comes on stdin.
pub fn secret_set_args(
    state_dir: &Path,
    automation_secrets: Option<&Path>,
    runtime: RuntimeKind,
    name: &str,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["local", "secret", "set"]
        .into_iter()
        .map(OsString::from)
        .collect();
    args.extend(local_controller::root_args(state_dir, None));
    args.extend(["--runtime".into(), runtime.as_str().into()]);
    if let (RuntimeKind::Automation, Some(dir)) = (runtime, automation_secrets) {
        args.extend(["--automation-secrets-dir".into(), dir.into()]);
    }
    args.push("--".into());
    args.push(name.into());
    args
}

/// The `narsor-controller` installed next to this executable; `role` says
/// why it is needed when it is missing.
pub fn controller_program(role: &str) -> Result<PathBuf> {
    sibling_executable(CONTROLLER_BINARY)
        .map_err(|error| {
            CliError::failure(format!("cannot look for {CONTROLLER_BINARY}: {error}"))
        })?
        .ok_or_else(|| {
            CliError::failure(format!(
                "{CONTROLLER_BINARY} is not installed next to narsor-cli; {role}"
            ))
        })
}

/// `narsor-cli secret set <name> --runtime <runtime>`: hands stdin to the
/// controller installed next to this executable, which stores it.
pub fn secret_set(
    state_dir: &Path,
    automation_secrets: Option<&Path>,
    runtime: RuntimeKind,
    name: &str,
) -> Result<()> {
    let program = controller_program("it stores the secrets")?;
    if std::io::stdin().is_terminal() {
        eprintln!(
            "Type the value of '{name}', then Enter and Ctrl-D. It shows as you type; to keep it \
             off the screen, use `narsor-cli secret set {name} --runtime {runtime} < file` or a pipe."
        );
    }
    let status = Command::new(&program)
        .args(secret_set_args(
            state_dir,
            automation_secrets,
            runtime,
            name,
        ))
        .stdin(Stdio::inherit())
        .status()
        .map_err(|error| CliError::failure(format!("cannot run {}: {error}", program.display())))?;
    // The controller has said why on stderr.
    match status.code() {
        Some(0) => Ok(()),
        Some(2) => Err(CliError::usage(format!(
            "narsor-cli: secret '{name}' was not stored"
        ))),
        _ => Err(CliError::failure(format!(
            "narsor-cli: secret '{name}' was not stored ({CONTROLLER_BINARY} ended with {status})"
        ))),
    }
}
