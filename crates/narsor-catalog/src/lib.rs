//! The catalogue: what the files of a catalogue directory mean and whether
//! they are valid.
//!
//! | Module | What it reads |
//! | --- | --- |
//! | [`workflows`] | `workflows/`, the user directory and the built-ins |
//! | [`registry`] | `repositories/`, and the branches of a repository |
//! | [`automations`] | `automations/` and `queues/` |
//! | [`profiles`] | `profiles/` |
//! | [`sets`] | `catalog-sets.yaml`, and the copies in `sets/` with their fetch |
//! | [`layout`] | the paths a catalogue may hold, with their item and source |
//! | [`validate`] | a complete catalogue, before its approval |
//! | [`manifest`] | the files, sets and digests of a catalogue version |
//! | [`worker_definition`] | nothing: the identity of what the automation worker runs from |
//! | [`git`] | the `git` command that the fetch and the branch list run |
//!
//! The runtimes and the components in `runtime/` are read by
//! [`narsor_model::domain::runtime_catalog`].
//!
//! Linked by the server, the controllers and the clients, so that all of them
//! use one set of rules. It knows no engine, no control plane and no
//! controller. `narsor-exec`, `narsor-engine` and `narsor-controller-runtime`
//! re-export its modules under their old paths.

pub use narsor_model::{domain, workflow};
pub use narsor_store as persistence;

pub mod automations;
pub mod digest;
pub mod git;
pub mod layout;
pub mod manifest;
pub mod profiles;
pub mod registry;
pub mod sets;
pub mod validate;
pub mod worker_definition;
pub mod workflows;

/// The file extensions a catalogue entry may use, in lookup order.
pub const EXTENSIONS: [&str; 2] = ["yaml", "yml"];
