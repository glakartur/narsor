//! Shared catalog sets: the copies of the sets that a catalogue registers in
//! `catalog-sets.yaml`.
//!
//! The set file, the registration file and the qualified names live in
//! [`narsor_model::domain::catalog_set`]. This module keeps the copies on
//! disk ([`store`]), fetches a set repository with the owner's access
//! ([`fetch`]) and syncs one set from fetch to swap ([`sync`]).

pub mod fetch;
pub mod store;
pub mod sync;

pub use fetch::{FetchError, GitSetFetcher, SetFetcher};
pub use store::{has_file_item, set_prefixes, SetMeta, SetStore, SetStoreError, StagingGeneration};
pub use sync::{ReadRegistrations, RegistrationEntry, SetSync};
