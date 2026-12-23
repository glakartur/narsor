//! The user profiles of a catalogue: [`profile`] is one file and its checks,
//! [`reader`] finds it.

pub mod profile;
pub mod reader;

pub use profile::{ProfileRecord, ProfileSecret, DEFAULT_PROFILE};
pub use reader::{CatalogLayout, CatalogReadError, CatalogReader};
