//! The `narsor-controller` installed next to `narsor-cli`, which owns the
//! files of the local controller (its recorded SSH host keys) and checks the
//! container engine.

use std::path::PathBuf;

use crate::api::launch::sibling_executable;

use super::{CliError, Result};

/// The binary that owns the files of the local controller.
pub const CONTROLLER_BINARY: &str = "narsor-controller";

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
