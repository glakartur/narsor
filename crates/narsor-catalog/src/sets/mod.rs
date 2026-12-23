//! Shared catalog sets: the local copies of the sets an instance has
//! registered in `{catalog}/catalog-sets.yaml`.
//!
//! The set file, the registration file and the qualified names live in
//! [`narsor_model::domain::catalog_set`]. This module keeps the local copies
//! on disk ([`store`]), fetches a set repository ([`fetch`]: with the access of
//! the server, or with the owner's on their computer) and syncs one
//! set from fetch to swap, with its status and the due rule ([`sync`]).

pub mod fetch;
pub mod store;
pub mod sync;

pub use fetch::{
    forget_host_key_command, FetchError, GitSetFetcher, RemotePolicy, SetFetcher, SetGitFiles,
};
pub use store::{
    has_file_item, set_prefixes, SetEntries, SetMeta, SetStore, SetStoreError, StagingGeneration,
};
pub use sync::{
    fingerprint, ReadRegistrations, RegistrationEntry, SetStatus, SetSync, SyncTrigger,
};
