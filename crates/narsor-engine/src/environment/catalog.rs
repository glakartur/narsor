//! The environment catalogue on disk: backends, profiles, the runtime.
//!
//! ```text
//! {catalog}/backends/{id}.yaml   -- one execution backend per file
//! {catalog}/profiles/{id}.yaml   -- one user profile per file
//! {catalog}/runtime/runtime.yaml -- runtime bundle, tool packages, task image
//! {catalog}/runtime/components/  -- the scripts the task image names
//! ```
//!
//! The same layout and the same reasons as the repository registry
//! ([`crate::registry`]): one file per entry, the file name is the
//! identifier, entries are independent, and the directory maps onto a
//! ConfigMap one key at a time. Like the registry, nothing is cached: every
//! lookup reads the file, so a change made by the operator applies to the
//! *next* task created, and never to one that already resolved its
//! environment (R18).

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::Serialize;
use thiserror::Error;

use crate::persistence::{write_atomic, CatalogPaths, PersistenceError};

use super::backend::BackendRecord;
use super::profile::{ProfileRecord, RuntimeCatalog};

/// File extensions an entry (and a queue file of the automation catalogue)
/// may use, in lookup order.
pub(crate) const EXTENSIONS: [&str; 2] = ["yaml", "yml"];

/// A catalogue file that could not be used.
#[derive(Debug, Error)]
pub enum CatalogError {
    /// Reading or writing failed.
    #[error("environment catalogue '{path}' is unusable: {source}")]
    Storage {
        /// The file or directory.
        path: PathBuf,
        /// What failed.
        #[source]
        source: PersistenceError,
    },
    /// The file is there but is not a valid entry.
    #[error("environment catalogue entry '{path}' cannot be read: {message}")]
    Corrupt {
        /// The file.
        path: PathBuf,
        /// What is wrong.
        message: String,
    },
    /// An entry refused before it was stored.
    #[error("environment catalogue entry '{id}' is invalid: {}", problems.join("; "))]
    Invalid {
        /// The entry.
        id: String,
        /// Every problem found.
        problems: Vec<String>,
    },
    /// The server's one backend record cannot be chosen: an external
    /// controller needs exactly one file in `backends/`.
    #[error(
        "a server whose tasks run on an external controller needs exactly one backend file in \
         '{}', {}",
        dir.display(),
        match found.as_slice() {
            [] => "and it holds none".to_string(),
            found => format!(
                "and it holds {}: {}; keep one of them",
                found.len(),
                found.join(", ")
            ),
        }
    )]
    NoServerBackend {
        /// The `backends/` directory.
        dir: PathBuf,
        /// The ids of the backend files it holds, sorted.
        found: Vec<String>,
    },
}

/// Which controller runs the server's tasks, as far as the choice of the
/// server's one backend record needs it.
///
/// Phase A of the one-server-one-backend change keeps one catalogue backend
/// record per server, chosen without an id (plan
/// `2026-12-12-1522-refactor-one-server-one-backend`, Key Technical
/// Decisions). The server derives this from whether it starts its own local
/// controller; the setting `server.controller` (U4) replaces that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerController {
    /// The server starts its own local controller: the built-in `local`
    /// record, or `backends/local.yaml` when the catalogue declares it.
    Local,
    /// An enrolled controller runs the tasks: the one file in `backends/`.
    External,
}

/// Reads and writes the environment catalogue under one catalogue root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentCatalog {
    paths: CatalogPaths,
}

impl EnvironmentCatalog {
    /// The catalogue under `root`. Nothing is read or created here.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            paths: CatalogPaths::new(root),
        }
    }

    /// The backend record `id` the catalogue declares, or `None`.
    pub fn backend(&self, id: &str) -> Result<Option<BackendRecord>, CatalogError> {
        Ok(
            read_entry::<BackendRecord>(&self.paths.backends_dir(), id)?.map(|mut record| {
                record.id = id.to_string();
                record
            }),
        )
    }

    /// The ids of the backend files in `backends/`, sorted. A file whose
    /// name is no usable id is left out: no lookup could ever read it.
    pub fn backend_ids(&self) -> Result<Vec<String>, CatalogError> {
        let dir = self.paths.backends_dir();
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(source) if source.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(CatalogError::Storage {
                    source: PersistenceError::io(&dir, source),
                    path: dir,
                })
            }
        };
        let mut ids = std::collections::BTreeSet::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let extension = path.extension().and_then(|extension| extension.to_str());
            let stem = path.file_stem().and_then(|stem| stem.to_str());
            if let (Some(extension), Some(stem)) = (extension, stem) {
                if EXTENSIONS.contains(&extension)
                    && super::backend::is_reference_name(stem)
                    && path.is_file()
                {
                    ids.insert(stem.to_string());
                }
            }
        }
        Ok(ids.into_iter().collect())
    }

    /// The server's one backend record (Phase A), read now.
    ///
    /// With [`ServerController::Local`], `backends/local.yaml` when it is
    /// declared, else the built-in local record; it must be of kind
    /// `local`. With [`ServerController::External`], the one file in
    /// `backends/`, refused with [`CatalogError::NoServerBackend`], naming
    /// them, when there are none or several. The record is not checked
    /// for problems here.
    pub fn server_backend(
        &self,
        controller: ServerController,
    ) -> Result<BackendRecord, CatalogError> {
        match controller {
            ServerController::Local => {
                let record = self
                    .backend(BackendRecord::LOCAL_ID)?
                    .unwrap_or_else(BackendRecord::builtin_local);
                if record.kind != super::backend::RecordKind::Local {
                    return Err(CatalogError::Invalid {
                        id: record.id,
                        problems: vec![
                            "a server that starts its own local controller needs this backend \
                             to be of kind 'local'"
                                .to_string(),
                        ],
                    });
                }
                Ok(record)
            }
            ServerController::External => {
                let found = self.backend_ids()?;
                let [id] = found.as_slice() else {
                    return Err(CatalogError::NoServerBackend {
                        dir: self.paths.backends_dir(),
                        found,
                    });
                };
                self.backend(id)?
                    .ok_or_else(|| CatalogError::NoServerBackend {
                        dir: self.paths.backends_dir(),
                        found: Vec::new(),
                    })
            }
        }
    }

    /// Stores a backend record after validating it.
    pub fn save_backend(&self, record: &BackendRecord) -> Result<(), CatalogError> {
        refuse_problems(&record.id, record.problems())?;
        write_entry(
            &self
                .paths
                .backends_dir()
                .join(format!("{}.yaml", record.id)),
            record,
        )
    }

    /// The profile `id`, or `None` when none is defined.
    pub fn profile(&self, id: &str) -> Result<Option<ProfileRecord>, CatalogError> {
        Ok(
            read_entry::<ProfileRecord>(&self.paths.profiles_dir(), id)?.map(|mut record| {
                record.id = id.to_string();
                record
            }),
        )
    }

    /// Stores a profile after validating it.
    pub fn save_profile(&self, record: &ProfileRecord) -> Result<(), CatalogError> {
        refuse_problems(&record.id, record.problems())?;
        write_entry(
            &self
                .paths
                .profiles_dir()
                .join(format!("{}.yaml", record.id)),
            record,
        )
    }

    /// The runtime catalogue with the place it was read from, or `None`
    /// when there is none.
    ///
    /// It is `{catalog}/runtime/runtime.yaml` (then `.yml`).
    pub fn runtime(&self) -> Result<Option<LocatedRuntime>, CatalogError> {
        let Some(file) = self.locate_runtime()? else {
            return Ok(None);
        };
        let Some(catalog) = read_file::<RuntimeCatalog>(&file)? else {
            return Ok(None);
        };
        Ok(Some(LocatedRuntime {
            catalog,
            file,
            script_dir: self.paths.runtime_dir(),
        }))
    }

    /// Stores the runtime catalogue after validating it, into the file in
    /// use, else into `{catalog}/runtime/runtime.yaml`.
    pub fn save_runtime(&self, runtime: &RuntimeCatalog) -> Result<(), CatalogError> {
        refuse_problems("runtime", runtime.problems())?;
        let file = match self.locate_runtime()? {
            Some(file) => file,
            None => self.paths.runtime_file(),
        };
        write_entry(&file, runtime)
    }

    /// The runtime catalogue file in use.
    fn locate_runtime(&self) -> Result<Option<PathBuf>, CatalogError> {
        for extension in EXTENSIONS {
            let file = self
                .paths
                .runtime_dir()
                .join(format!("runtime.{extension}"));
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
}

fn file_exists(path: &Path) -> Result<bool, CatalogError> {
    match std::fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(false),
        Err(source) => Err(CatalogError::Storage {
            path: path.to_path_buf(),
            source: PersistenceError::io(path, source),
        }),
    }
}

fn refuse_problems(id: &str, problems: Vec<String>) -> Result<(), CatalogError> {
    if problems.is_empty() {
        Ok(())
    } else {
        Err(CatalogError::Invalid {
            id: id.to_string(),
            problems,
        })
    }
}

/// Reads `{dir}/{id}.yaml` (then `.yml`). An id that could not name a file
/// is simply absent: it can never have been stored.
fn read_entry<T: DeserializeOwned>(dir: &Path, id: &str) -> Result<Option<T>, CatalogError> {
    if !super::backend::is_reference_name(id) {
        return Ok(None);
    }
    for extension in EXTENSIONS {
        if let Some(entry) = read_file(&dir.join(format!("{id}.{extension}")))? {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

fn read_file<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, CatalogError> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(CatalogError::Storage {
                path: path.to_path_buf(),
                source: PersistenceError::io(path, source),
            })
        }
    };
    serde_yaml::from_str(&contents)
        .map(Some)
        .map_err(|source| CatalogError::Corrupt {
            path: path.to_path_buf(),
            message: source.to_string(),
        })
}

fn write_entry<T: Serialize>(path: &Path, entry: &T) -> Result<(), CatalogError> {
    let text = serde_yaml::to_string(entry).map_err(|source| CatalogError::Corrupt {
        path: path.to_path_buf(),
        message: source.to_string(),
    })?;
    write_atomic(path, text.as_bytes()).map_err(|source| CatalogError::Storage {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A catalogue root in the temp directory, removed on drop.
    struct Root(PathBuf);

    impl Root {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("narsor-runtime-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).expect("catalogue root");
            Self(root)
        }

        fn write(&self, relative: &str, text: &str) {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            std::fs::write(path, text).expect("write");
        }

        fn catalog(&self) -> EnvironmentCatalog {
            EnvironmentCatalog::new(&self.0)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const RUNTIME: &str = "task_image:\n  base: debian:trixie-slim\n";

    fn empty_runtime() -> RuntimeCatalog {
        RuntimeCatalog {
            bundle: None,
            tools: Default::default(),
            task_image: None,
        }
    }

    #[test]
    fn the_runtime_catalogue_is_read_from_the_runtime_directory_only() {
        for file in ["runtime/runtime.yaml", "runtime/runtime.yml"] {
            let root = Root::new();
            root.write(file, RUNTIME);

            let located = root
                .catalog()
                .runtime()
                .expect(file)
                .unwrap_or_else(|| panic!("{file} is found"));

            assert!(located.catalog.task_image.is_some(), "{file}");
            assert_eq!(located.file, root.0.join(file), "{file}");
            assert_eq!(located.script_dir, root.0.join("runtime"), "{file}");
        }
        assert!(Root::new().catalog().runtime().unwrap().is_none());
        // The place of older catalogues is not read any more.
        let old = Root::new();
        old.write("runtime.yaml", RUNTIME);
        assert!(old.catalog().runtime().unwrap().is_none());
    }

    #[test]
    fn a_runtime_write_goes_to_the_file_in_use_or_else_the_runtime_directory() {
        let fresh = Root::new();
        fresh.catalog().save_runtime(&empty_runtime()).unwrap();
        assert!(fresh.0.join("runtime/runtime.yaml").is_file());
        assert!(!fresh.0.join("runtime.yaml").exists());

        let yml = Root::new();
        yml.write("runtime/runtime.yml", RUNTIME);
        yml.catalog().save_runtime(&empty_runtime()).unwrap();
        let rewritten = std::fs::read_to_string(yml.0.join("runtime/runtime.yml")).unwrap();
        assert!(!rewritten.contains("debian"), "{rewritten}");
        assert!(!yml.0.join("runtime/runtime.yaml").exists());
    }
}
