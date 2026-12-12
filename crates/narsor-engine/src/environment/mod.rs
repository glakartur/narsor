//! Profiles and the runtime catalogue, and the launch resolver contract
//! (U6: R10, R15-R21, R37, R39-R42; KTD5, KTD6).
//!
//! The *configuration* side lives here and only the control plane reads it;
//! what it resolves to — [`ResolvedEnvironment`](crate::domain::ResolvedEnvironment)
//! inside a [`TaskLaunchSpec`](crate::domain::TaskLaunchSpec) — lives in the
//! domain, because the runner and the controller read it too.
//!
//! # Where things are configured
//!
//! | What | Where |
//! | --- | --- |
//! | owner default profile (R16) | setting `server.defaults.profile` |
//! | profiles (R16) | `{catalog}/profiles/{id}.yaml` — [`ProfileRecord`] |
//! | runtime bundle, tools, task image (R20) | `{catalog}/runtime/runtime.yaml` — [`RuntimeCatalog`]; its scripts beside it in `{catalog}/runtime/components/` |
//! | repository base image (R15) | `{catalog}/repositories/{id}.yaml` `base_image` |
//! | workflow image (R15) | workflow `globals.image` |
//!
//! Profiles and repositories name secrets; the controller finds each by its
//! name, and the control plane never sees a value.
//!
//! * [`profile`] — profiles and the runtime catalogue;
//! * [`catalog`] — reading and writing those files;
//! * [`resolver`] — the launch resolver contract: request + configuration →
//!   launch spec. The implementation is `crate::launch`.

pub mod catalog;
pub mod profile;
pub mod resolver;

pub use catalog::{CatalogError, EnvironmentCatalog, LocatedRuntime};
pub use profile::{ProfileRecord, ProfileSecret, RuntimeCatalog, DEFAULT_PROFILE};
pub use resolver::{
    LaunchError, LaunchIntent, LaunchResolver, TaskDefaultHarness, WorkspaceRequest,
};
