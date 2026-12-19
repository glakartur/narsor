//! The task images of the container work mode (KTD12): the local
//! controller builds none. A task runs the published task image its
//! environment pins; a task pinned to the sealed definition of an older
//! version (KTD5) runs the image an older controller built for it.
//!
//! [`TaskImages`] answers which image a container starts from:
//! - [`TaskImages::prepare`] with a pinned published image: a local image
//!   id (`sha256:…`) that must be in this daemon, or a registry reference
//!   (`repository@sha256:…`) pulled in a background job when it is not
//!   here yet, so a reconcile step never waits for a pull;
//! - [`TaskImages::sealed_image`] with the definition hash of a sealed
//!   definition: the image its cache entry
//!   (`<controller state>/images/<hash>.json`) names, else the newest image
//!   labelled with [`DEFINITION_LABEL`] for that hash.
//!
//! [`TaskImages::collect_garbage`] removes the images this controller's
//! label marks ([`CONTROLLER_LABEL`], see [`controller_id`]; the one-shot
//! `local image build` sets it) that no root keeps:
//! - the images per-task and live workload records name;
//! - the published image of the task image state of this computer (the
//!   baseline of the last check and a build waiting for publication);
//! - the image the cache entry of a definition names while the definition
//!   is in use (an image the records name was built from it), and every
//!   image of a definition a task asked for within the keep time (KTD5);
//! - every image built within the keep time.
//!
//! Images of other controllers on the same daemon are never touched, and
//! nothing is collected while a pull runs.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use narsor_model::domain::TaskImage;
use narsor_protocol::controller::{PublishedTaskImage, TaskImageReference};
use narsor_shared::task_image_state::TaskImageStateStore;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use narsor_docker::task_image::create_private_dir;
pub use narsor_docker::task_image::{BUILT_AT_LABEL, DEFINITION_LABEL, MANAGED_LABEL};

use super::docker::{DockerError, DockerTransport};
use crate::local::paths::ControllerStatePaths;

/// The label of the controller that built the image: its `controller-id`
/// ([`controller_id`]).
pub const CONTROLLER_LABEL: &str = "io.narsor.controller";

/// How long after a pull failed because the daemon did not answer it runs
/// again.
pub const RETRY_DELAY: Duration = Duration::from_secs(60);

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
    /// The task image state of this computer, whose published image stays.
    state: Option<TaskImageStateStore>,
    /// What this process knows about each pull, by reference. Never held
    /// across a Docker call.
    pulls: Mutex<HashMap<String, Pull>>,
}

#[derive(Debug, Clone)]
enum Pull {
    Running,
    /// The daemon did not answer: the pull runs again at `retry_at`.
    Retrying {
        retry_at: SystemTime,
    },
    Failed(String),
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
    /// holds the task image state of this computer (`None`: none is read).
    pub fn new(
        docker: Arc<dyn DockerTransport>,
        paths: &ControllerStatePaths,
        state_root: Option<&Path>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                docker,
                dir: paths.images_dir(),
                controller_id: controller_id(paths),
                state: state_root.map(TaskImageStateStore::new),
                pulls: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// The pinned published image `reference`: ready when it is in the
    /// daemon; a local image id that is not is a failure that names the
    /// fix; a registry image is pulled in a background job. Returns at
    /// once.
    pub fn prepare(&self, reference: &str) -> ImageState {
        let inner = &self.inner;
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
            return ImageState::Failed(format!(
                "the published task image {reference} is a local image that is not in this \
                 controller's Docker daemon (it was removed, or built on another computer): \
                 build and publish the task image again (`narsor-cli image build`), then run \
                 `narsor-cli task refresh-env`"
            ));
        }
        let mut pulls = inner.lock_pulls();
        match pulls.get(reference) {
            Some(Pull::Running) => return ImageState::Pending,
            Some(Pull::Failed(message)) => return ImageState::Failed(message.clone()),
            Some(Pull::Retrying { retry_at }) if SystemTime::now() < *retry_at => {
                return ImageState::Pending
            }
            _ => {}
        }
        pulls.insert(reference.to_string(), Pull::Running);
        drop(pulls);
        let inner = Arc::clone(inner);
        let reference = reference.to_string();
        std::thread::Builder::new()
            .name("task-image-pull".into())
            .spawn(move || {
                let outcome = match inner.docker.pull_image(&reference) {
                    Ok(()) => None,
                    Err(DockerError::Unreachable(message)) => {
                        tracing::warn!("task image {reference}: cannot pull: {message}");
                        Some(Pull::Retrying {
                            retry_at: SystemTime::now() + RETRY_DELAY,
                        })
                    }
                    Err(error) => Some(Pull::Failed(format!(
                        "cannot pull the published task image {reference}: {error}"
                    ))),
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

    /// Removes the images this controller's label marks that no root keeps
    /// (see the module doc); `referenced` are the images per-task and live
    /// workload records name. Does nothing while a pull runs. Returns how
    /// many images were removed.
    pub fn collect_garbage(&self, referenced: &HashSet<String>) -> Result<usize, DockerError> {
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
        for reference in referenced.iter().chain(&inner.published_images()) {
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
        let filters = [
            format!("{MANAGED_LABEL}=true"),
            format!("{CONTROLLER_LABEL}={}", inner.controller_id),
        ];
        let mut removed = 0;
        for id in inner.docker.list_images(&filters)? {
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

    /// The images of the task image state of this computer: the published
    /// record its last check compared against and a build waiting for
    /// publication. An unreadable state keeps nothing.
    fn published_images(&self) -> Vec<String> {
        let Some(store) = &self.state else {
            return Vec::new();
        };
        let baseline = store.read_baseline().ok().flatten();
        let pending = store
            .read()
            .ok()
            .and_then(|state| state.pending_publication)
            .map(|pending| PublishedTaskImage {
                generation: 0,
                published_at: pending.built_at,
                record: pending.record,
            });
        baseline
            .into_iter()
            .chain(pending)
            .filter_map(|published| match published.record.image {
                TaskImageReference::Registry { reference } => Some(reference),
                TaskImageReference::Local { id, .. } => Some(id),
                TaskImageReference::Unrecognized => None,
            })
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
    let digest = hex(&Sha256::digest(canonical.as_os_str().as_encoded_bytes()));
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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn short(hash: &str) -> &str {
    &hash[..hash.len().min(12)]
}
