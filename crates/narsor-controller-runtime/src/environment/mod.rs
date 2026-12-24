//! The execution environment a controller assembles for a task (Phase B,
//! U7): the profile and the task image the server gives, image resolution
//! and secret declarations.
//!
//! | What | Where |
//! | --- | --- |
//! | the profile (R16) and the task image with the secrets of its components (KTD4) | one answer of the server, from its active catalogue (`GET /controller/v1/runtime`) — [`ProfileRecord`] |
//! | runtime bundle (R20, KTD6) | the controller's configuration ([`RUNTIME_BUNDLE_ENV`]) |
//!
//! [`assemble`] turns a controller spec, the controller's
//! [`EnvironmentConfig`] and image capability, and that answer into the sealed environment the task runs in.

pub mod assemble;
pub use narsor_catalog::profiles::profile;
pub mod images;
pub mod secrets;

pub use assemble::{
    assemble, requested_profile, task_resources, ControllerKind, EnvironmentConfig,
    EnvironmentProblem, ResourceLimits, SecretLocator, RUNTIME_BUNDLE_ENV,
};
pub use images::{published_image, resolve_image, ImageProblem};
pub use profile::{ProfileRecord, ProfileSecret, DEFAULT_PROFILE};
pub use secrets::SecretSet;

#[cfg(test)]
mod tests;
