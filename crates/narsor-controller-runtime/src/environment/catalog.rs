//! Reading the profiles of a catalogue root.
//!
//! ```text
//! {catalog}/profiles/{id}.yaml   -- one user profile per file
//! ```
//!
//! A Kubernetes controller reads the same files from the `narsor-catalog`
//! ConfigMap, mounted read-only, whose keys are flat
//! ([`CatalogLayout::Flat`]):
//!
//! ```text
//! {dir}/profile-{id}.yaml  -- one user profile per key
//! ```
//!
//! No controller reads `runtime/runtime.yaml`: the task image, its tools
//! and its secrets come from the record the owner published.
//!
//! One file per entry, the file name is the identifier. Nothing is cached:
//! every lookup reads the file, so a change made by the operator applies to
//! the next environment assembled, never to one already pinned (R18).

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use thiserror::Error;

use narsor_model::domain::is_reference_name;
use narsor_shared::catalog_paths::CatalogPaths;

use super::profile::ProfileRecord;

/// File extensions an entry may use, in lookup order.
pub const EXTENSIONS: [&str; 2] = ["yaml", "yml"];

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

/// How the files of a catalogue root are laid out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CatalogLayout {
    /// The catalogue directory: `profiles/{id}.yaml`.
    #[default]
    Tree,
    /// The keys of a ConfigMap mounted as one directory:
    /// `profile-{id}.yaml`.
    Flat,
}

/// Reads the profiles under one catalogue root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogReader {
    paths: CatalogPaths,
    layout: CatalogLayout,
}

impl CatalogReader {
    /// The catalogue under `root`. Nothing is read here.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self::with_layout(root, CatalogLayout::Tree)
    }

    /// The catalogue under `root`, laid out as `layout`.
    pub fn with_layout(root: impl Into<PathBuf>, layout: CatalogLayout) -> Self {
        Self {
            paths: CatalogPaths::new(root),
            layout,
        }
    }

    /// The profile `id`, or `None` when none is defined.
    pub fn profile(&self, id: &str) -> Result<Option<ProfileRecord>, CatalogReadError> {
        let record = match self.layout {
            CatalogLayout::Tree => read_entry::<ProfileRecord>(&self.paths.profiles_dir(), id)?,
            CatalogLayout::Flat => {
                read_entry::<ProfileRecord>(self.paths.root(), &format!("profile-{id}"))?
            }
        };
        Ok(record.map(|mut record| {
            record.id = id.to_string();
            record
        }))
    }
}

/// Reads `{dir}/{id}.yaml` (then `.yml`). An id that could not name a file
/// is simply absent: it can never have been stored.
pub fn read_entry<T: DeserializeOwned>(
    dir: &Path,
    id: &str,
) -> Result<Option<T>, CatalogReadError> {
    if !is_reference_name(id) {
        return Ok(None);
    }
    for extension in EXTENSIONS {
        if let Some(entry) = read_file(&dir.join(format!("{id}.{extension}")))? {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

/// Reads one YAML file; `None` when it does not exist.
pub fn read_file<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, CatalogReadError> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(CatalogReadError::Storage {
                path: path.to_path_buf(),
                source,
            })
        }
    };
    serde_yaml::from_str(&contents)
        .map(Some)
        .map_err(|source| CatalogReadError::Corrupt {
            path: path.to_path_buf(),
            message: source.to_string(),
        })
}
