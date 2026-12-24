//! Reading the profiles of a catalogue root.
//!
//! ```text
//! {catalog}/profiles/{id}.yaml   -- one user profile per file
//! ```
//!
//! Only the server reads the files. A controller gets the text of a profile
//! ([`CatalogReader::profile_text`]) from it, together with the image of the
//! same catalogue version.
//!
//! One file per entry, the file name is the identifier. Nothing is cached:
//! every lookup reads the file.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use thiserror::Error;

use narsor_model::domain::is_reference_name;
use narsor_shared::catalog_paths::CatalogPaths;

use super::profile::ProfileRecord;
pub use crate::EXTENSIONS;

/// A catalogue file that could not be read.
#[derive(Debug, Error)]
pub enum CatalogReadError {
    /// Reading failed.
    #[error("environment catalogue '{}' is unusable: {source}", path.display())]
    Storage {
        /// The file or directory.
        path: PathBuf,
        /// What failed.
        #[source]
        source: std::io::Error,
    },
    /// The file is there but is not a valid entry.
    #[error("environment catalogue entry '{}' cannot be read: {message}", path.display())]
    Corrupt {
        /// The file.
        path: PathBuf,
        /// What is wrong.
        message: String,
    },
}

/// Reads the profiles under one catalogue root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogReader {
    paths: CatalogPaths,
}

impl CatalogReader {
    /// The catalogue under `root`. Nothing is read here.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            paths: CatalogPaths::new(root),
        }
    }

    /// The profile `id`, or `None` when none is defined.
    pub fn profile(&self, id: &str) -> Result<Option<ProfileRecord>, CatalogReadError> {
        let record = read_entry::<ProfileRecord>(&self.paths.profiles_dir(), id)?;
        Ok(record.map(|mut record| {
            record.id = id.to_string();
            record
        }))
    }

    /// The text of the file of the profile `id`, not checked; `None` when
    /// none is defined.
    pub fn profile_text(&self, id: &str) -> Result<Option<String>, CatalogReadError> {
        find_entry(&self.paths.profiles_dir(), id, read_text)
    }
}

/// Reads `{dir}/{id}.yaml` (then `.yml`). An id that could not name a file
/// is simply absent: it can never have been stored.
pub fn read_entry<T: DeserializeOwned>(
    dir: &Path,
    id: &str,
) -> Result<Option<T>, CatalogReadError> {
    find_entry(dir, id, read_file)
}

fn find_entry<T>(
    dir: &Path,
    id: &str,
    read: impl Fn(&Path) -> Result<Option<T>, CatalogReadError>,
) -> Result<Option<T>, CatalogReadError> {
    if !is_reference_name(id) {
        return Ok(None);
    }
    for extension in EXTENSIONS {
        if let Some(entry) = read(&dir.join(format!("{id}.{extension}")))? {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

fn read_text(path: &Path) -> Result<Option<String>, CatalogReadError> {
    match std::fs::read_to_string(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(CatalogReadError::Storage {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Reads one YAML file; `None` when it does not exist.
pub fn read_file<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, CatalogReadError> {
    let Some(contents) = read_text(path)? else {
        return Ok(None);
    };
    serde_yaml::from_str(&contents)
        .map(Some)
        .map_err(|source| CatalogReadError::Corrupt {
            path: path.to_path_buf(),
            message: source.to_string(),
        })
}
