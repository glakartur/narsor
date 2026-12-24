//! Narsor's execution layer: the engine that runs a workflow, the
//! conductor beside it, task workspaces, and the API projections of an
//! execution. The workflow sources, the repository registry and the catalog
//! sets are in `narsor-catalog`, re-exported here.
//!
//! Linked by the runner (which runs one task) and by the server. It knows
//! nothing of the control plane: orchestration, controllers, observers and
//! authentication stay in `narsor-engine`, which re-exports these modules
//! under its old paths.

pub use narsor_model::{config, domain, workflow};
pub use narsor_store as persistence;

pub mod api;
pub use narsor_catalog::sets as catalog_sets;
pub mod conductor;
pub mod engine;
pub mod materials;
pub use narsor_catalog::registry;
pub mod tasks;
pub use narsor_catalog::workflows;
pub mod workspace;
