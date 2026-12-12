//! User profiles (R16) and the runtime catalogue (R20).
//!
//! Both are read by the controller that assembles a task's environment, so
//! they live in `narsor_controller_runtime::environment`; they are
//! re-exported here for the server's callers. The runtime catalogue,
//! `{catalog}/runtime/runtime.yaml`, is a domain type (see
//! [`crate::domain::runtime_catalog`]).

pub use narsor_controller_runtime::environment::profile::{
    ProfileRecord, ProfileSecret, DEFAULT_PROFILE,
};

pub use crate::domain::runtime_catalog::*;
