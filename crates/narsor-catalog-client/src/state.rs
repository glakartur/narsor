//! What this computer remembers about an instance.
//!
//! ```text
//! {state}/narsor-catalogue/<instance id>/     0700
//!     state.json      0600  address, consents, last check, skips
//!     base.json       0600  the version the folder was last in step with
//!     unsent.json     0600  a finished version that was not sent
//!     state.lock            held for one change of the files above
//!     job.lock              held for a check, an approval, a merge…
//!     fetched/              the copies of catalog sets, as a set store
//!     git/                  the HOME and known hosts of a git without the owner's access
//!     staging/<uuid>/       a catalogue under inspection, with <uuid>.lock
//! ```
//!
//! The name of the folder is the id that the server gives itself, because an
//! address can change and can be used again (KTD6). Nothing here is written
//! by a server, and nothing of it is sent to one.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use narsor_catalog::domain::catalog_set::RegisteredSet;
use narsor_protocol::controller::{
    CatalogueCommitRequest, CatalogueVersionId, InstanceId, RuntimeKey, TaskImageRecord,
};
use narsor_shared::private_files::{self, PrivateFileError, PrivateFileLock};
use narsor_shared::run_paths::prepare_private_dir;
use serde::{Deserialize, Serialize};

use crate::files::{write_tree, Files};

/// The directory of all instances below the state root.
const CATALOGUE_STATE_DIR: &str = "narsor-catalogue";

/// The paths of one instance.
#[derive(Debug, Clone)]
pub struct CatalogueStatePaths {
    parent: PathBuf,
    dir: PathBuf,
}

impl CatalogueStatePaths {
    pub fn new(state_root: impl AsRef<Path>, instance: &InstanceId) -> Self {
        let parent = state_root.as_ref().join(CATALOGUE_STATE_DIR);
        Self {
            dir: parent.join(instance.as_str()),
            parent,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The finished version that was not sent, when there is one.
    pub fn unsent_file(&self) -> PathBuf {
        self.dir.join("unsent.json")
    }

    fn state_file(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    fn base_file(&self) -> PathBuf {
        self.dir.join("base.json")
    }

    fn staging_dir(&self) -> PathBuf {
        self.dir.join("staging")
    }

    pub(crate) fn fetched_dir(&self) -> PathBuf {
        self.dir.join("fetched")
    }

    /// The private HOME and the known hosts of a git that must not use the
    /// access of the owner.
    pub(crate) fn git_dir(&self) -> PathBuf {
        self.dir.join("git")
    }
}

/// `state.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct InstanceState {
    /// Where the instance was reached, as the client names it.
    pub address: Option<String>,
    /// The content hashes the owner agreed to run or to fetch on this
    /// computer ([`crate::consent`]).
    pub consents: BTreeSet<String>,
    /// The last check of everything. The automatic check is due from it.
    pub last_check: Option<LastCheckState>,
    /// The last check of each source, also one of that source alone, by
    /// [`source_key`]. A client of an older version did not write it.
    pub checks: BTreeMap<String, LastCheckState>,
    /// The registration that each copy in `fetched/` was made for.
    pub fetched: BTreeMap<String, RegisteredSet>,
    /// What the last check found upstream.
    pub upstream: BTreeMap<RuntimeKey, UpstreamState>,
    /// The upstream changes the owner does not want, by their key.
    pub skipped: BTreeMap<RuntimeKey, String>,
    /// Where images were pushed last.
    pub registry_prefix: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LastCheckState {
    pub at: DateTime<Utc>,
    pub problems: Vec<String>,
}

/// The key of the own catalogue in [`InstanceState::checks`].
pub(crate) const OWN_CHECK: &str = "own";

/// The key of a source in [`InstanceState::checks`]: `own` or
/// `set:<prefix>`, so that a set cannot take the key of the own catalogue.
pub(crate) fn source_key(prefix: Option<&str>) -> String {
    match prefix {
        None => OWN_CHECK.to_string(),
        Some(prefix) => format!("set:{prefix}"),
    }
}

/// How a check names a problem of the set `prefix`.
pub(crate) fn set_problem_start(prefix: &str) -> String {
    format!("the catalog set '{prefix}'")
}

impl InstanceState {
    /// The last check of the own catalogue (`None`) or of the set `prefix`.
    /// A state file of an older client has no record of a source: it gives
    /// the time of the last whole check and the problems that name the
    /// source. With records, a source without one was never checked.
    pub fn source_check(&self, prefix: Option<&str>) -> Option<LastCheckState> {
        if let Some(found) = self.checks.get(&source_key(prefix)) {
            return Some(found.clone());
        }
        if !self.checks.is_empty() {
            return None;
        }
        let last = self.last_check.as_ref()?;
        let names_a_set = |problem: &String| problem.starts_with("the catalog set '");
        let problems = last
            .problems
            .iter()
            .filter(|problem| match prefix {
                Some(prefix) => problem.starts_with(&set_problem_start(prefix)),
                None => !names_a_set(problem),
            })
            .cloned()
            .collect();
        Some(LastCheckState {
            at: last.at,
            problems,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct UpstreamState {
    /// The definition that was checked. A result for another one says nothing.
    pub definition_hash: String,
    /// The record it was compared with, by its own definition and image.
    pub compared_with: Option<String>,
    pub changes: Vec<String>,
    pub unread: Vec<String>,
}

/// `base.json`: the common ancestor of the folder and the active version.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Base {
    /// The folder it is about. Another folder has no base.
    pub folder: PathBuf,
    pub id: CatalogueVersionId,
    /// The own files and the registrations. While conflicts are open, an item
    /// without a conflict is already the one of [`Merging::target`].
    pub files: Files,
    pub merging: Option<Merging>,
}

/// A merge with open conflicts.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Merging {
    /// The version that becomes the base when every conflict is closed.
    pub target: CatalogueVersionId,
    pub files: Files,
    /// The items that both sides changed.
    pub open: BTreeSet<String>,
}

/// `unsent.json`: a complete approved version.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Unsent {
    pub built_at: DateTime<Utc>,
    pub request: CatalogueCommitRequest,
    /// The folder it was approved from.
    pub folder: PathBuf,
    /// Whether the own files of the version came from the folder.
    pub has_own_folder: bool,
}

/// The part of [`Unsent`] with its images. The other parts are the files of a
/// complete catalogue, which are not kept.
#[derive(Deserialize)]
struct UnsentImages {
    request: RequestImages,
}

#[derive(Deserialize)]
struct RequestImages {
    content: ContentImages,
}

#[derive(Deserialize)]
struct ContentImages {
    images: BTreeMap<RuntimeKey, TaskImageRecord>,
}

/// Reads and writes the files of one instance.
#[derive(Debug, Clone)]
pub(crate) struct StateStore {
    pub paths: CatalogueStatePaths,
}

type Result<T> = std::result::Result<T, PrivateFileError>;

impl StateStore {
    pub fn new(state_root: &Path, instance: &InstanceId) -> Self {
        Self {
            paths: CatalogueStatePaths::new(state_root, instance),
        }
    }

    fn prepare(&self) -> Result<()> {
        prepare_private_dir(&self.paths.parent)?;
        prepare_private_dir(&self.paths.dir)?;
        Ok(())
    }

    fn lock(&self) -> Result<PrivateFileLock> {
        self.prepare()?;
        private_files::lock(&self.paths.dir.join("state.lock"))
    }

    /// The lock of an operation that changes the folder, the state or the
    /// server; `None` while another one runs, also in another program.
    pub fn try_job_lock(&self) -> Result<Option<PrivateFileLock>> {
        self.prepare()?;
        private_files::try_lock(&self.paths.dir.join("job.lock"))
    }

    pub fn read(&self) -> Result<InstanceState> {
        private_files::read_json_or_default(&self.paths.state_file())
    }

    /// Changes the state under its lock.
    pub fn update(&self, change: impl FnOnce(&mut InstanceState)) -> Result<()> {
        let _lock = self.lock()?;
        let mut state = self.read()?;
        change(&mut state);
        write_json(&self.paths.state_file(), &state)
    }

    pub fn base(&self) -> Result<Option<Base>> {
        private_files::read_json_or_default(&self.paths.base_file())
    }

    pub fn write_base(&self, base: &Base) -> Result<()> {
        self.prepare()?;
        write_json(&self.paths.base_file(), base)
    }

    pub fn unsent(&self) -> Result<Option<Unsent>> {
        private_files::read_json_or_default(&self.paths.unsent_file())
    }

    pub fn write_unsent(&self, unsent: &Unsent) -> Result<()> {
        self.prepare()?;
        write_json(&self.paths.unsent_file(), unsent)
    }

    pub fn remove_unsent(&self) -> Result<()> {
        match fs::remove_file(self.paths.unsent_file()) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(io(&self.paths.unsent_file(), error))
            }
            _ => Ok(()),
        }
    }

    /// Writes `files` into a new private directory, which is removed with
    /// the returned value. What a killed program left is removed first.
    pub fn stage(&self, files: &Files) -> Result<Staged> {
        let staging = self.paths.staging_dir();
        // The lock closes the time between the lock file of a new directory
        // and its `flock`: a sweep would take it for one that is left.
        let state_lock = self.lock()?;
        prepare_private_dir(&staging)?;
        sweep(&staging);
        let id = uuid::Uuid::new_v4().simple().to_string();
        let lock_file = staging.join(format!("{id}.lock"));
        let lock = private_files::lock(&lock_file)?;
        drop(state_lock);
        let staged = Staged {
            dir: staging.join(id),
            lock_file,
            _lock: lock,
        };
        write_tree(&staged.dir, files).map_err(|error| io(&staged.dir, error))?;
        Ok(staged)
    }
}

/// The images of the finished versions that this computer has not sent, for
/// each instance that a client knows here. An instance whose version cannot
/// be read is left out: what it needs is not known.
pub fn unsent_images(state_root: &Path) -> BTreeMap<InstanceId, BTreeSet<String>> {
    let Ok(entries) = fs::read_dir(state_root.join(CATALOGUE_STATE_DIR)) else {
        return BTreeMap::new();
    };
    let instances = entries
        .flatten()
        .filter_map(|entry| InstanceId::try_from(entry.file_name().into_string().ok()?).ok());
    let mut images = BTreeMap::new();
    for instance in instances {
        let file = CatalogueStatePaths::new(state_root, &instance).unsent_file();
        match private_files::read_json_or_default::<Option<UnsentImages>>(&file) {
            Ok(unsent) => {
                let records = unsent
                    .iter()
                    .flat_map(|it| it.request.content.images.values());
                let names = records
                    .filter_map(|record| record.image.as_str().map(str::to_owned))
                    .collect();
                images.insert(instance, names);
            }
            Err(error) => {
                tracing::warn!(%instance, "the images of an unsent version are not known: {error}");
            }
        }
    }
    images
}

/// A complete catalogue in a directory of its own.
pub(crate) struct Staged {
    pub dir: PathBuf,
    lock_file: PathBuf,
    _lock: PrivateFileLock,
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
        let _ = fs::remove_file(&self.lock_file);
    }
}

/// Removes every staged directory that no program holds.
fn sweep(staging: &Path) {
    let Ok(entries) = fs::read_dir(staging) else {
        return;
    };
    for entry in entries.flatten() {
        let lock_file = entry.path();
        if lock_file.extension().is_none_or(|end| end != "lock") {
            continue;
        }
        if let Ok(Some(_lock)) = private_files::try_lock(&lock_file) {
            let _ = fs::remove_dir_all(lock_file.with_extension(""));
            let _ = fs::remove_file(&lock_file);
        }
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value).map_err(|source| PrivateFileError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    private_files::write(path, &bytes)
}

fn io(path: &Path, source: std::io::Error) -> PrivateFileError {
    PrivateFileError::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;
    use crate::files::FileEntry;

    /// A state file that a client of the previous version wrote reads with
    /// the owner's runtimes and is written back with the same keys.
    #[test]
    fn a_state_file_of_the_previous_version_loads_and_writes_the_same_keys() {
        let upstream = serde_json::json!({
            "definition_hash": "h",
            "compared_with": null,
            "changes": ["tool 1 -> 2"],
            "unread": [],
        });
        let written = serde_json::json!({
            "upstream": { "runner": upstream },
            "skipped": { "automation": "k" },
        });

        let state: InstanceState = serde_json::from_value(written).unwrap();

        let runner = RuntimeKey::owner(narsor_protocol::controller::RuntimeKind::Runner);
        assert_eq!(state.upstream[&runner].changes, ["tool 1 -> 2"]);
        let again = serde_json::to_value(&state).unwrap();
        assert_eq!(again["upstream"]["runner"], upstream);
        assert_eq!(again["skipped"], serde_json::json!({ "automation": "k" }));
    }

    /// A state file with only the last whole check gives each source its time
    /// and only the problems that name it.
    #[test]
    fn a_state_file_with_one_last_check_gives_each_source_its_own_problems() {
        let written = serde_json::json!({
            "last_check": {
                "at": "2026-12-18T08:00:00Z",
                "problems": [
                    "the catalog set 'set-a': the fetch failed",
                    "the catalog set 'set-ab' was not fetched: its registration waits",
                    "no new versions could be read: no engine",
                ],
            },
        });

        let state: InstanceState = serde_json::from_value(written).unwrap();

        let set_a = state.source_check(Some("set-a")).unwrap();
        assert_eq!(set_a.at.to_rfc3339(), "2026-12-18T08:00:00+00:00");
        assert_eq!(
            set_a.problems,
            ["the catalog set 'set-a': the fetch failed"]
        );
        let own = state.source_check(None).unwrap();
        assert_eq!(own.problems, ["no new versions could be read: no engine"]);
    }

    /// A set that was registered after the last whole check has no time of a
    /// check that never looked at it.
    #[test]
    fn a_source_without_a_record_next_to_others_was_never_checked() {
        let at = "2026-12-18T08:00:00Z";
        let written = serde_json::json!({
            "last_check": { "at": at, "problems": [] },
            "checks": { "own": { "at": at, "problems": [] } },
        });

        let state: InstanceState = serde_json::from_value(written).unwrap();

        assert!(state.source_check(None).is_some());
        assert!(state.source_check(Some("set-b")).is_none());
    }

    #[test]
    fn a_second_client_is_kept_out_and_what_a_killed_one_staged_is_removed() {
        let root = std::env::temp_dir().join(format!("narsor-cc-{}", uuid::Uuid::new_v4()));
        let store = StateStore::new(&root, &InstanceId::generate());
        let job = store.try_job_lock().unwrap().expect("free");
        assert!(store.try_job_lock().unwrap().is_none());
        drop(job);
        assert!(store.try_job_lock().unwrap().is_some());

        let files = Files::from([(
            "workflows/a.yaml".to_string(),
            FileEntry::new(b"x".to_vec(), false),
        )]);
        let kept = store.stage(&files).unwrap();
        let abandoned = store.paths.staging_dir().join("old");
        fs::create_dir(&abandoned).unwrap();
        fs::write(abandoned.with_extension("lock"), "").unwrap();
        let _second = store.stage(&files).unwrap();
        assert!(!abandoned.exists());
        assert!(kept.dir.join("workflows/a.yaml").exists());

        store
            .update(|state| state.address = Some("a".to_string()))
            .unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&store.paths.state_file()), 0o600);
        assert_eq!(mode(store.paths.dir()), 0o700);
        fs::remove_dir_all(root).unwrap();
    }
}
