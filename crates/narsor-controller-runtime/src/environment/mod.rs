//! The execution environment a controller assembles for a task (Phase B,
//! U7): the profiles it reads, the published task image, image resolution
//! and secret declarations.
//!
//! | What | Where |
//! | --- | --- |
//! | profiles (R16) | `{catalog}/profiles/{id}.yaml` — [`ProfileRecord`] |
//! | task image, with the secrets and host files of its components (KTD4) | the record the owner published (`GET /controller/v1/task-image`) |
//! | runtime bundle (R20, KTD6) | the controller's configuration ([`RUNTIME_BUNDLE_ENV`]) |
//!
//! [`assemble`] turns a controller spec, the controller's
//! [`EnvironmentConfig`] and image capability, and the published record
//! into the sealed environment the task runs in.

pub mod assemble;
pub use narsor_catalog::profiles::{profile, reader as catalog};
pub mod images;
pub mod secrets;

pub use assemble::{
    assemble, task_resources, ControllerKind, EnvironmentConfig, EnvironmentProblem,
    ResourceLimits, SecretLocator, RUNTIME_BUNDLE_ENV,
};
pub use catalog::{CatalogLayout, CatalogReadError, CatalogReader};
pub use images::{published_image, resolve_image, ImageProblem};
pub use profile::{ProfileRecord, ProfileSecret, DEFAULT_PROFILE};
pub use secrets::SecretSet;

#[cfg(test)]
mod tests;
