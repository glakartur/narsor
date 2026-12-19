//! Reading the runtime catalogue and the profiles of a catalogue root.
//!
//! ```text
//! {catalog}/profiles/{id}.yaml   -- one user profile per file
//! {catalog}/runtime/runtime.yaml -- runtime bundle, tool packages, task image
//! {catalog}/runtime/components/  -- the scripts the task image names
//! ```
//!
//! A Kubernetes controller reads the same files from the `narsor-catalog`
//! ConfigMap, mounted read-only, whose keys are flat
//! ([`CatalogLayout::Flat`]):
//!
//! ```text
//! {dir}/runtime.yaml       -- the runtime catalogue
//! {dir}/profile-{id}.yaml  -- one user profile per key
//! ```
//!
//! One file per entry, the file name is the identifier. Nothing is cached:
//! every lookup reads the file, so a change made by the operator applies to
//! the next environment assembled, never to one already pinned (R18).

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use thiserror::Error;

use narsor_model::domain::is_reference_name;
use narsor_model::domain::runtime_catalog::RuntimeCatalog;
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
    /// The catalogue directory: `runtime/runtime.yaml`, `profiles/{id}.yaml`.
    #[default]
    Tree,
    /// The keys of a ConfigMap mounted as one directory: `runtime.yaml`,
    /// `profile-{id}.yaml`.
    Flat,
}

/// Reads the runtime catalogue and the profiles under one catalogue root.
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

    /// The directory the runtime catalogue and its scripts are in.
    fn runtime_dir(&self) -> PathBuf {
        match self.layout {
            CatalogLayout::Tree => self.paths.runtime_dir(),
            CatalogLayout::Flat => self.paths.root().to_path_buf(),
        }
    }

    /// The sets folder of the catalogue, where set component scripts are
    /// read from. The flat layout (a ConfigMap) has none.
    fn sets_dir(&self) -> Option<PathBuf> {
        match self.layout {
            CatalogLayout::Tree => Some(self.paths.sets_dir()),
            CatalogLayout::Flat => None,
        }
    }

    /// The runtime catalogue with the place it was read from, or `None`
    /// when there is none.
    ///
    /// It is `{catalog}/runtime/runtime.yaml` (then `.yml`).
    pub fn runtime(&self) -> Result<Option<LocatedRuntime>, CatalogReadError> {
        let Some(file) = self.runtime_file()? else {
            return Ok(None);
        };
        let Some(catalog) = read_file::<RuntimeCatalog>(&file)? else {
            return Ok(None);
        };
        Ok(Some(LocatedRuntime {
            catalog,
            file,
            script_dir: self.runtime_dir(),
            sets_dir: self.sets_dir(),
        }))
    }

    /// The runtime catalogue file in use, `None` when there is none.
    pub fn runtime_file(&self) -> Result<Option<PathBuf>, CatalogReadError> {
        for extension in EXTENSIONS {
            let file = self.runtime_dir().join(format!("runtime.{extension}"));
            if file_exists(&file)? {
                return Ok(Some(file));
            }
        }
        Ok(None)
    }
}

/// The runtime catalogue and where it was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedRuntime {
    /// The catalogue itself.
    pub catalog: RuntimeCatalog,
    /// The file it was read from.
    pub file: PathBuf,
    /// The directory its script paths resolve from: the directory of
    /// `file`.
    pub script_dir: PathBuf,
    /// The sets folder set component scripts resolve from, `None` when the
    /// catalogue has none (the flat layout).
    pub sets_dir: Option<PathBuf>,
}

fn file_exists(path: &Path) -> Result<bool, CatalogReadError> {
    match std::fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(false),
        Err(source) => Err(CatalogReadError::Storage {
            path: path.to_path_buf(),
            source,
        }),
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
