//! The directory with the values of the automations' secrets: one file per
//! secret name, flat. A task never gets a value from here; the tasks' values
//! are in the token store of the controller.
//!
//! The directory is the one `server.observer.secrets_dir` names, else
//!
//! ```text
//! {state}/narsor-automation-secrets/   0700, never a symbolic link
//!     <name>                           0600
//! ```
//!
//! The server, which hands it to its worker and to its local controller, and
//! the command that stores a value (`narsor-cli secret set <name> --runtime
//! automation`) both find it through [`AutomationSecretsDir`]. A controller
//! that nobody told the directory has none: it never takes the default by
//! itself.

use std::path::{Path, PathBuf};

use crate::run_paths::{prepare_private_dir, RunDirError};

/// The default directory's name below the state root.
const DEFAULT_DIR: &str = "narsor-automation-secrets";

/// Where the values of the automations' secrets are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationSecretsDir {
    dir: PathBuf,
    configured: bool,
}

impl AutomationSecretsDir {
    /// `configured` (`server.observer.secrets_dir`) when it is set, else the
    /// default directory below the state root `state_root` (`server.state`).
    pub fn new(state_root: impl AsRef<Path>, configured: Option<PathBuf>) -> Self {
        Self {
            configured: configured.is_some(),
            dir: configured.unwrap_or_else(|| state_root.as_ref().join(DEFAULT_DIR)),
        }
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether the configuration names it. Such a directory is the owner's:
    /// Narsor changes neither its mode nor its owner.
    pub fn is_configured(&self) -> bool {
        self.configured
    }

    /// Creates the default directory, private to this user, or refuses the
    /// one that is there (a symbolic link, another user's). Does nothing for
    /// a configured directory.
    pub fn prepare_default(&self) -> Result<(), RunDirError> {
        if self.configured {
            return Ok(());
        }
        prepare_private_dir(&self.dir)
    }
}
