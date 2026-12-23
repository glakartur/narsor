//! The local state of the task image check (KTD7): one file that the CLI,
//! the TUI, `narsor-web` and the one-shot `narsor-controller local image`
//! share on the user's computer.
//!
//! ```text
//! {state}/narsor-image/      the state of `runtime-runner`
//!                            0700, never a symbolic link
//!     state.json             0600, written atomically under the lock
//!     state.lock             flock, held for a whole check or build
//!     baseline.json          the published record a check compares against
//!     automation/            the state of `runtime-automation`, the same
//!                            files
//! ```
//!
//! A program that checks or builds holds the lock for the whole run, so a
//! second program waits (or, with [`TaskImageStateStore::try_lock`], says a
//! check is in progress) and then reads the fresh result.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use narsor_protocol::controller::{
    ImageUser, PublishedTaskImage, RuntimeKind, TaskImageRecord, TaskImageSecret,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::run_paths::{prepare_private_dir, RunDirError};

/// The state directory's name below the state root.
pub const TASK_IMAGE_STATE_DIR: &str = "narsor-image";

/// The exit code of `narsor-controller local image check` when the catalogue
/// still has the `runtime.yaml` of an older version: no runtime can be
/// checked.
pub const EXIT_OLD_RUNTIME: i32 = 3;

/// The directory of the automations' state, inside [`TASK_IMAGE_STATE_DIR`].
const AUTOMATION_DIR: &str = "automation";

/// The permissions of `state.json`, `state.lock` and `baseline.json`.
const FILE_MODE: u32 = 0o600;

/// Every path of the image state of one runtime, built from the state root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskImageStatePaths {
    /// The runner's directory, around the automations' one.
    outer: PathBuf,
    dir: PathBuf,
}

impl TaskImageStatePaths {
    /// The state directory of the runtime `kind` below the state root
    /// `state_root`.
    pub fn new(state_root: impl AsRef<Path>, kind: RuntimeKind) -> Self {
        let outer = state_root.as_ref().join(TASK_IMAGE_STATE_DIR);
        let dir = match kind {
            RuntimeKind::Runner => outer.clone(),
            RuntimeKind::Automation => outer.join(AUTOMATION_DIR),
        };
        Self { outer, dir }
    }

    /// `{state}/narsor-image`, or `{state}/narsor-image/automation`.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Makes the directory, and the one around it, private.
    fn prepare(&self) -> Result<(), RunDirError> {
        prepare_private_dir(&self.outer)?;
        prepare_private_dir(&self.dir)
    }

    /// `state.json`: the [`TaskImageState`].
    pub fn state_file(&self) -> PathBuf {
        self.dir.join("state.json")
    }

    /// `state.lock`: held for a whole check or build.
    pub fn lock_file(&self) -> PathBuf {
        self.dir.join("state.lock")
    }

    /// `baseline.json`: the published record a frontend hands to the
    /// one-shot controller (KTD8).
    pub fn baseline_file(&self) -> PathBuf {
        self.dir.join("baseline.json")
    }
}

/// What `state.json` holds. Every field has a default, so a missing file
/// reads as the empty state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskImageState {
    /// The last check; `None` before the first one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check: Option<LastCheck>,
    /// The values the user chose to skip ("Skip these versions").
    #[serde(default, skip_serializing_if = "SkippedValues::is_empty")]
    pub skipped: SkippedValues,
    /// `sha256:` hashes of catalog set `version` scripts the user accepted
    /// (KTD11): an automatic check runs only these.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub accepted_set_scripts: BTreeSet<String>,
    /// The secrets that components of catalog sets ask for and the user
    /// accepted, by component: "Check now" showed them. A build gives a
    /// component of a set no other new secret.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub accepted_set_secrets: BTreeMap<String, Vec<TaskImageSecret>>,
    /// Whether the last call of the one-shot controller found neither a
    /// definition file nor a published record: the instance does not use
    /// this runtime, and there is nothing to propose.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not_defined: bool,
    /// A build that is done but not published yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_publication: Option<PendingPublication>,
    /// The registry prefix of the last registry build; later builds reuse
    /// it unless `--push` names another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_prefix: Option<String>,
    /// The task user of the last build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_user: Option<ImageUser>,
}

/// The result of one check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastCheck {
    /// When the check ended.
    pub checked_at: DateTime<Utc>,
    /// The generation of the published record the check compared against;
    /// `None` when nothing was published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_generation: Option<u64>,
    /// What changed, unfiltered: [`TaskImageState::visible_findings`] hides
    /// the skipped ones.
    #[serde(default)]
    pub findings: Vec<Finding>,
    /// Problems that do not stop the check, for the user to read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Whether a build of the checked definition needs no image build: it
    /// reuses the published image, or the definition is a ready image
    /// whose digest is known. Such a build needs neither Docker nor a
    /// registry prefix, so a frontend does not refuse it for them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_no_image_build: bool,
}

/// One thing a check found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Finding {
    /// The `version` script printed another value than the published one.
    ComponentChanged {
        component: String,
        /// The published version; `None` when the record has none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        to: String,
    },
    /// The `version` script failed or ran too long; not a proposal.
    ComponentUnknown { component: String, warning: String },
    /// The script texts of the component differ from the published ones.
    ScriptChanged { component: String },
    /// A catalog set `version` script whose text the user has not accepted
    /// yet; an automatic check did not run it (KTD11).
    ScriptNotAccepted {
        component: String,
        script_hash: String,
    },
    /// The base tag points to another digest than the published one.
    BaseNewDigest {
        reference: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        to: String,
    },
    /// Secrets a component of a catalog set asks for that the user has not
    /// accepted yet ([`TaskImageState::accepted_set_secrets`]): a build
    /// refuses them. Only an automatic check gives it.
    SetSecretsNotAccepted {
        component: String,
        secrets: Vec<TaskImageSecret>,
    },
    /// The base was not checked: Docker is not available.
    BaseSkipped,
    /// The definition differs from the one the published image was built
    /// from.
    DefinitionChanged,
    /// The secrets the component gets differ from the published ones; a
    /// changed delivery is a removed and an added secret.
    SecretsChanged {
        component: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        added: Vec<TaskImageSecret>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removed: Vec<TaskImageSecret>,
    },
    /// Nothing is published yet.
    NotPublished,
    /// A ready image (no components) points to a new digest: "Publish new
    /// version".
    PublishNewVersion {
        reference: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
        to: String,
    },
    /// A finding from a newer Narsor; never shown.
    #[serde(other)]
    Unrecognized,
}

impl Finding {
    /// Whether the finding alone is a reason to build or publish.
    fn proposes(&self) -> bool {
        match self {
            Finding::ComponentChanged { .. }
            | Finding::ScriptChanged { .. }
            | Finding::BaseNewDigest { .. }
            | Finding::DefinitionChanged
            | Finding::SecretsChanged { .. }
            | Finding::NotPublished
            | Finding::PublishNewVersion { .. } => true,
            Finding::ComponentUnknown { .. }
            | Finding::ScriptNotAccepted { .. }
            | Finding::SetSecretsNotAccepted { .. }
            | Finding::BaseSkipped
            | Finding::Unrecognized => false,
        }
    }

    /// The value "Skip these versions" records for the finding: the
    /// component (`None`: the base) and its new value; `None` for a
    /// finding that cannot be skipped.
    fn skip_value(&self) -> Option<(Option<&str>, &str)> {
        match self {
            Finding::ComponentChanged { component, to, .. } => Some((Some(component), to)),
            Finding::BaseNewDigest { to, .. } | Finding::PublishNewVersion { to, .. } => {
                Some((None, to))
            }
            _ => None,
        }
    }

    /// Whether "Skip these versions" can hide the finding.
    pub fn skippable(&self) -> bool {
        self.skip_value().is_some()
    }
}

/// The skipped values: a finding is hidden while it names exactly the
/// skipped value of its component or base, after trimming. Versions are
/// compared as text, so any other value (a lower one too) shows again.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedValues {
    /// Skipped versions by component name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub components: BTreeMap<String, String>,
    /// The skipped base digest (of a ready image, too).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

impl SkippedValues {
    fn is_empty(&self) -> bool {
        self.components.is_empty() && self.base.is_none()
    }

    /// Whether `finding` names a skipped value.
    pub fn hides(&self, finding: &Finding) -> bool {
        let Some((component, found)) = finding.skip_value() else {
            return false;
        };
        let skipped = match component {
            Some(component) => self.components.get(component),
            None => self.base.as_ref(),
        };
        skipped.is_some_and(|skipped| skipped.trim() == found.trim())
    }
}

/// A build waiting for publication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingPublication {
    /// When the build ended.
    pub built_at: DateTime<Utc>,
    /// The generation of the record the build was based on; sent as
    /// `expected_generation` (KTD10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_generation: Option<u64>,
    /// The record to publish.
    pub record: TaskImageRecord,
}

/// Why a proposed build would be refused now
/// ([`TaskImageState::build_blocker`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildBlocker {
    /// A catalog set asks for secrets the user has not accepted; "Check
    /// now" shows and accepts them.
    SetSecretsNotAccepted,
    /// The build needs Docker, which is not available.
    DockerUnavailable,
}

impl TaskImageState {
    /// The findings of the last check that are not skipped.
    pub fn visible_findings(&self) -> Vec<&Finding> {
        self.last_check
            .iter()
            .flat_map(|check| &check.findings)
            .filter(|finding| !matches!(finding, Finding::Unrecognized))
            .filter(|finding| !self.skipped.hides(finding))
            .collect()
    }

    /// Whether the last check proposes a build or a publication: a visible
    /// finding that is more than a warning ("unknown" versions, a set
    /// script to accept, a skipped base check).
    pub fn needs_proposal(&self) -> bool {
        self.visible_findings().into_iter().any(Finding::proposes)
    }

    /// What a frontend shows in place of **Build**, `None` when a build can
    /// run. The one rule of every frontend. Without Docker a build still
    /// runs when it needs no image build ([`Self::needs_no_image_build`]).
    pub fn build_blocker(&self) -> Option<BuildBlocker> {
        let secrets_wait = self
            .last_check
            .iter()
            .flat_map(|check| &check.findings)
            .any(|finding| matches!(finding, Finding::SetSecretsNotAccepted { .. }));
        if secrets_wait {
            Some(BuildBlocker::SetSecretsNotAccepted)
        } else if self.docker_unavailable() && !self.needs_no_image_build() {
            Some(BuildBlocker::DockerUnavailable)
        } else {
            None
        }
    }

    /// Whether the last check found Docker unavailable.
    pub fn docker_unavailable(&self) -> bool {
        self.last_check
            .iter()
            .flat_map(|check| &check.findings)
            .any(|finding| matches!(finding, Finding::BaseSkipped))
    }

    /// Whether the last check says that a build needs neither Docker nor a
    /// registry prefix ([`LastCheck::needs_no_image_build`]).
    pub fn needs_no_image_build(&self) -> bool {
        self.last_check
            .as_ref()
            .is_some_and(|check| check.needs_no_image_build)
    }

    /// Whether "Skip these versions" has something to hide.
    pub fn can_skip(&self) -> bool {
        self.visible_findings().into_iter().any(Finding::skippable)
    }

    /// Whether the proposal only publishes a record and builds no image
    /// ("Publish new version" in place of **Build**): a new digest of a
    /// ready image, or a change that keeps the published image.
    pub fn publishes_only(&self) -> bool {
        self.needs_proposal()
            && (self.needs_no_image_build()
                || self
                    .visible_findings()
                    .into_iter()
                    .any(|finding| matches!(finding, Finding::PublishNewVersion { .. })))
    }

    /// "Skip these versions": records the value of every visible
    /// component and base finding as skipped.
    pub fn skip_visible_findings(&mut self) {
        let values: Vec<(Option<String>, String)> = self
            .visible_findings()
            .into_iter()
            .filter_map(Finding::skip_value)
            .map(|(component, to)| (component.map(str::to_string), to.trim().to_string()))
            .collect();
        for (component, to) in values {
            match component {
                Some(component) => {
                    self.skipped.components.insert(component, to);
                }
                None => self.skipped.base = Some(to),
            }
        }
    }
}

/// Whether an automatic check is due at `now`: never with the interval
/// `None` (off), always before the first check, and once `interval` has
/// passed since `last_check`. A last check in the future (the clock went
/// back) is due too, so a wrong clock cannot stop the checks.
pub fn is_due(
    now: DateTime<Utc>,
    last_check: Option<DateTime<Utc>>,
    interval: Option<Duration>,
) -> bool {
    let Some(interval) = interval else {
        return false;
    };
    let Some(last_check) = last_check else {
        return true;
    };
    match (now - last_check).to_std() {
        Ok(elapsed) => elapsed >= interval,
        Err(_) => true,
    }
}

/// Why the task image state cannot be read or written.
#[derive(Debug, thiserror::Error)]
pub enum TaskImageStateError {
    /// The state directory is unusable (a symbolic link, another owner…).
    #[error(transparent)]
    Dir(#[from] RunDirError),
    /// A file of the state is a symbolic link.
    #[error(
        "refusing '{0}': it is a symbolic link; remove it so narsor can write the file itself"
    )]
    Symlink(PathBuf),
    /// A file could not be read, written or locked.
    #[error("cannot use '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// `state.json` is not a state this Narsor reads.
    #[error("cannot read '{path}': {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// The exclusive lock of the state, held until dropped. Writing the state
/// needs it.
#[derive(Debug)]
pub struct TaskImageStateLock {
    file: File,
}

impl Drop for TaskImageStateLock {
    fn drop(&mut self) {
        // SAFETY: the descriptor is owned by `self.file`. Closing it would
        // release the lock anyway; unlocking first makes it prompt.
        let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// Reads, locks and writes the task image state.
#[derive(Debug, Clone)]
pub struct TaskImageStateStore {
    paths: TaskImageStatePaths,
}

impl TaskImageStateStore {
    /// The state of the runtime `kind` below the state root `state_root`.
    pub fn new(state_root: impl AsRef<Path>, kind: RuntimeKind) -> Self {
        Self {
            paths: TaskImageStatePaths::new(state_root, kind),
        }
    }

    /// The paths of the state.
    pub fn paths(&self) -> &TaskImageStatePaths {
        &self.paths
    }

    /// The state; the empty state when no file exists yet. Needs no lock:
    /// writes replace the file atomically.
    pub fn read(&self) -> Result<TaskImageState, TaskImageStateError> {
        self.read_or_default(&self.paths.state_file())
    }

    /// Takes the lock, waiting while another program holds it.
    pub fn lock(&self) -> Result<TaskImageStateLock, TaskImageStateError> {
        self.acquire(libc::LOCK_EX)
            .map(|lock| lock.expect("a blocking flock returns only when it holds the lock"))
    }

    /// Takes the lock when it is free; `None` while another program holds
    /// it (a check or a build is in progress).
    pub fn try_lock(&self) -> Result<Option<TaskImageStateLock>, TaskImageStateError> {
        self.acquire(libc::LOCK_EX | libc::LOCK_NB)
    }

    /// Replaces the state atomically, `0600` from the first byte.
    pub fn write(
        &self,
        _lock: &TaskImageStateLock,
        state: &TaskImageState,
    ) -> Result<(), TaskImageStateError> {
        let bytes = serde_json::to_vec_pretty(state).expect("the state always serializes");
        self.write_file(&self.paths.state_file(), &bytes)
    }

    /// Replaces `baseline.json` with the published record a check compares
    /// against (KTD8); `None` is "nothing is published". Needs no lock: the
    /// frontend writes it before it starts the one-shot controller, which
    /// takes the lock itself.
    pub fn write_baseline(
        &self,
        baseline: Option<&PublishedTaskImage>,
    ) -> Result<(), TaskImageStateError> {
        let bytes = serde_json::to_vec_pretty(&baseline).expect("a published record serializes");
        let path = self.paths.baseline_file();
        if read_bytes(&path).is_ok_and(|written| written == bytes) {
            return Ok(());
        }
        self.write_file(&path, &bytes)
    }

    /// The published record in `baseline.json`; `None` when the file says
    /// nothing is published or does not exist.
    pub fn read_baseline(&self) -> Result<Option<PublishedTaskImage>, TaskImageStateError> {
        self.read_or_default(&self.paths.baseline_file())
    }

    /// The JSON file `path` of the state; the default when the directory
    /// or the file does not exist.
    fn read_or_default<T: DeserializeOwned + Default>(
        &self,
        path: &Path,
    ) -> Result<T, TaskImageStateError> {
        if !self.paths.dir.exists() {
            return Ok(T::default());
        }
        self.paths.prepare()?;
        match read_json(path) {
            Err(TaskImageStateError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                Ok(T::default())
            }
            other => other,
        }
    }

    /// Takes the lock, reads the state, applies `change`, writes it back
    /// and returns it.
    pub fn update(
        &self,
        change: impl FnOnce(&mut TaskImageState),
    ) -> Result<TaskImageState, TaskImageStateError> {
        let lock = self.lock()?;
        let mut state = self.read()?;
        change(&mut state);
        self.write(&lock, &state)?;
        Ok(state)
    }

    fn acquire(&self, operation: i32) -> Result<Option<TaskImageStateLock>, TaskImageStateError> {
        self.paths.prepare()?;
        let path = self.paths.lock_file();
        let file = open_no_follow(
            &path,
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(FILE_MODE),
        )?;
        loop {
            // SAFETY: `file` owns a valid descriptor for the call.
            if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
                return Ok(Some(TaskImageStateLock { file }));
            }
            let source = std::io::Error::last_os_error();
            match source.kind() {
                std::io::ErrorKind::Interrupted => continue,
                std::io::ErrorKind::WouldBlock => return Ok(None),
                _ => return Err(io(&path, source)),
            }
        }
    }

    fn write_file(&self, path: &Path, bytes: &[u8]) -> Result<(), TaskImageStateError> {
        self.paths.prepare()?;
        if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Err(TaskImageStateError::Symlink(path.to_path_buf()));
        }
        let temp = temp_path_for(path);
        let written = open_no_follow(
            &temp,
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(FILE_MODE),
        )
        .and_then(|mut file| {
            file.write_all(bytes)
                .and_then(|()| file.sync_all())
                .map_err(|source| io(&temp, source))
        })
        .and_then(|()| fs::rename(&temp, path).map_err(|source| io(path, source)));
        if written.is_err() {
            let _ = fs::remove_file(&temp);
        }
        written?;
        if let Ok(dir) = File::open(&self.paths.dir) {
            let _ = dir.sync_all();
        }
        Ok(())
    }
}

/// The published record in the baseline file `path` (the JSON of an
/// `Option<PublishedTaskImage>`, as [`TaskImageStateStore::write_baseline`]
/// writes it). A missing file is an error here; a symbolic link is refused.
pub fn read_baseline_file(path: &Path) -> Result<Option<PublishedTaskImage>, TaskImageStateError> {
    read_json(path)
}

/// The JSON in `path`; a symbolic link is refused.
fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, TaskImageStateError> {
    serde_json::from_slice(&read_bytes(path)?).map_err(|source| TaskImageStateError::Parse {
        path: path.to_path_buf(),
        source,
    })
}

/// The bytes of `path`; a symbolic link is refused.
fn read_bytes(path: &Path) -> Result<Vec<u8>, TaskImageStateError> {
    let mut bytes = Vec::new();
    open_no_follow(path, OpenOptions::new().read(true))?
        .read_to_end(&mut bytes)
        .map_err(|source| io(path, source))?;
    Ok(bytes)
}

/// Opens `path` without following a symbolic link at its last component.
fn open_no_follow(path: &Path, options: &mut OpenOptions) -> Result<File, TaskImageStateError> {
    options
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|source| {
            if source.raw_os_error() == Some(libc::ELOOP) {
                TaskImageStateError::Symlink(path.to_path_buf())
            } else {
                io(path, source)
            }
        })
}

fn io(path: &Path, source: std::io::Error) -> TaskImageStateError {
    TaskImageStateError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// A temporary file next to `path`, unique per process and write.
fn temp_path_for(path: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "narsor-task-image-state-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp root");
            Self(path)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn time(text: &str) -> DateTime<Utc> {
        text.parse().expect("an RFC 3339 time")
    }

    fn changed(component: &str, to: &str) -> Finding {
        Finding::ComponentChanged {
            component: component.into(),
            from: Some("1.52.0".into()),
            to: to.into(),
        }
    }

    fn checked(findings: Vec<Finding>) -> TaskImageState {
        TaskImageState {
            last_check: Some(LastCheck {
                checked_at: time("2026-12-19T08:00:00Z"),
                baseline_generation: Some(4),
                findings,
                warnings: Vec::new(),
                needs_no_image_build: false,
            }),
            ..TaskImageState::default()
        }
    }

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_state_round_trips_in_private_files() {
        let root = TempRoot::new("round-trip");
        let store = TaskImageStateStore::new(&root.0, RuntimeKind::Runner);
        assert_eq!(store.read().unwrap(), TaskImageState::default());

        let mut state = checked(vec![
            changed("glab", "1.53.0"),
            Finding::ComponentUnknown {
                component: "claude-code".into(),
                warning: "the version script exited with status 1".into(),
            },
            Finding::BaseSkipped,
        ]);
        state.skipped.components.insert("gh".into(), "2.0.0".into());
        state.accepted_set_scripts.insert("sha256:ab".into());
        state.registry_prefix = Some("registry.example/team".into());
        state.build_user = Some(ImageUser {
            uid: 1000,
            gid: 1000,
        });

        let lock = store.lock().unwrap();
        store.write(&lock, &state).unwrap();

        assert_eq!(store.read().unwrap(), state);
        assert_eq!(mode_of(store.paths().dir()), 0o700);
        assert_eq!(mode_of(&store.paths().state_file()), 0o600);
        assert!(
            store.try_lock().unwrap().is_none(),
            "a second program sees the check in progress"
        );
        drop(lock);
        assert!(store.try_lock().unwrap().is_some());
    }

    #[test]
    fn each_runtime_has_its_own_state_and_lock() {
        let root = TempRoot::new("kinds");
        let runner = TaskImageStateStore::new(&root.0, RuntimeKind::Runner);
        let automation = TaskImageStateStore::new(&root.0, RuntimeKind::Automation);

        let running_check = automation.lock().unwrap();
        automation
            .write(&running_check, &checked(vec![Finding::NotPublished]))
            .unwrap();

        assert!(runner.try_lock().unwrap().is_some());
        assert_eq!(runner.read().unwrap(), TaskImageState::default());
        assert_eq!(mode_of(runner.paths().dir()), 0o700);
        assert_eq!(mode_of(automation.paths().dir()), 0o700);
    }

    #[test]
    fn the_baseline_reads_back_as_written_and_a_missing_one_is_no_record() {
        let root = TempRoot::new("baseline");
        let store = TaskImageStateStore::new(&root.0, RuntimeKind::Runner);
        assert_eq!(store.read_baseline().unwrap(), None);

        let digest = format!("sha256:{}", "0a".repeat(32));
        let published: PublishedTaskImage = serde_json::from_value(serde_json::json!({
            "generation": 3,
            "published_at": "2026-12-19T08:00:00Z",
            "record": {
                "version": 1,
                "image": { "kind": "local", "id": digest, "daemon_id": "D" },
                "user": "1000:1000",
                "base": { "reference": "debian:trixie-slim" },
                "definition_hash": "ab".repeat(32),
            },
        }))
        .expect("a published record");
        store.write_baseline(Some(&published)).unwrap();
        assert_eq!(store.read_baseline().unwrap(), Some(published));
        assert_eq!(mode_of(&store.paths().baseline_file()), 0o600);

        store.write_baseline(None).unwrap();
        assert_eq!(store.read_baseline().unwrap(), None);
    }

    #[test]
    fn an_automatic_check_is_due_once_per_interval() {
        let last = time("2026-12-18T08:00:00Z");
        let day = Some(Duration::from_secs(24 * 3600));
        for (now, last, interval, due) in [
            ("2026-12-19T08:00:01Z", Some(last), day, true),
            ("2026-12-18T10:00:00Z", Some(last), day, false),
            ("2026-12-18T10:00:00Z", None, day, true),
            ("2027-12-19T08:00:00Z", Some(last), None, false),
            ("2026-12-17T08:00:00Z", Some(last), day, true),
        ] {
            assert_eq!(
                is_due(time(now), last, interval),
                due,
                "{now} {last:?} {interval:?}"
            );
        }
    }

    #[test]
    fn a_skip_hides_exactly_the_skipped_value() {
        let mut state = checked(Vec::new());
        state
            .skipped
            .components
            .insert("glab".into(), "1.53.0".into());
        for (found, hidden) in [
            ("1.53.0", true),
            (" 1.53.0\n", true),
            ("1.54.0", false),
            ("1.52.0", false),
        ] {
            state.last_check.as_mut().unwrap().findings = vec![changed("glab", found)];
            assert_eq!(state.visible_findings().is_empty(), hidden, "{found:?}");
            assert_eq!(state.needs_proposal(), !hidden, "{found:?}");
        }
    }

    #[test]
    fn only_actionable_findings_need_a_proposal() {
        let unknown = Finding::ComponentUnknown {
            component: "claude-code".into(),
            warning: "timed out".into(),
        };
        let not_accepted = Finding::ScriptNotAccepted {
            component: "team-glab".into(),
            script_hash: "sha256:ab".into(),
        };
        for (findings, proposes) in [
            (
                vec![unknown.clone(), not_accepted, Finding::BaseSkipped],
                false,
            ),
            (vec![unknown, Finding::NotPublished], true),
            (
                vec![Finding::SecretsChanged {
                    component: "jira-api".into(),
                    added: Vec::new(),
                    removed: Vec::new(),
                }],
                true,
            ),
            (vec![Finding::Unrecognized], false),
        ] {
            assert_eq!(
                checked(findings.clone()).needs_proposal(),
                proposes,
                "{findings:?}"
            );
        }

        let mut skipped = checked(vec![
            changed("glab", "1.53.0"),
            Finding::PublishNewVersion {
                reference: "ghcr.io/acme/ready:1".into(),
                from: None,
                to: "sha256:new".into(),
            },
        ]);
        assert!(skipped.can_skip() && skipped.publishes_only());
        skipped.skip_visible_findings();
        assert!(!skipped.needs_proposal(), "{:?}", skipped.skipped);
        assert!(!skipped.can_skip() && !skipped.publishes_only());
    }

    #[test]
    fn a_symlinked_state_dir_or_file_is_refused() {
        let root = TempRoot::new("symlink");
        let elsewhere = root.0.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();

        let linked_dir = root.0.join("linked-dir");
        fs::create_dir(&linked_dir).unwrap();
        std::os::unix::fs::symlink(&elsewhere, linked_dir.join(TASK_IMAGE_STATE_DIR)).unwrap();
        let error = TaskImageStateStore::new(&linked_dir, RuntimeKind::Runner)
            .lock()
            .unwrap_err();
        assert!(error.to_string().contains("symbolic link"), "{error}");

        let linked_file = root.0.join("linked-file");
        let store = TaskImageStateStore::new(&linked_file, RuntimeKind::Runner);
        let lock = store.lock().unwrap();
        std::os::unix::fs::symlink(elsewhere.join("x"), store.paths().state_file()).unwrap();
        for error in [
            store.read().unwrap_err(),
            store.write(&lock, &TaskImageState::default()).unwrap_err(),
        ] {
            assert!(matches!(error, TaskImageStateError::Symlink(_)), "{error}");
        }
        assert!(!elsewhere.join("x").exists());
    }
}
