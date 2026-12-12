//! The execution environment a controller assembles for a task (Phase B,
//! U7): the runtime catalogue and the profiles it reads, image resolution,
//! task-image sealing and secret declarations.
//!
//! | What | Where |
//! | --- | --- |
//! | profiles (R16) | `{catalog}/profiles/{id}.yaml` — [`ProfileRecord`] |
//! | runtime bundle, tools, task image (R20) | `{catalog}/runtime/runtime.yaml`; its scripts beside it in `{catalog}/runtime/components/` |
//!
//! [`assemble`] turns a controller spec and the controller's
//! [`EnvironmentConfig`] into the sealed environment the task runs in.
//! The server still reads the same files through `narsor_engine` for a spec
//! it assembles itself.

pub mod assemble;
pub mod catalog;
pub mod images;
pub mod profile;
pub mod secrets;

pub use assemble::{
    assemble, task_resources, ControllerKind, EnvironmentConfig, EnvironmentProblem,
    ResourceLimits, SecretLocator,
};
pub use catalog::{CatalogLayout, CatalogReadError, CatalogReader, LocatedRuntime};
pub use images::{global_task_image, resolve_image, ImageProblem, TaskImageProblem};
pub use profile::{ProfileRecord, ProfileSecret, DEFAULT_PROFILE};
pub use secrets::{task_image_secrets, DeclaredSecret, SecretSet};

#[cfg(test)]
mod tests;
