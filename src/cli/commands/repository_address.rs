//! `repository-address list | approve | withdraw`: the repository addresses
//! a local controller serving a control plane on another machine may clone
//! in its `approve` mode (`controller.local.remote_repositories`).
//!
//! The approvals belong to that controller, in its own directory below its
//! state root. `narsor-cli` runs the `narsor-controller` installed next to
//! it, which owns the file; it passes `--state-root` only when one was
//! given, so by default the controller started by hand is meant. Only this
//! computer changes the approvals: no server or API call does.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use super::secret::{controller_program, CONTROLLER_BINARY};
use super::{CliError, Result};

/// What `narsor-cli repository-address` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositoryAddressAction {
    /// Lists the approved and the waiting addresses.
    List,
    /// Approves an address, exactly as written.
    Approve(String),
    /// Withdraws the approval of an address.
    Withdraw(String),
}

/// The `narsor-controller` arguments of `action` on the approvals of the
/// controller whose state root is `state_root` (none: a controller started
/// by hand).
pub fn repository_address_args(
    action: &RepositoryAddressAction,
    state_root: Option<&Path>,
) -> Vec<OsString> {
    let verb = match action {
        RepositoryAddressAction::List => "list",
        RepositoryAddressAction::Approve(_) => "approve",
        RepositoryAddressAction::Withdraw(_) => "withdraw",
    };
    let mut args: Vec<OsString> = ["local", "repository-address", verb]
        .into_iter()
        .map(OsString::from)
        .collect();
    if let Some(root) = state_root {
        args.push("--state-root".into());
        args.push(root.as_os_str().to_owned());
    }
    if let RepositoryAddressAction::Approve(address) | RepositoryAddressAction::Withdraw(address) =
        action
    {
        args.push("--".into());
        args.push(address.into());
    }
    args
}

/// `narsor-cli repository-address …`: runs the controller installed next
/// to this executable, which lists or changes its approvals.
pub fn repository_address(
    action: &RepositoryAddressAction,
    state_root: Option<&Path>,
) -> Result<()> {
    let program = controller_program("it keeps the repository address approvals")?;
    let status = Command::new(&program)
        .args(repository_address_args(action, state_root))
        .status()
        .map_err(|error| CliError::failure(format!("cannot run {}: {error}", program.display())))?;
    // The controller has said why on stderr.
    match status.code() {
        Some(0) => Ok(()),
        Some(2) => Err(CliError::usage(String::new())),
        _ => Err(CliError::failure(format!(
            "narsor-cli: the repository address approvals were not changed or read \
             ({CONTROLLER_BINARY} ended with {status})"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_reaches_the_controller_after_the_options() {
        let args = repository_address_args(
            &RepositoryAddressAction::Approve("-oProxyCommand=x:a".into()),
            Some(Path::new("/state")),
        );
        assert_eq!(
            args,
            [
                "local",
                "repository-address",
                "approve",
                "--state-root",
                "/state",
                "--",
                "-oProxyCommand=x:a"
            ]
            .map(OsString::from)
        );
    }
}
