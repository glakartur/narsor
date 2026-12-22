//! User profiles (R16).
//!
//! The controller that assembles a task's environment reads them, so they
//! live in `narsor_controller_runtime::environment`; they are re-exported
//! here for the server's callers.

pub use narsor_controller_runtime::environment::profile::{
    ProfileRecord, ProfileSecret, DEFAULT_PROFILE,
};
