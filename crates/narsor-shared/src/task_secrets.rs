//! The directory with the values of the tasks' secrets on a computer that runs
//! tasks itself: the token store of `narsor-controller local`, one file per
//! secret name. The automations' values are elsewhere
//! ([`crate::automation_secrets`]).
//!
//! Only the controller reads or writes a value. A client looks whether the
//! file of a name is there, to say before an approval which secret has no
//! value yet.

use std::path::{Path, PathBuf};

/// The directory of the local controller below the state root and below the
/// work root.
pub const LOCAL_CONTROLLER_DIR: &str = "narsor-controller-local";

/// The token store below the controller's own state directory.
pub const TOKEN_STORE_DIR: &str = "secrets";

/// The token store of the local controller whose state root (`server.state`)
/// is `state_root`.
pub fn task_secrets_dir(state_root: &Path) -> PathBuf {
    state_root.join(LOCAL_CONTROLLER_DIR).join(TOKEN_STORE_DIR)
}
