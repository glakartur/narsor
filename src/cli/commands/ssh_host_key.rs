//! `ssh-host-key forget <host>`: forgets an SSH host key the local
//! controller recorded for its tasks' repository hosts, so the next launch
//! records the key the host has now (after a host changed its key).
//!
//! The keys belong to that controller, in its own directory below its state
//! root. `narsor-cli` runs the `narsor-controller` installed next to it,
//! which owns the file; it passes `--state-root` only when one was given,
//! so by default the controller started by hand is meant.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use super::controller_program::{controller_program, CONTROLLER_BINARY};
use super::{CliError, Result};

/// The `narsor-controller` arguments that forget the keys of `host` in the
/// store of the controller whose state root is `state_root` (none: a
/// controller started by hand).
pub fn ssh_host_key_forget_args(host: &str, state_root: Option<&Path>) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["local", "ssh-host-key", "forget"]
        .into_iter()
        .map(OsString::from)
        .collect();
    if let Some(root) = state_root {
        args.push("--state-root".into());
        args.push(root.as_os_str().to_owned());
    }
    args.push("--".into());
    args.push(host.into());
    args
}

/// `narsor-cli ssh-host-key forget <host>`: runs the controller installed
/// next to this executable, which forgets the recorded keys.
pub fn ssh_host_key_forget(host: &str, state_root: Option<&Path>) -> Result<()> {
    let program = controller_program("it keeps the recorded SSH host keys")?;
    let status = Command::new(&program)
        .args(ssh_host_key_forget_args(host, state_root))
        .status()
        .map_err(|error| CliError::failure(format!("cannot run {}: {error}", program.display())))?;
    // The controller has said why on stderr.
    match status.code() {
        Some(0) => Ok(()),
        Some(2) => Err(CliError::usage(String::new())),
        _ => Err(CliError::failure(format!(
            "narsor-cli: the recorded SSH host key was not forgotten ({CONTROLLER_BINARY} ended \
             with {status})"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_reaches_the_controller_after_the_options() {
        assert_eq!(
            ssh_host_key_forget_args("-oProxyCommand=x", Some(Path::new("/state"))),
            [
                "local",
                "ssh-host-key",
                "forget",
                "--state-root",
                "/state",
                "--",
                "-oProxyCommand=x"
            ]
            .map(OsString::from)
        );
    }
}
