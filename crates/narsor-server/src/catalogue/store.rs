//! The versions on disk, the pointer to the active one, and its snapshot.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};

use chrono::Utc;
use narsor_catalog::digest::sha256_hex;
use narsor_catalog::manifest::{content_digest, version_id};
use narsor_catalog::validate::ValidationProblem;
use narsor_engine::catalogue::{CatalogueHandle, CatalogueSnapshot};
use narsor_engine::persistence::atomic::{
    cleanup_orphaned_temp_files, read_json, subdirectories, sync_path, sync_tree,
    write_json_atomic_with_mode,
};
use narsor_engine::persistence::paths::ServerStatePaths;
use narsor_engine::persistence::PersistenceError;
use narsor_protocol::controller::{
    CatalogueContent, CatalogueFileBytes, CatalogueManifest, CatalogueVersionId,
    CatalogueVersionRecord, CatalogueVersionResponse, InstanceId, KeptImages,
    CATALOGUE_MANIFEST_FORMAT,
};
use serde::{Deserialize, Serialize};

use super::staged::{create_dir, StagedCatalogue, VerifiedCatalogue};
use super::{FILES_DIR, FILE_MODE, MANIFEST_FILE};

/// The only format of `active.json` this build reads and writes.
const POINTER_FORMAT: u32 = 1;

/// How many versions keep their files: the active and the previous one.
const KEPT_VERSIONS: usize = 2;

/// `active.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pointer {
    format: u32,
    /// Every version, oldest first. The last one is active.
    versions: Vec<CatalogueVersionRecord>,
}

/// `instance.json`.
#[derive(Debug, Serialize, Deserialize)]
struct Instance {
    id: InstanceId,
}

/// Why the store did not do what was asked. Nothing changed then.
#[derive(Debug, thiserror::Error)]
pub enum CatalogueError {
    /// Another version is active than the request expected.
    #[error("the active catalogue is {}, not the expected one", shown(active))]
    NotCurrent {
        /// The active version, `None` before the first approval.
        active: Option<CatalogueVersionId>,
    },
    /// The files are not a catalogue that can be activated.
    #[error("the catalogue is not valid: {}", lines(.0))]
    Invalid(Vec<ValidationProblem>),
    /// There is no version before the expected one.
    #[error("there is no previous version of the catalogue")]
    NoPrevious,
    /// The disk failed, or the stored state cannot be used.
    #[error(transparent)]
    Store(#[from] PersistenceError),
}

fn shown(version: &Option<CatalogueVersionId>) -> String {
    version
        .as_ref()
        .map_or_else(|| "not there yet".to_string(), ToString::to_string)
}

fn lines(problems: &[ValidationProblem]) -> String {
    let lines: Vec<_> = problems.iter().map(ToString::to_string).collect();
    lines.join("; ")
}

/// The answer to a commit or a restore that succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedVersion {
    /// The version that holds the content.
    pub version: CatalogueVersionRecord,
    /// The version that is active now: a newer one when the request is a
    /// late repeat.
    pub active: CatalogueVersionId,
}

/// The versions, all read at one moment.
#[derive(Debug, Clone)]
pub struct CatalogueStatus {
    /// Every version that was ever active, oldest first; the last one is
    /// active now. Empty before the first approval.
    pub history: Vec<CatalogueVersionRecord>,
    /// The snapshot of the active version.
    pub active: Option<Arc<CatalogueSnapshot>>,
}

impl CatalogueStatus {
    /// How the active version is named.
    pub fn active_id(&self) -> Option<&CatalogueVersionId> {
        self.history.last().map(|record| &record.id)
    }
}

/// The version store of the instance, and the handle that gives every
/// operation the active version. One server process uses it: the daemon's
/// instance lock keeps a second one away.
pub struct CatalogueStore {
    paths: ServerStatePaths,
    instance: InstanceId,
    /// What operations read until the first approval.
    unapproved: Arc<CatalogueSnapshot>,
    state: RwLock<CatalogueStatus>,
    /// Held while a version is written and activated. The versions that were
    /// active before, with the snapshots that may still be read.
    writer: Mutex<Vec<(u64, Weak<CatalogueSnapshot>)>>,
}

impl std::fmt::Debug for CatalogueStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CatalogueStore")
            .field("paths", &self.paths)
            .field("instance", &self.instance)
            .finish_non_exhaustive()
    }
}

impl CatalogueHandle for CatalogueStore {
    fn snapshot(&self) -> Arc<CatalogueSnapshot> {
        let active = self.read_state().active.clone();
        active.unwrap_or_else(|| Arc::clone(&self.unapproved))
    }

    fn superseded(&self) -> Vec<CatalogueSnapshot> {
        let before: Vec<_> = {
            let state = self.read_state();
            let recent = state.history.iter().rev().take(KEPT_VERSIONS).skip(1);
            recent.map(|record| record.id.clone()).collect()
        };
        before
            .iter()
            // A version whose files went away meanwhile is not kept any more.
            .filter_map(|id| {
                let manifest = self.manifest(id).ok()?;
                let files = self.version_dir(id.number).join(FILES_DIR);
                Some(CatalogueSnapshot::of_version(files, manifest))
            })
            .collect()
    }

    fn kept_images(&self) -> Option<KeptImages> {
        let mut kept = KeptImages {
            instance: self.instance.clone(),
            images: BTreeSet::new(),
        };
        // No activation changes or removes a version meanwhile.
        let superseded = self.lock_writer();
        // An operation that started before an activation still gives out what
        // its own version says.
        for snapshot in superseded.iter().filter_map(|(_, held)| held.upgrade()) {
            if let Some(version) = snapshot.version() {
                let images = version.manifest().content.images.values();
                images.for_each(|record| kept.add(record));
            }
        }
        let history = self.status().history;
        for record in history.iter().rev().take(KEPT_VERSIONS) {
            match self.manifest(&record.id) {
                Ok(manifest) => {
                    let images = manifest.content.images.values();
                    images.for_each(|record| kept.add(record));
                }
                Err(error) => {
                    tracing::warn!(%error, "catalogue: the images of a version are not known");
                    return None;
                }
            }
        }
        Some(kept)
    }
}

impl CatalogueStore {
    /// Opens the store of the server's state at a start, and removes what an
    /// interrupted write left. The first start makes the id of the instance.
    ///
    /// A state that cannot be read is an error: another catalogue than the
    /// approved one must not run in its place.
    pub fn open(paths: ServerStatePaths) -> Result<Self, CatalogueError> {
        for dir in [
            paths.catalogue_versions_dir(),
            paths.catalogue_staging_dir(),
        ] {
            create_dir(&dir)?;
        }
        sync_path(&paths.catalogue_dir())?;
        let history = match read_if_exists::<Pointer>(paths.catalogue_active_file())? {
            None => Vec::new(),
            Some(pointer) if pointer.format == POINTER_FORMAT => pointer.versions,
            Some(pointer) => {
                return Err(unusable(
                    paths.catalogue_active_file(),
                    format!("format {} is unknown", pointer.format),
                ))
            }
        };
        // The first version is 1: this directory never exists.
        let nowhere = paths.catalogue_versions_dir().join("0");
        let store = Self {
            instance: instance_id(&paths)?,
            paths,
            unapproved: Arc::new(CatalogueSnapshot::unapproved(nowhere)),
            state: RwLock::new(CatalogueStatus {
                active: None,
                history: Vec::new(),
            }),
            writer: Mutex::default(),
        };
        let active = match history.last() {
            Some(record) => {
                let manifest = store.manifest(&record.id)?;
                let files = store.version_dir(record.id.number).join(FILES_DIR);
                if !files.is_dir() {
                    return Err(unusable(
                        files,
                        "the files of the active version are missing",
                    ));
                }
                Some(Arc::new(CatalogueSnapshot::of_version(files, manifest)))
            }
            None => None,
        };
        *store.state.write().unwrap_or_else(PoisonError::into_inner) =
            CatalogueStatus { history, active };
        store.remove_leftovers();
        Ok(store)
    }

    /// The identity of the instance.
    pub fn instance_id(&self) -> &InstanceId {
        &self.instance
    }

    /// The active version and the history, as they are together.
    pub fn status(&self) -> CatalogueStatus {
        self.read_state().clone()
    }

    /// The version `number` with all its files; `None` when it is neither the
    /// active nor the previous one.
    pub fn read_version(
        &self,
        number: u64,
    ) -> Result<Option<CatalogueVersionResponse>, CatalogueError> {
        // No commit removes the files meanwhile.
        let _writer = self.lock_writer();
        let kept = {
            let state = self.read_state();
            let mut recent = state.history.iter().rev().take(KEPT_VERSIONS);
            recent.find(|record| record.id.number == number).cloned()
        };
        let Some(CatalogueVersionRecord { id, .. }) = kept else {
            return Ok(None);
        };
        let manifest = self.manifest(&id)?;
        let mut files = BTreeMap::new();
        for (path, listed) in &manifest.content.files {
            let source = self.version_dir(number).join(FILES_DIR).join(path);
            let bytes = fs::read(&source).map_err(|error| PersistenceError::io(&source, error))?;
            if sha256_hex(&bytes) != listed.sha256 {
                return Err(unusable(source, "it is not the file that was approved"));
            }
            files.insert(path.clone(), CatalogueFileBytes(bytes));
        }
        Ok(Some(CatalogueVersionResponse {
            id,
            manifest,
            files,
        }))
    }

    /// An empty place for the files of a commit.
    pub fn stage(&self) -> Result<StagedCatalogue, CatalogueError> {
        StagedCatalogue::begin(&self.paths.catalogue_staging_dir())
    }

    /// What a commit of the content with `content_digest` on the version
    /// `expected` would find before anything is written: `Some` when it was
    /// committed before, `None` when it may go on.
    pub fn check_base(
        &self,
        expected: Option<&CatalogueVersionId>,
        content_digest: &str,
    ) -> Result<Option<CommittedVersion>, CatalogueError> {
        let state = self.read_state();
        let active = state.active_id();
        if let Some(active) = active {
            let repeated = state.history.iter().rev().find(|record| {
                record.base.as_ref() == expected && record.content_digest == content_digest
            });
            if let Some(version) = repeated {
                return Ok(Some(CommittedVersion {
                    version: version.clone(),
                    active: active.clone(),
                }));
            }
        }
        if active != expected {
            return Err(CatalogueError::NotCurrent {
                active: active.cloned(),
            });
        }
        Ok(None)
    }

    /// Makes `verified` the active version, if `expected` is active now
    /// (`None`: no version is). The same commit again changes nothing and
    /// answers with the version it made before.
    pub fn commit(
        &self,
        expected: Option<&CatalogueVersionId>,
        verified: VerifiedCatalogue,
    ) -> Result<CommittedVersion, CatalogueError> {
        let mut superseded = self.lock_writer();
        if let Some(committed) = self.check_base(expected, &verified.content_digest)? {
            return Ok(committed);
        }
        self.activate(&mut superseded, verified)
    }

    /// Activates the content of the version before `expected` again, as a
    /// new version, if `expected` is active now. The same request again
    /// changes nothing.
    pub fn restore_previous(
        &self,
        expected: &CatalogueVersionId,
    ) -> Result<CommittedVersion, CatalogueError> {
        let mut superseded = self.lock_writer();
        let previous = {
            let state = self.read_state();
            let position = state
                .history
                .iter()
                .position(|record| record.id == *expected)
                .ok_or_else(|| CatalogueError::NotCurrent {
                    active: state.active_id().cloned(),
                })?;
            position
                .checked_sub(1)
                .map(|before| state.history[before].clone())
                .ok_or(CatalogueError::NoPrevious)?
        };
        if let Some(committed) = self.check_base(Some(expected), &previous.content_digest)? {
            return Ok(committed);
        }
        let content = self.manifest(&previous.id)?.content;
        let staged = self.copy_of(&previous.id, &content)?;
        self.activate(
            &mut superseded,
            VerifiedCatalogue {
                staged,
                content_digest: content_digest(&content),
                content,
            },
        )
    }

    /// The files of the kept version `id` in a new staged directory, checked
    /// against its manifest. They were valid when they were approved, so
    /// they are not validated again.
    fn copy_of(
        &self,
        id: &CatalogueVersionId,
        content: &CatalogueContent,
    ) -> Result<StagedCatalogue, CatalogueError> {
        let files = self.version_dir(id.number).join(FILES_DIR);
        let staged = self.stage()?;
        for (path, file) in &content.files {
            let source = files.join(path);
            let bytes = fs::read(&source).map_err(|error| PersistenceError::io(&source, error))?;
            staged.add_file(path, &bytes, file.executable)?;
        }
        let problems = staged.differences(content)?;
        if problems.is_empty() {
            Ok(staged)
        } else {
            Err(CatalogueError::Invalid(problems))
        }
    }

    /// Writes `verified` as the next version, then replaces the pointer. The
    /// caller holds the writer lock and has checked the base.
    fn activate(
        &self,
        superseded: &mut Vec<(u64, Weak<CatalogueSnapshot>)>,
        verified: VerifiedCatalogue,
    ) -> Result<CommittedVersion, CatalogueError> {
        let VerifiedCatalogue {
            staged,
            content,
            content_digest,
        } = verified;
        let CatalogueStatus {
            mut history,
            active,
        } = self.status();
        let base = history.last().map(|record| record.id.clone());
        let manifest = CatalogueManifest {
            format: CATALOGUE_MANIFEST_FORMAT,
            number: base.as_ref().map_or(1, |base| base.number + 1),
            base: base.clone(),
            activated_at: Utc::now(),
            content,
        };
        let version = CatalogueVersionRecord {
            id: version_id(&manifest),
            base,
            content_digest,
            activated_at: manifest.activated_at,
        };
        write_json_atomic_with_mode(&staged.dir().join(MANIFEST_FILE), &manifest, FILE_MODE)?;
        sync_tree(staged.dir())?;
        let dir = self.version_dir(manifest.number);
        remove_dir(&dir)?;
        fs::rename(staged.dir(), &dir).map_err(|error| PersistenceError::io(&dir, error))?;
        history.push(version.clone());
        let pointer = Pointer {
            format: POINTER_FORMAT,
            versions: history,
        };
        // After an error the directory stays: the pointer can already be
        // replaced when only its sync failed, and it must not name a version
        // without files. If it does not name it, the next commit or the next
        // start removes the directory.
        sync_path(&self.paths.catalogue_versions_dir())?;
        write_json_atomic_with_mode(&self.paths.catalogue_active_file(), &pointer, FILE_MODE)?;
        tracing::info!(version = %version.id, "catalogue: a version is active");
        if let (Some(before), Some(snapshot)) = (&version.base, &active) {
            superseded.push((before.number, Arc::downgrade(snapshot)));
        }
        let snapshot = CatalogueSnapshot::of_version(dir.join(FILES_DIR), manifest);
        *self.state.write().unwrap_or_else(PoisonError::into_inner) = CatalogueStatus {
            history: pointer.versions,
            active: Some(Arc::new(snapshot)),
        };
        // Else this function itself would hold the old version.
        drop(active);
        superseded.retain(|(_, snapshot)| snapshot.strong_count() > 0);
        let held = superseded.iter().map(|(number, _)| *number).collect();
        self.remove_versions_except(held);
        Ok(CommittedVersion {
            active: version.id.clone(),
            version,
        })
    }

    /// The manifest of the kept version `id`.
    fn manifest(&self, id: &CatalogueVersionId) -> Result<CatalogueManifest, CatalogueError> {
        let path = self.version_dir(id.number).join(MANIFEST_FILE);
        let manifest: CatalogueManifest = read_json(&path)?;
        if manifest.format != CATALOGUE_MANIFEST_FORMAT || version_id(&manifest) != *id {
            return Err(unusable(path, format!("it is not the manifest of {id}")));
        }
        Ok(manifest)
    }

    fn version_dir(&self, number: u64) -> PathBuf {
        self.paths.catalogue_versions_dir().join(number.to_string())
    }

    /// Removes what interrupted writes left. A failure is logged: garbage
    /// does no harm.
    fn remove_leftovers(&self) {
        if let Err(error) = cleanup_orphaned_temp_files(&self.paths.catalogue_dir()) {
            tracing::warn!(%error, "catalogue: cannot remove an interrupted write");
        }
        for dir in subdirectories(&self.paths.catalogue_staging_dir()).unwrap_or_default() {
            log_removal(remove_dir(&dir));
        }
        self.remove_versions_except(BTreeSet::new());
    }

    /// Removes every version but the active one, the previous one and those
    /// in `held`.
    fn remove_versions_except(&self, mut held: BTreeSet<u64>) {
        let recent = self.read_state();
        held.extend(
            recent
                .history
                .iter()
                .rev()
                .take(KEPT_VERSIONS)
                .map(|kept| kept.id.number),
        );
        drop(recent);
        let kept: BTreeSet<PathBuf> = held.into_iter().map(|n| self.version_dir(n)).collect();
        match subdirectories(&self.paths.catalogue_versions_dir()) {
            Ok(dirs) => dirs
                .into_iter()
                .filter(|dir| !kept.contains(dir))
                .for_each(|dir| log_removal(remove_dir(&dir))),
            Err(error) => log_removal(Err(error)),
        }
    }

    fn read_state(&self) -> std::sync::RwLockReadGuard<'_, CatalogueStatus> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_writer(&self) -> std::sync::MutexGuard<'_, Vec<(u64, Weak<CatalogueSnapshot>)>> {
        self.writer.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The stored id of the instance, or a new one that is stored now.
fn instance_id(paths: &ServerStatePaths) -> Result<InstanceId, CatalogueError> {
    let path = paths.catalogue_instance_file();
    if let Some(instance) = read_if_exists::<Instance>(path.clone())? {
        return Ok(instance.id);
    }
    let instance = Instance {
        id: InstanceId::generate(),
    };
    write_json_atomic_with_mode(&path, &instance, FILE_MODE)?;
    Ok(instance.id)
}

/// Reads the JSON file `path`; `None` only when it does not exist.
fn read_if_exists<T: serde::de::DeserializeOwned>(
    path: PathBuf,
) -> Result<Option<T>, PersistenceError> {
    match read_json(&path) {
        Err(PersistenceError::Io { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            Ok(None)
        }
        read => read.map(Some),
    }
}

/// Removes the directory `dir`, if there is one.
fn remove_dir(dir: &std::path::Path) -> Result<(), PersistenceError> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(PersistenceError::io(dir, error))
        }
        _ => Ok(()),
    }
}

fn log_removal(removed: Result<(), PersistenceError>) {
    if let Err(error) = removed {
        tracing::warn!(%error, "catalogue: cannot remove an old version");
    }
}

fn unusable(path: PathBuf, reason: impl Into<String>) -> CatalogueError {
    PersistenceError::io(path, std::io::Error::other(reason.into())).into()
}
