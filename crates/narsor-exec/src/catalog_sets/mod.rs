//! Shared catalog sets: the local copies of the sets an instance has
//! registered in `{catalog}/catalog-sets.yaml`.
//!
//! The set file, the registration file and the qualified names live in
//! [`narsor_model::domain::catalog_set`]. This module keeps the local copies
//! on disk ([`store`]).

pub mod store;

pub use store::{SetEntries, SetMeta, SetStore, SetStoreError, StagingGeneration};
