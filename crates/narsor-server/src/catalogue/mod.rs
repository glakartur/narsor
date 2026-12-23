//! The approved versions of the catalogue, and the one that is active.
//!
//! ```text
//! {state}/narsor-server/catalogue/
//!     instance.json              the identity of the instance, made once
//!     active.json                every version with its digests, the active one last
//!     versions/<number>/         one immutable version
//!         manifest.json
//!         files/…
//!     staging/<id>/              a version that is being written
//! ```
//!
//! | Step | What a crash leaves |
//! | --- | --- |
//! | The files arrive in `staging/<id>` ([`StagedCatalogue`]) | garbage |
//! | They are checked ([`StagedCatalogue::verify`]), synced and renamed to `versions/<number>` | garbage |
//! | `active.json` is replaced ([`CatalogueStore::commit`]) | the new version, complete |
//!
//! So one atomic write activates the files and the image records together,
//! and the history never names a version that was not active. A start removes
//! the garbage.
//!
//! The files of the active and the previous version stay, and those of a
//! version that a snapshot still holds. Of the others only the history entry
//! is left.

mod staged;
mod store;

pub use staged::{StagedCatalogue, VerifiedCatalogue};
pub use store::{CatalogueError, CatalogueStatus, CatalogueStore, CommittedVersion};

/// The mode of each file and folder: script texts and the names of secrets
/// are for the server alone.
const FILE_MODE: u32 = 0o600;
const EXECUTABLE_MODE: u32 = 0o700;
const DIR_MODE: u32 = 0o700;

/// The files of a version inside its directory.
const FILES_DIR: &str = "files";

/// The manifest of a version inside its directory.
const MANIFEST_FILE: &str = "manifest.json";
