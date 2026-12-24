//! The task images of the container work mode (KTD12): the local
//! controller builds none. A task runs the published task image its
//! environment pins; a task pinned to the sealed definition of an older
//! version (KTD5) runs the image an older controller built for it.
//!
//! [`TaskImages`] answers which image a container starts from:
//! - [`TaskImages::prepare`] with a pinned published image: a local image
//!   id (`sha256:…`) that must be in this daemon, or a registry reference
//!   (`repository@sha256:…`) pulled in a background job when it is not
//!   here yet, so a reconcile step never waits for a pull. A pull that the
//!   registry refuses runs again with a growing delay for a window of
//!   about 15 minutes ([`PullSchedule`]); only then do the waiting tasks
//!   get the failure. A new launch clears a failure and pulls again;
//! - [`TaskImages::sealed_image`] with the definition hash of a sealed
//!   definition: the image its cache entry
//!   (`<controller state>/images/<hash>.json`) names, else the newest image
//!   labelled with [`DEFINITION_LABEL`] for that hash.
//!
//! [`TaskImages::collect_garbage`] removes the images of the instance
//! ([`INSTANCE_LABEL`], set by the approval of a catalogue) and those this
//! controller's label marks ([`CONTROLLER_LABEL`], see [`controller_id`]; the
//! one-shot `local image build` sets it) that no root keeps:
//! - the images of the versions the server keeps and of a finished version
//!   that a client of this computer has not sent ([`KeptImages`]). The
//!   controller does not collect when it does not know one of the two;
//! - the images per-task and live workload records name;
//! - the published images of the image states of this computer, one state
//!   for each runtime (the baseline of the last check and a build waiting
//!   for publication);
//! - the image the cache entry of a definition names while the definition
//!   is in use (an image the records name was built from it), and every
//!   image of a definition a task asked for within the keep time (KTD5);
//! - every image built within the keep time.
//!
//! Images of other controllers and instances on the same daemon are never
//! touched, and
//! nothing is collected while a pull runs.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use narsor_model::domain::TaskImage;
use narsor_protocol::controller::{KeptImages, RuntimeKind};
use narsor_shared::task_image_state::TaskImageStateStore;
use serde::Deserialize;

use narsor_docker::task_image::{create_private_dir, sha256_hex, INSTANCE_LABEL};
pub use narsor_docker::task_image::{BUILT_AT_LABEL, DEFINITION_LABEL, MANAGED_LABEL};

use super::docker::{DockerError, DockerTransport};
use crate::local::paths::ControllerStatePaths;

/// The label of the controller that built the image: its `controller-id`
/// ([`controller_id`]).
pub const CONTROLLER_LABEL: &str = "io.narsor.controller";

/// How long after a pull failed because the daemon did not answer it runs
/// again.
pub const RETRY_DELAY: Duration = Duration::from_secs(60);

/// When a failed pull runs again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PullSchedule {
    /// The delay after the daemon did not answer; such retries have no
    /// limit.
    pub daemon_delay: Duration,
    /// The delay after the first failure of any other kind (registry,
    /// auth, unknown manifest); it doubles after each failure.
    pub first_delay: Duration,
    /// The longest delay between two registry attempts.
    pub max_delay: Duration,
    /// How long after the first registry failure a pull may run again;
    /// the failure of the last attempt in it reaches the waiting tasks.
    pub window: Duration,
}

impl Default for PullSchedule {
    fn default() -> Self {
        Self {
            daemon_delay: RETRY_DELAY,
            first_delay: Duration::from_secs(15),
            max_delay: Duration::from_secs(2 * 60),
            window: Duration::from_secs(15 * 60),
        }
    }
}

/// Who asks [`TaskImages::prepare`] for an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageRequest {
    /// A new launch (start, resume, new task): a remembered failure, or a
    /// retry window that ran out unobserved, gives way to a new pull with
    /// a new window.
    Launch,
    /// A workload that already waits for the image: it gets a failure.
    Waiting,
}

/// How long an image nothing else keeps stays: after its build, or after
/// its definition was last asked for.
pub const KEEP_TIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The suffix of the file whose modification time is the last request of a
/// definition.
const REQUESTED_SUFFIX: &str = ".requested";

/// The sha256 (hex) of the sealed definition: the key of its cache entry
/// and its images, and the `definition_hash` of a published record.
pub use narsor_docker::task_image::definition_hash;

/// What [`TaskImages::prepare`] says about an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageState {
    /// A pull runs, or runs again soon; ask again later.
    Pending,
    /// The image is in the daemon: its id (`sha256:…`).
    Ready(String),
    /// The image cannot be had: why.
    Failed(String),
}

/// The task images of one controller.
#[derive(Debug, Clone)]
pub struct TaskImages {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    docker: Arc<dyn DockerTransport>,
    /// `<controller dir>/images`.
    dir: PathBuf,
    /// The value of [`CONTROLLER_LABEL`] on the images this controller's
    /// one-shot builds made.
    controller_id: String,
    /// The image states of this computer, whose published images stay: one
    /// for each runtime.
    states: Vec<TaskImageStateStore>,
    /// When a failed pull runs again.
    schedule: PullSchedule,
    /// What this process knows about each pull, by reference. Never held
    /// across a Docker call.
    pulls: Mutex<HashMap<String, Pull>>,
}

#[derive(Debug, Clone)]
enum Pull {
    /// A pull runs (its thread holds the retry window it runs in).
    Running,
    /// The pull runs again at `retry_at`: after the daemon did not answer
    /// (`daemon`), or after the registry refused it within `window`.
    Retrying {
        retry_at: SystemTime,
        daemon: bool,
        window: Option<Window>,
    },
    /// The last attempt of a retry window failed: why.
    Failed(String),
}

/// The retry window of a pull the registry refused.
#[derive(Debug, Clone, Copy)]
struct Window {
    first_failure: SystemTime,
    /// The delay before the next attempt after a failure.
    delay: Duration,
}

impl Window {
    /// Whether the window ran out at `now`.
    fn over(&self, now: SystemTime, schedule: &PullSchedule) -> bool {
        now >= self.first_failure + schedule.window
    }
}

/// The cache entry an older controller wrote for one definition hash; only
/// its image is read now.
#[derive(Debug, Clone, Default, Deserialize)]
struct CacheEntry {
    /// The latest image of the definition.
    #[serde(default)]
    image_id: Option<String>,
}

impl TaskImages {
    /// The images of the controller whose state is `paths`; `state_root`
    /// holds the image states of this computer (`None`: none is read).
    pub fn new(
        docker: Arc<dyn DockerTransport>,
        paths: &ControllerStatePaths,
        state_root: Option<&Path>,
    ) -> Self {
        Self::with_schedule(docker, paths, state_root, PullSchedule::default())
    }

    /// [`Self::new`] whose failed pulls run again on `schedule`.
    pub fn with_schedule(
        docker: Arc<dyn DockerTransport>,
        paths: &ControllerStatePaths,
        state_root: Option<&Path>,
        schedule: PullSchedule,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                docker,
                dir: paths.images_dir(),
                controller_id: controller_id(paths),
                states: state_root
                    .iter()
                    .flat_map(|root| {
                        RuntimeKind::ALL.map(|kind| TaskImageStateStore::new(root, kind))
                    })
                    .collect(),
                schedule,
                pulls: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// The pinned published image `reference` of `runtime`: ready when it is in the
    /// daemon; a local image id that is not is a failure that names the
    /// fix; a registry image is pulled in a background job, and a failed
    /// pull runs again within its retry window. Returns at once.
    pub fn prepare(
        &self,
        runtime: RuntimeKind,
        reference: &str,
        request: ImageRequest,
    ) -> ImageState {
        let inner = &self.inner;
        let now = SystemTime::now();
        {
            let mut pulls = inner.lock_pulls();
            // A running pull, or one that waits for the daemon, needs no
            // Docker call. A registry retry or a failure does: the image may
            // have come in by other means.
            match pulls.get(reference) {
                Some(Pull::Running) => return ImageState::Pending,
                Some(Pull::Retrying {
                    retry_at,
                    daemon: true,
                    ..
                }) if now < *retry_at => return ImageState::Pending,
                Some(Pull::Failed(_)) if request == ImageRequest::Launch => {
                    pulls.remove(reference);
                }
                Some(Pull::Retrying {
                    window: Some(window),
                    ..
                }) if request == ImageRequest::Launch && window.over(now, &inner.schedule) => {
                    pulls.remove(reference);
                }
                _ => {}
            }
        }
        match inner.docker.inspect_image(reference) {
            Ok(Some(info)) => {
                inner.lock_pulls().remove(reference);
                return ImageState::Ready(info.id);
            }
            Ok(None) => {}
            Err(DockerError::Unreachable(_)) => return ImageState::Pending,
            Err(error) => return ImageState::Failed(error.to_string()),
        }
        if !reference.contains('@') {
            let (image, next) = match runtime {
                RuntimeKind::Runner => (
                    "task image",
                    "build and publish the task image again (`narsor-cli image build --runtime \
                     runner`), then run `narsor-cli task refresh-env`",
                ),
                RuntimeKind::Automation => (
                    "image of runtime-automation",
                    "build and publish it again (`narsor-cli image build --runtime automation`)",
                ),
            };
            return ImageState::Failed(format!(
                "the published {image} {reference} is a local image that is not in this \
                 controller's Docker daemon (it was removed, or built on another computer): {next}"
            ));
        }
        let mut pulls = inner.lock_pulls();
        let window = match pulls.get(reference) {
            // Another call started the pull while this one inspected.
            Some(Pull::Running) => return ImageState::Pending,
            Some(Pull::Failed(message)) => return ImageState::Failed(message.clone()),
            Some(Pull::Retrying {
                retry_at, window, ..
            }) => {
                if SystemTime::now() < *retry_at {
                    return ImageState::Pending;
                }
                *window
            }
            None => None,
        };
        pulls.insert(reference.to_string(), Pull::Running);
        drop(pulls);
        let inner = Arc::clone(inner);
        let reference = reference.to_string();
        std::thread::Builder::new()
            .name("task-image-pull".into())
            .spawn(move || {
                let outcome = match inner.docker.pull_image(&reference) {
                    Ok(()) => None,
                    Err(error) => Some(inner.after_failure(&reference, window, &error)),
                };
                let mut pulls = inner.lock_pulls();
                match outcome {
                    None => pulls.remove(&reference),
                    Some(state) => pulls.insert(reference, state),
                };
            })
            .expect("a pull thread starts");
        ImageState::Pending
    }

    /// The image an older controller built from the sealed definition
    /// `image` (KTD5): the one its cache entry names, else the newest one
    /// labelled with its hash; `None` when neither is in the daemon.
    /// Records the request, so garbage collection keeps the image.
    pub fn sealed_image(&self, image: &TaskImage) -> Result<Option<String>, DockerError> {
        let inner = &self.inner;
        let hash = definition_hash(image);
        inner.note_request(&hash);
        let matches = |id: &str| -> Result<bool, DockerError> {
            Ok(inner
                .docker
                .inspect_image(id)?
                .is_some_and(|info| info.labels.get(DEFINITION_LABEL) == Some(&hash)))
        };
        if let Some(id) = inner.read_cache(&hash).image_id {
            if matches(&id)? {
                return Ok(Some(id));
            }
        }
        let filters = [
            format!("{MANAGED_LABEL}=true"),
            format!("{DEFINITION_LABEL}={hash}"),
        ];
        let mut newest: Option<(String, String)> = None;
        for id in inner.docker.list_images(&filters)? {
            let built_at = inner
                .docker
                .inspect_image(&id)?
                .and_then(|info| info.labels.get(BUILT_AT_LABEL).cloned())
                .unwrap_or_default();
            if newest.as_ref().is_none_or(|(at, _)| built_at > *at) {
                newest = Some((built_at, id));
            }
        }
        Ok(newest.map(|(_, id)| id))
    }

    /// Whether the image `id` was built from the sealed definition `image`.
    pub fn built_from(&self, id: &str, image: &TaskImage) -> bool {
        let hash = definition_hash(image);
        matches!(
            self.inner.docker.inspect_image(id),
            Ok(Some(info)) if info.labels.get(DEFINITION_LABEL) == Some(&hash)
        )
    }

    /// Removes the images of the instance and of this controller that no root
    /// keeps (see the module doc); `referenced` are the images per-task and
    /// live workload records name, `kept` those of the catalogue. Does
    /// nothing while a pull runs. Returns how many images were removed.
    pub fn collect_garbage(
        &self,
        referenced: &HashSet<String>,
        kept: &KeptImages,
    ) -> Result<usize, DockerError> {
        let inner = &self.inner;
        if inner
            .lock_pulls()
            .values()
            .any(|pull| matches!(pull, Pull::Running))
        {
            return Ok(0);
        }
        let now = SystemTime::now();
        let mut keep = HashSet::new();
        let mut used_definitions = HashSet::new();
        let published = inner.published_images();
        for reference in referenced.iter().chain(&kept.images).chain(&published) {
            if let Some(info) = inner.docker.inspect_image(reference)? {
                used_definitions.extend(info.labels.get(DEFINITION_LABEL).cloned());
                keep.insert(info.id);
            }
            keep.insert(reference.clone());
        }
        // Definitions a task asked for within the keep time (KTD5): every
        // image built from one stays, whichever its lookup finds.
        let requested = inner.recently_requested(now);
        for (hash, entry) in inner.cache_entries() {
            if used_definitions.contains(&hash) || requested.contains(&hash) {
                keep.extend(entry.image_id);
            } else {
                inner.forget(&hash);
            }
        }
        let mut ours = BTreeSet::new();
        for owner in [
            format!("{INSTANCE_LABEL}={}", kept.instance),
            format!("{CONTROLLER_LABEL}={}", inner.controller_id),
        ] {
            let filters = [format!("{MANAGED_LABEL}=true"), owner];
            ours.extend(inner.docker.list_images(&filters)?);
        }
        let mut removed = 0;
        for id in ours {
            if keep.contains(&id) {
                continue;
            }
            let labels = inner
                .docker
                .inspect_image(&id)?
                .map(|info| info.labels)
                .unwrap_or_default();
            let built_recently = labels
                .get(BUILT_AT_LABEL)
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .is_some_and(|at| younger(now, SystemTime::from(at)));
            let definition_requested = labels
                .get(DEFINITION_LABEL)
                .is_some_and(|hash| requested.contains(hash));
            if built_recently || definition_requested {
                continue;
            }
            match inner.docker.remove_image(&id) {
                Ok(()) => removed += 1,
                // An image a container still uses cannot go; try next time.
                Err(error) => tracing::warn!("task image: cannot remove {id}: {error}"),
            }
        }
        Ok(removed)
    }
}

/// Whether `time` lies within [`KEEP_TIME`] before `now`; a time in the
/// future (a clock stepped back) counts as now.
fn younger(now: SystemTime, time: SystemTime) -> bool {
    now.duration_since(time).map_or(true, |age| age < KEEP_TIME)
}

impl Inner {
    fn lock_pulls(&self) -> MutexGuard<'_, HashMap<String, Pull>> {
        self.pulls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What follows a failed pull of `reference` that ran in `window`: a
    /// retry after the daemon delay when the daemon did not answer (the
    /// window stays as it was), a registry retry while the window lasts
    /// (the last one when it ends), else the failure.
    fn after_failure(&self, reference: &str, window: Option<Window>, error: &DockerError) -> Pull {
        let now = SystemTime::now();
        let schedule = &self.schedule;
        if let DockerError::Unreachable(message) = error {
            tracing::warn!("task image {reference}: cannot pull: {message}");
            return Pull::Retrying {
                retry_at: now + schedule.daemon_delay,
                daemon: true,
                window,
            };
        }
        let window = window.unwrap_or(Window {
            first_failure: now,
            delay: schedule.first_delay,
        });
        // The last attempt runs when the window ends, so a refused pull
        // fails no earlier than the window.
        let ends = window.first_failure + schedule.window;
        if now < ends {
            let retry_at = (now + window.delay).min(ends);
            tracing::warn!(
                "task image {reference}: cannot pull, trying again in {}s: {error}",
                retry_at.duration_since(now).unwrap_or_default().as_secs()
            );
            return Pull::Retrying {
                retry_at,
                daemon: false,
                window: Some(Window {
                    first_failure: window.first_failure,
                    delay: (window.delay * 2).min(schedule.max_delay),
                }),
            };
        }
        tracing::warn!("task image {reference}: cannot pull, giving up: {error}");
        Pull::Failed(format!(
            "cannot pull the published task image {reference}: {error}"
        ))
    }

    /// The images of the image states of this computer: for each runtime
    /// the published record its last check compared against and a build
    /// waiting for publication. An unreadable state keeps nothing.
    fn published_images(&self) -> Vec<String> {
        self.states
            .iter()
            .flat_map(|store| {
                let baseline = store.read_baseline().ok().flatten();
                let pending = store
                    .read()
                    .ok()
                    .and_then(|state| state.pending_publication);
                baseline
                    .map(|published| published.record)
                    .into_iter()
                    .chain(pending.map(|pending| pending.record))
            })
            .filter_map(|record| record.image.as_str().map(str::to_owned))
            .collect()
    }

    fn cache_path(&self, hash: &str) -> PathBuf {
        self.dir.join(format!("{hash}.json"))
    }

    fn requested_path(&self, hash: &str) -> PathBuf {
        self.dir.join(format!("{hash}{REQUESTED_SUFFIX}"))
    }

    /// Records that a task asked for the image of `hash` now.
    fn note_request(&self, hash: &str) {
        let written =
            create_private_dir(&self.dir).and_then(|()| fs::write(self.requested_path(hash), b""));
        if let Err(error) = written {
            tracing::warn!(
                "task image {}: cannot record the request: {error}",
                short(hash)
            );
        }
    }

    /// The definition hashes asked for within the keep time before `now`.
    fn recently_requested(&self, now: SystemTime) -> HashSet<String> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return HashSet::new();
        };
        entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let hash = name.strip_suffix(REQUESTED_SUFFIX)?.to_string();
                let modified = entry.metadata().and_then(|m| m.modified()).ok()?;
                younger(now, modified).then_some(hash)
            })
            .collect()
    }

    /// Forgets a definition out of use: its cache entry and request time.
    fn forget(&self, hash: &str) {
        let _ = fs::remove_file(self.cache_path(hash));
        let _ = fs::remove_file(self.requested_path(hash));
    }

    /// The cache entry of `hash`; an unreadable entry counts as none.
    fn read_cache(&self, hash: &str) -> CacheEntry {
        let path = self.cache_path(hash);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!("task image: ignoring {}: {error}", path.display());
                CacheEntry::default()
            }),
            Err(_) => CacheEntry::default(),
        }
    }

    /// Every cache entry, by definition hash.
    fn cache_entries(&self) -> Vec<(String, CacheEntry)> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let hash = name.strip_suffix(".json")?.to_string();
                let cache = self.read_cache(&hash);
                Some((hash, cache))
            })
            .collect()
    }
}

/// The [`CONTROLLER_LABEL`] value of the controller whose state is `paths`
/// (KTD8): its `controller-id` file, written once.
///
/// A missing file is initialised to the first 16 hex digits of the sha256
/// of the canonical path of the controller's state directory — the value
/// the label had when it was computed from the controller's directory at
/// every start, so a controller keeps recognising the images it built for
/// as long as its directory does not move. When the file cannot be
/// written, the computed value is used for this run.
pub fn controller_id(paths: &ControllerStatePaths) -> String {
    let file = paths.controller_id_file();
    if let Ok(text) = fs::read_to_string(&file) {
        let id = text.trim();
        if !id.is_empty() {
            return id.to_string();
        }
    }
    let dir = paths.dir();
    if let Err(error) = create_private_dir(dir) {
        tracing::warn!(dir = %dir.display(), %error, "images: cannot create the controller directory");
    }
    let id = id_of_directory(dir);
    if let Err(error) = write_private_file(&file, format!("{id}\n").as_bytes()) {
        tracing::warn!(file = %file.display(), %error, "images: cannot record the controller id");
    }
    id
}

/// The first 16 hex digits of the sha256 of the canonical path of `dir`.
fn id_of_directory(dir: &Path) -> String {
    let canonical = fs::canonicalize(dir)
        .or_else(|_| std::path::absolute(dir))
        .unwrap_or_else(|_| dir.to_path_buf());
    let digest = sha256_hex(canonical.as_os_str().as_encoded_bytes());
    digest[..16].to_string()
}

/// Writes `bytes` to `path` with mode 0600, through a temporary file.
fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let temporary = path.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

fn short(hash: &str) -> &str {
    &hash[..hash.len().min(12)]
}
