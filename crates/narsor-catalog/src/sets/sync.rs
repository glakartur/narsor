//! One sync of one shared catalog set, from fetch to swap, with its status;
//! and the rule that decides which sets are due.
//!
//! ```text
//! sync_one: secret file -> fetch into sets/.fetch/<prefix>-<nanos>
//!           -> read the set file -> check every listed path
//!           -> copy into a staging generation -> commit (swap) -> prune
//!           -> status {state}/narsor-server/catalog-sets/<prefix>.json
//! ```
//!
//! A failure at any step is a problem of that set: the staging generation is
//! dropped, the previous generation stays in use, and the next attempt is
//! one hour later. A success sets the next attempt one day later. The
//! temporary fetch folder is always removed. Only a copy that came from
//! another URL than the registered one is removed first: the registration
//! must never apply to the items of another repository.
//!
//! An item whose *contents* are broken (a workflow that is not valid) is
//! copied: it shows in the views of its kind, like a broken local item. Only
//! problems of the set as a whole (the set file, a listed path, a symbolic
//! link, a limit, the fetch) stop the sync.
//!
//! Each fact is in one file: `set.json` of the generation holds what the
//! copy is (URL, ref, commit, fetch time); the status file holds the
//! attempts, the next attempt, the registration fingerprint and problems.

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use narsor_shared::git::{repository_address, without_credentials};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::fetch::SetFetcher;
use super::store::{SetMeta, SetStore, SetStoreError, StagingGeneration};
use crate::digest::hex;
use crate::domain::catalog_set::{RegisteredSet, Registrations, SetFile, SetItemKind};
use crate::git::command::redact_remote;
use crate::persistence::{read_json, write_json_atomic, CatalogPaths, PersistenceError};

/// The next attempt after a successful sync.
pub const SUCCESS_INTERVAL_HOURS: i64 = 24;

/// The next attempt after a failed sync.
pub const FAILURE_INTERVAL_HOURS: i64 = 1;

/// The most files one set may copy.
pub const MAX_SET_FILES: usize = 1000;

/// The most bytes one set may copy: 20 MiB.
pub const MAX_SET_BYTES: u64 = 20 * 1024 * 1024;

/// The most bytes of a set file that are read.
const MAX_SET_FILE_BYTES: u64 = 1024 * 1024;

/// The git metadata folder of a checkout, which no listed path may name.
const GIT_DIR: &str = ".git";

/// The status of one set, kept in `<status_dir>/<prefix>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetStatus {
    /// The [`fingerprint`] of the registration of the last attempt.
    pub fingerprint: String,
    /// When the last attempt ended.
    pub last_attempt_at: DateTime<Utc>,
    /// When the last successful attempt ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<DateTime<Utc>>,
    /// When the set is due again.
    pub next_attempt_at: DateTime<Utc>,
    /// The problems of the last attempt; empty after a success.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

/// What started a sync; written to the log line of each swap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncTrigger {
    /// The first pass after the server started.
    Start,
    /// The regular schedule.
    Schedule,
    /// The owner asked for an update.
    Request,
}

impl SyncTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            SyncTrigger::Start => "start",
            SyncTrigger::Schedule => "schedule",
            SyncTrigger::Request => "request",
        }
    }
}

/// One entry of the registration file and its own problems. An entry with
/// problems is never synced, and its copy stays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrationEntry {
    pub set: RegisteredSet,
    pub problems: Vec<String>,
}

impl RegistrationEntry {
    pub fn is_usable(&self) -> bool {
        self.problems.is_empty()
    }
}

/// The registration file as read: its entries and every problem with it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadRegistrations {
    /// The entries, in file order. Empty when the file is missing or
    /// cannot be read.
    pub entries: Vec<RegistrationEntry>,
    /// Every problem of the file: a read or parse error, or the problems of
    /// its entries. A missing file is no problem: no set is registered.
    pub problems: Vec<String>,
}

impl ReadRegistrations {
    /// Whether the file has any problem. Then no set is removed.
    pub fn has_problems(&self) -> bool {
        !self.problems.is_empty()
    }

    /// The entries without problems.
    pub fn usable(&self) -> impl Iterator<Item = &RegisteredSet> {
        self.entries
            .iter()
            .filter(|entry| entry.is_usable())
            .map(|entry| &entry.set)
    }

    /// Reads the registrations from `text`.
    pub fn parse(text: &str) -> Self {
        let registrations = match Registrations::parse(text) {
            Ok(registrations) => registrations,
            Err(problem) => {
                return Self {
                    entries: Vec::new(),
                    problems: vec![problem],
                }
            }
        };
        let mut seen = BTreeSet::new();
        let duplicated: BTreeSet<&str> = registrations
            .sets
            .iter()
            .filter(|set| !seen.insert(set.prefix.as_str()))
            .map(|set| set.prefix.as_str())
            .collect();
        let entries = registrations
            .sets
            .iter()
            .map(|set| {
                let mut problems = set.problems();
                if duplicated.contains(set.prefix.as_str()) {
                    problems.push("the prefix is registered twice".to_string());
                }
                RegistrationEntry {
                    set: set.clone(),
                    problems,
                }
            })
            .collect();
        Self {
            entries,
            problems: registrations.problems(),
        }
    }
}

/// A fingerprint of what a sync of `set` fetches: its URL, ref, set file and
/// secret name. A change makes the set due at once.
pub fn fingerprint(set: &RegisteredSet) -> String {
    let mut hash = Sha256::new();
    for part in [
        set.url.as_str(),
        set.git_ref.as_deref().unwrap_or(""),
        set.file.as_str(),
        set.secret.as_deref().unwrap_or(""),
    ] {
        hash.update(part.len().to_le_bytes());
        hash.update(part.as_bytes());
    }
    hex(&hash.finalize())
}

/// Syncs the registered sets of one catalog into its [`SetStore`].
#[derive(Clone)]
pub struct SetSync {
    store: SetStore,
    catalog: CatalogPaths,
    fetcher: Arc<dyn SetFetcher>,
    secrets_dir: Option<PathBuf>,
    status_dir: PathBuf,
}

impl SetSync {
    /// Syncs the sets registered in `{catalog_root}/catalog-sets.yaml`,
    /// fetching with `fetcher`. A fetch secret is a file of `secrets_dir`,
    /// which a fetcher with the owner's access does not need; the status
    /// files go to `status_dir`.
    pub fn new(
        catalog_root: impl Into<PathBuf>,
        fetcher: Arc<dyn SetFetcher>,
        secrets_dir: Option<PathBuf>,
        status_dir: impl Into<PathBuf>,
    ) -> Self {
        let catalog_root = catalog_root.into();
        Self {
            store: SetStore::new(&catalog_root),
            catalog: CatalogPaths::new(catalog_root),
            fetcher,
            secrets_dir,
            status_dir: status_dir.into(),
        }
    }

    /// The store of the local copies.
    pub fn store(&self) -> &SetStore {
        &self.store
    }

    /// Reads `{catalog}/catalog-sets.yaml`.
    pub fn read_registrations(&self) -> ReadRegistrations {
        let path = self.catalog.catalog_sets_file();
        match fs::read_to_string(&path) {
            Ok(text) => ReadRegistrations::parse(&text),
            Err(error) if error.kind() == ErrorKind::NotFound => ReadRegistrations::default(),
            Err(error) => ReadRegistrations {
                entries: Vec::new(),
                // The file name only: the list shows it to the owner, and no
                // answer names a path of the server.
                problems: vec![format!(
                    "could not read '{}': {error}",
                    path.file_name().unwrap_or_default().to_string_lossy()
                )],
            },
        }
    }

    /// The status of `prefix`; `None` when it has none or it cannot be read.
    pub fn status(&self, prefix: &str) -> Option<SetStatus> {
        read_json(&self.status_file(prefix)).ok()
    }

    /// The usable sets that are due at `now`: a set the owner asked for
    /// (`requested`), a set never attempted, a set whose registration
    /// changed since the last attempt, a set whose next attempt has come,
    /// and a set whose copy is missing after a successful attempt (the
    /// catalog was emptied). A set whose last attempt failed waits for its
    /// next attempt even without a copy.
    pub fn due<'a>(
        &self,
        registrations: &'a ReadRegistrations,
        now: DateTime<Utc>,
        requested: &dyn Fn(&str) -> bool,
    ) -> Vec<&'a RegisteredSet> {
        registrations
            .usable()
            .filter(|set| requested(&set.prefix) || self.is_due(set, now))
            .collect()
    }

    fn is_due(&self, set: &RegisteredSet, now: DateTime<Utc>) -> bool {
        let Some(status) = self.status(&set.prefix) else {
            return true;
        };
        let has_copy = matches!(self.store.current(&set.prefix), Ok(Some(_)));
        status.fingerprint != fingerprint(set)
            || now >= status.next_attempt_at
            || (!has_copy && status.problems.is_empty())
    }

    /// Syncs `set` at `now` and writes its status, which it returns. A
    /// failure is in the status; the error is only a status that could not
    /// be written. A copy that came from another URL than the registered one
    /// is removed before the fetch, so a failed fetch leaves no copy.
    pub fn sync_one(
        &self,
        set: &RegisteredSet,
        now: DateTime<Utc>,
        trigger: SyncTrigger,
    ) -> Result<SetStatus, PersistenceError> {
        match self.attempt(set, now, trigger) {
            Ok(()) => self.write_status(
                set,
                SetStatus {
                    fingerprint: fingerprint(set),
                    last_attempt_at: now,
                    last_success_at: Some(now),
                    next_attempt_at: now + Duration::hours(SUCCESS_INTERVAL_HOURS),
                    problems: Vec::new(),
                },
            ),
            Err(problems) => self.record_failure(set, now, problems),
        }
    }

    /// Records a failed attempt of `set` that ended at `now` with
    /// `problems`: the copy stays (unless it came from another repository,
    /// see [`Self::sync_one`]), and the next attempt is one hour later.
    /// The caller of [`Self::sync_one`] uses it when the attempt panicked,
    /// so that every path that ends an attempt resets the next attempt.
    pub fn record_failure(
        &self,
        set: &RegisteredSet,
        now: DateTime<Utc>,
        problems: Vec<String>,
    ) -> Result<SetStatus, PersistenceError> {
        let previous = self.status(&set.prefix);
        self.write_status(
            set,
            SetStatus {
                fingerprint: fingerprint(set),
                last_attempt_at: now,
                last_success_at: previous.and_then(|status| status.last_success_at),
                next_attempt_at: now + Duration::hours(FAILURE_INTERVAL_HOURS),
                problems: problems
                    .iter()
                    .map(|problem| redact_remote(problem, &set.url))
                    .collect(),
            },
        )
    }

    fn write_status(
        &self,
        set: &RegisteredSet,
        status: SetStatus,
    ) -> Result<SetStatus, PersistenceError> {
        fs::create_dir_all(&self.status_dir).map_err(|source| PersistenceError::Io {
            path: self.status_dir.clone(),
            source,
        })?;
        write_json_atomic(&self.status_file(&set.prefix), &status)?;
        Ok(status)
    }

    /// Removes the copy and the status of every set that is no longer
    /// registered, and returns their prefixes. Removes nothing when the
    /// registration file has any problem, so a typo never removes working
    /// items.
    pub fn remove_unregistered(
        &self,
        registrations: &ReadRegistrations,
    ) -> Result<Vec<String>, SetStoreError> {
        if registrations.has_problems() {
            return Ok(Vec::new());
        }
        let registered: BTreeSet<&str> = registrations
            .entries
            .iter()
            .map(|entry| entry.set.prefix.as_str())
            .collect();
        let mut removed = Vec::new();
        for prefix in self.store.prefixes()?.prefixes {
            if !registered.contains(prefix.as_str()) {
                self.store.remove(&prefix)?;
                removed.push(prefix);
            }
        }
        for prefix in self.status_prefixes() {
            if !registered.contains(prefix.as_str()) {
                let _ = fs::remove_file(self.status_file(&prefix));
                if !removed.contains(&prefix) {
                    removed.push(prefix);
                }
            }
        }
        removed.sort();
        Ok(removed)
    }

    fn status_file(&self, prefix: &str) -> PathBuf {
        self.status_dir.join(format!("{prefix}.json"))
    }

    fn status_prefixes(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(&self.status_dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                entry
                    .file_name()
                    .to_str()?
                    .strip_suffix(".json")
                    .map(str::to_owned)
            })
            .collect()
    }

    /// Fetches, checks, copies and swaps in `set`; its problems otherwise.
    fn attempt(
        &self,
        set: &RegisteredSet,
        now: DateTime<Utc>,
        trigger: SyncTrigger,
    ) -> Result<(), Vec<String>> {
        self.remove_copy_of_another_repository(set)?;
        let secret = self.secret_file(set).map_err(|problem| vec![problem])?;
        let fetch_dir = self
            .store
            .new_fetch_dir(&set.prefix)
            .map_err(|error| vec![format!("could not make the fetch folder: {error}")])?;
        let result = self.fetch_and_swap(set, secret.as_deref(), &fetch_dir, now, trigger);
        if let Err(error) = fs::remove_dir_all(&fetch_dir) {
            if error.kind() != ErrorKind::NotFound {
                tracing::warn!(
                    path = %fetch_dir.display(),
                    error = %error,
                    "could not remove the fetch folder of a catalog set"
                );
            }
        }
        result
    }

    /// Removes the copy of `set` when it came from another URL than the one
    /// registered now: the prefix was pointed at another repository. The
    /// registration (its credentials allowlist above all) must never apply
    /// to items of another repository, even when the new fetch fails.
    fn remove_copy_of_another_repository(&self, set: &RegisteredSet) -> Result<(), Vec<String>> {
        // A copy whose source cannot be read cannot be shown to come from
        // this registration: it is removed as one from another repository.
        let old_url = match self.store.current(&set.prefix) {
            Ok(None) => return Ok(()),
            Ok(Some(meta)) if meta.is_of_repository(set) => return Ok(()),
            Ok(Some(meta)) => meta.url,
            Err(_) => "an unknown repository".to_string(),
        };
        self.store.remove(&set.prefix).map_err(|error| {
            vec![format!(
                "the set names another repository than its copy ({old_url}), and the copy \
                 could not be removed: {error}"
            )]
        })?;
        tracing::info!(
            prefix = %set.prefix,
            old_url = %old_url,
            "catalog set copy removed: it does not come from the registered repository"
        );
        Ok(())
    }

    fn secret_file(&self, set: &RegisteredSet) -> Result<Option<PathBuf>, String> {
        let Some(secret) = &set.secret else {
            return Ok(None);
        };
        if !self.fetcher.uses_registered_secret() {
            return Ok(None);
        }
        let Some(dir) = &self.secrets_dir else {
            return Err(format!(
                "the set names the secret '{secret}', but the server has no secrets directory \
                 (server.observer.secrets_dir)"
            ));
        };
        let path = dir.join(secret);
        // A mounted Kubernetes secret is a link to a regular file.
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => Ok(Some(path)),
            // The setting, not the path: the owner's set list shows it.
            _ => Err(format!(
                "the secret '{secret}' is not a file of the secrets directory \
                 (server.observer.secrets_dir)"
            )),
        }
    }

    fn fetch_and_swap(
        &self,
        set: &RegisteredSet,
        secret: Option<&Path>,
        fetch_dir: &Path,
        now: DateTime<Utc>,
        trigger: SyncTrigger,
    ) -> Result<(), Vec<String>> {
        let commit = self
            .fetcher
            .fetch(&set.url, set.git_ref.as_deref(), secret, fetch_dir)
            .map_err(|error| {
                vec![format!(
                    "the fetch of '{}' failed: {error}",
                    without_credentials(&set.url)
                )]
            })?;
        let checkout = fetch_dir
            .canonicalize()
            .map_err(|error| vec![format!("could not read the fetched repository: {error}")])?;
        let set_file = read_set_file(&checkout, &set.file)?;

        let staging = self
            .store
            .begin(&set.prefix, &commit)
            .map_err(|error| vec![format!("could not start a new copy: {error}")])?;
        if let Err(problems) = self.copy_items(&checkout, &set_file, staging.path()) {
            drop_staging(staging);
            return Err(problems);
        }

        let old_commit = self
            .store
            .current(&set.prefix)
            .ok()
            .flatten()
            .map(|meta| meta.commit);
        let meta = SetMeta {
            name: set_file.name.clone(),
            description: set_file.description.clone(),
            url: repository_address(&set.url),
            git_ref: set.git_ref.clone(),
            commit: commit.clone(),
            fetched_at: now,
        };
        self.store
            .commit(staging, &meta)
            .map_err(|error| vec![format!("could not swap in the new copy: {error}")])?;
        if let Err(error) = self.store.prune(&set.prefix) {
            tracing::warn!(
                prefix = %set.prefix,
                error = %error,
                "could not delete old generations of a catalog set"
            );
        }
        tracing::info!(
            prefix = %set.prefix,
            old_commit = old_commit.as_deref().unwrap_or("none"),
            new_commit = %commit,
            trigger = trigger.as_str(),
            at = %now.to_rfc3339(),
            "catalog set updated"
        );
        Ok(())
    }

    /// Checks every listed path and copies it into `staging`.
    fn copy_items(
        &self,
        checkout: &Path,
        set_file: &SetFile,
        staging: &Path,
    ) -> Result<(), Vec<String>> {
        let mut budget = Budget::default();
        let mut problems = Vec::new();
        for kind in SetItemKind::ALL {
            for item in set_file.items(kind) {
                let source = match listed_path(checkout, kind, item.path) {
                    Ok(source) => source,
                    Err(problem) => {
                        problems.push(problem);
                        continue;
                    }
                };
                let file_name = if kind.is_folder() {
                    item.name
                } else {
                    item.path.rsplit('/').next().unwrap_or(item.name)
                };
                let target = staging.join(kind.key()).join(file_name);
                let copied = if kind.is_folder() {
                    copy_folder(&source, &target, item.path, &mut budget)
                } else {
                    copy_file(&source, &target, &mut budget)
                };
                match copied {
                    Ok(()) => {}
                    Err(CopyStop::Problem(problem)) => problems.push(problem),
                    Err(CopyStop::Limit(problem)) => {
                        problems.push(problem);
                        return Err(problems);
                    }
                }
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems)
        }
    }
}

/// Reads and checks the set file `file` of the checkout.
fn read_set_file(checkout: &Path, file: &str) -> Result<SetFile, Vec<String>> {
    let named = |problem: String| vec![format!("set file '{file}': {problem}")];
    let path = checkout
        .join(file)
        .canonicalize()
        .map_err(|_| named("it is not in the repository".to_string()))?;
    if !is_inside_checkout(checkout, &path) {
        return Err(named("it leaves the repository".to_string()));
    }
    let metadata = fs::metadata(&path).map_err(|error| named(error.to_string()))?;
    if !metadata.is_file() {
        return Err(named("it is not a file".to_string()));
    }
    if metadata.len() > MAX_SET_FILE_BYTES {
        return Err(named(format!(
            "it is larger than {} KiB",
            MAX_SET_FILE_BYTES / 1024
        )));
    }
    let text = fs::read_to_string(&path).map_err(|error| named(error.to_string()))?;
    SetFile::read(&text).map_err(|problems| {
        problems
            .into_iter()
            .map(|problem| format!("set file '{file}': {problem}"))
            .collect()
    })
}

/// The canonical path of a listed path, checked: inside the checkout and
/// outside `.git`, a folder for a folder kind and a file otherwise.
fn listed_path(checkout: &Path, kind: SetItemKind, path: &str) -> Result<PathBuf, String> {
    let key = kind.key();
    let source = checkout
        .join(path)
        .canonicalize()
        .map_err(|_| format!("{key}: '{path}' is not in the repository"))?;
    if !is_inside_checkout(checkout, &source) {
        return Err(format!("{key}: '{path}' leaves the repository"));
    }
    let metadata = fs::metadata(&source).map_err(|error| format!("{key}: '{path}': {error}"))?;
    match (kind.is_folder(), metadata.is_dir(), metadata.is_file()) {
        (true, true, _) | (false, _, true) => Ok(source),
        (true, _, _) => Err(format!("{key}: '{path}' is not a folder")),
        (false, _, _) => Err(format!("{key}: '{path}' is not a file")),
    }
}

/// Whether the canonical `path` is inside the canonical `checkout` and not
/// in its `.git` folder.
fn is_inside_checkout(checkout: &Path, path: &Path) -> bool {
    match path.strip_prefix(checkout) {
        Ok(relative) => !matches!(
            relative.components().next(),
            Some(Component::Normal(first)) if first == GIT_DIR
        ),
        Err(_) => false,
    }
}

#[derive(Default)]
struct Budget {
    files: usize,
    bytes: u64,
}

impl Budget {
    fn take(&mut self, bytes: u64) -> Result<(), CopyStop> {
        self.files += 1;
        self.bytes += bytes;
        if self.files > MAX_SET_FILES {
            return Err(CopyStop::Limit(format!(
                "the set has more than {MAX_SET_FILES} files"
            )));
        }
        if self.bytes > MAX_SET_BYTES {
            return Err(CopyStop::Limit(format!(
                "the set is larger than {} MiB",
                MAX_SET_BYTES / (1024 * 1024)
            )));
        }
        Ok(())
    }
}

enum CopyStop {
    /// A problem of one item; the other items are still checked.
    Problem(String),
    /// A limit of the set; nothing more is copied.
    Limit(String),
}

fn copy_file(source: &Path, target: &Path, budget: &mut Budget) -> Result<(), CopyStop> {
    let metadata = fs::metadata(source).map_err(|error| io_problem(source, error))?;
    budget.take(metadata.len())?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|error| io_problem(parent, error))?;
    }
    fs::copy(source, target).map_err(|error| io_problem(source, error))?;
    Ok(())
}

/// Copies the folder `source` (listed as `listed`) into `target`. A
/// symbolic link or anything that is not a file or a folder inside it is a
/// problem.
fn copy_folder(
    source: &Path,
    target: &Path,
    listed: &str,
    budget: &mut Budget,
) -> Result<(), CopyStop> {
    let mut pending = vec![(source.to_path_buf(), target.to_path_buf())];
    while let Some((from, to)) = pending.pop() {
        fs::create_dir_all(&to).map_err(|error| io_problem(&to, error))?;
        let entries = fs::read_dir(&from).map_err(|error| io_problem(&from, error))?;
        for entry in entries {
            let entry = entry.map_err(|error| io_problem(&from, error))?;
            let path = entry.path();
            let inner = path.strip_prefix(source).unwrap_or(&path).display();
            let file_type = entry
                .file_type()
                .map_err(|error| io_problem(&path, error))?;
            if file_type.is_symlink() {
                return Err(CopyStop::Problem(format!(
                    "'{listed}' holds the symbolic link '{inner}'; a set folder may hold \
                     only files and folders"
                )));
            } else if file_type.is_dir() {
                pending.push((path.clone(), to.join(entry.file_name())));
            } else if file_type.is_file() {
                copy_file(&path, &to.join(entry.file_name()), budget)?;
            } else {
                return Err(CopyStop::Problem(format!(
                    "'{listed}' holds '{inner}', which is not a file or a folder"
                )));
            }
        }
    }
    Ok(())
}

fn io_problem(path: &Path, error: std::io::Error) -> CopyStop {
    CopyStop::Problem(format!("could not copy '{}': {error}", path.display()))
}

fn drop_staging(staging: StagingGeneration) {
    let _ = fs::remove_dir_all(staging.path());
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::git::git_ssh::HostKeyProblem;
    use crate::sets::fetch::FetchError;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const URL: &str = "https://git.example.com/team/catalog.git";
    const SET_FILE: &str = "name: Team tools\n\
                            workflows: [flows/review.yaml]\n\
                            automations: [auto/ci-green]\n";

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("narsor-set-sync-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// What the fake answers for one URL: a commit and the files of the
    /// repository (a value starting with `->` is a symbolic link), or an error.
    type Answer = Result<(String, Vec<(String, String)>), FetchError>;

    #[derive(Default)]
    struct FakeFetcher {
        answers: Mutex<HashMap<String, Answer>>,
        calls: AtomicUsize,
    }

    impl FakeFetcher {
        fn serve(&self, url: &str, commit: &str, files: &[(&str, &str)]) {
            let files = files
                .iter()
                .map(|(path, text)| (path.to_string(), text.to_string()))
                .collect();
            self.answers
                .lock()
                .unwrap()
                .insert(url.to_string(), Ok((commit.to_string(), files)));
        }

        fn fail(&self, url: &str, reason: &str) {
            self.fail_with(url, FetchError::Failed(reason.to_string()));
        }

        fn fail_with(&self, url: &str, error: FetchError) {
            self.answers
                .lock()
                .unwrap()
                .insert(url.to_string(), Err(error));
        }
    }

    impl SetFetcher for FakeFetcher {
        fn fetch(
            &self,
            url: &str,
            _git_ref: Option<&str>,
            _credential_file: Option<&Path>,
            target: &Path,
        ) -> Result<String, FetchError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let answer = self.answers.lock().unwrap().get(url).cloned();
            let (commit, files) = answer.expect("no answer for the URL")?;
            for (path, text) in files {
                let path = target.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                match text.strip_prefix("->") {
                    Some(link) => std::os::unix::fs::symlink(link, &path).unwrap(),
                    None => fs::write(&path, text).unwrap(),
                }
            }
            Ok(commit)
        }
    }

    struct Fixture {
        scratch: Scratch,
        fetcher: Arc<FakeFetcher>,
        sync: SetSync,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_secrets(None)
        }

        fn with_secrets(secrets: Option<&str>) -> Self {
            let scratch = Scratch::new();
            let fetcher = Arc::new(FakeFetcher::default());
            let sync = SetSync::new(
                scratch.0.join("catalog"),
                fetcher.clone(),
                secrets.map(|dir| scratch.0.join(dir)),
                scratch.0.join("status"),
            );
            Self {
                scratch,
                fetcher,
                sync,
            }
        }

        fn register(&self, yaml: &str) {
            fs::create_dir_all(self.scratch.0.join("catalog")).unwrap();
            fs::write(self.scratch.0.join("catalog/catalog-sets.yaml"), yaml).unwrap();
        }

        fn copy(&self, path: &str) -> Option<String> {
            fs::read_to_string(self.scratch.0.join("catalog/sets").join(path)).ok()
        }

        fn commit(&self, prefix: &str) -> Option<String> {
            self.sync
                .store()
                .current(prefix)
                .unwrap()
                .map(|meta| meta.commit)
        }

        /// One pass the way the server runs it: removes unregistered sets
        /// and syncs every due set.
        fn pass(
            &self,
            now: DateTime<Utc>,
            requested: bool,
            trigger: SyncTrigger,
        ) -> (ReadRegistrations, Vec<(String, SetStatus)>) {
            let registrations = self.sync.read_registrations();
            self.sync.remove_unregistered(&registrations).unwrap();
            let synced = self
                .sync
                .due(&registrations, now, &|_| requested)
                .into_iter()
                .map(|set| {
                    let status = self.sync.sync_one(set, now, trigger).unwrap();
                    (set.prefix.clone(), status)
                })
                .collect();
            (registrations, synced)
        }

        fn fetch_dir_is_empty(&self) -> bool {
            fs::read_dir(self.sync.store().fetch_dir())
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(true)
        }
    }

    fn team(git_ref: Option<&str>) -> RegisteredSet {
        RegisteredSet {
            prefix: "team".into(),
            url: URL.into(),
            git_ref: git_ref.map(str::to_owned),
            file: "narsor-set.yaml".into(),
            secret: None,
            credentials: Vec::new(),
        }
    }

    fn good_files() -> Vec<(&'static str, &'static str)> {
        vec![
            ("narsor-set.yaml", SET_FILE),
            ("flows/review.yaml", "name: review\n"),
            ("auto/ci-green/automation.yaml", "name: ci-green\n"),
            ("auto/ci-green/check.sh", "#!/bin/sh\n"),
        ]
    }

    fn now() -> DateTime<Utc> {
        "2026-12-19T10:00:00Z".parse().unwrap()
    }

    #[test]
    fn a_sync_copies_the_listed_items_and_schedules_the_next_attempt_a_day_later() {
        let fx = Fixture::new();
        fx.fetcher.serve(URL, "aaaa1111", &good_files());

        let status = fx
            .sync
            .sync_one(&team(None), now(), SyncTrigger::Start)
            .unwrap();

        assert_eq!(
            fx.copy("team/workflows/review.yaml").unwrap(),
            "name: review\n"
        );
        assert_eq!(
            fx.copy("team/automations/ci-green/check.sh").unwrap(),
            "#!/bin/sh\n"
        );
        assert_eq!(fx.commit("team").as_deref(), Some("aaaa1111"));
        assert_eq!(status.problems, Vec::<String>::new());
        assert_eq!(status.last_success_at, Some(now()));
        assert_eq!(status.next_attempt_at, now() + Duration::hours(24));
        assert_eq!(fx.sync.status("team"), Some(status));
        assert!(fx.fetch_dir_is_empty());
    }

    #[test]
    fn a_broken_set_file_keeps_the_previous_copy_and_retries_an_hour_later() {
        let fx = Fixture::new();
        fx.fetcher.serve(URL, "aaaa1111", &good_files());
        fx.sync
            .sync_one(&team(None), now(), SyncTrigger::Start)
            .unwrap();
        fx.fetcher
            .serve(URL, "bbbb2222", &[("narsor-set.yaml", "name: [broken")]);

        let later = now() + Duration::hours(25);
        let status = fx
            .sync
            .sync_one(&team(None), later, SyncTrigger::Schedule)
            .unwrap();

        assert_eq!(fx.commit("team").as_deref(), Some("aaaa1111"));
        assert_eq!(
            fx.copy("team/workflows/review.yaml").unwrap(),
            "name: review\n"
        );
        assert!(
            status.problems[0].contains("set file 'narsor-set.yaml'"),
            "{status:?}"
        );
        assert_eq!(status.last_success_at, Some(now()));
        assert_eq!(status.next_attempt_at, later + Duration::hours(1));
        assert!(fx.fetch_dir_is_empty());
    }

    #[test]
    fn a_changed_host_key_keeps_the_previous_copy_and_names_the_forget_command() {
        let fx = Fixture::new();
        fx.fetcher.serve(URL, "aaaa1111", &good_files());
        fx.sync
            .sync_one(&team(None), now(), SyncTrigger::Start)
            .unwrap();
        fx.fetcher.fail_with(
            URL,
            FetchError::HostKey {
                problem: HostKeyProblem::Changed {
                    host: "git.example.com".to_string(),
                    port: 2222,
                },
                known_hosts: "/state/known_hosts".into(),
            },
        );

        let later = now() + Duration::hours(25);
        let status = fx
            .sync
            .sync_one(&team(None), later, SyncTrigger::Schedule)
            .unwrap();

        assert_eq!(fx.commit("team").as_deref(), Some("aaaa1111"));
        assert_eq!(
            fx.copy("team/workflows/review.yaml").unwrap(),
            "name: review\n"
        );
        let problem = status.problems.join("\n");
        assert!(
            problem.contains("ssh-keygen -R '[git.example.com]:2222' -f '/state/known_hosts'"),
            "{problem}"
        );
        assert!(problem.contains("host key"), "{problem}");
    }

    #[test]
    fn a_failed_set_does_not_stop_another_and_its_problem_has_no_credentials() {
        let fx = Fixture::new();
        let secret_url = "https://bot:s3cr3t@git.example.com/a.git";
        fx.register(&format!(
            "sets:\n\
             - {{prefix: a, url: '{secret_url}', file: narsor-set.yaml}}\n\
             - {{prefix: b, url: '{URL}', file: narsor-set.yaml}}\n"
        ));
        fx.fetcher.fail(
            secret_url,
            &format!("fatal: could not read from '{secret_url}': access refused"),
        );
        fx.fetcher.serve(URL, "aaaa1111", &good_files());

        let (_, synced) = fx.pass(now(), false, SyncTrigger::Start);

        let statuses: HashMap<_, _> = synced.into_iter().collect();
        assert!(statuses["b"].problems.is_empty());
        assert_eq!(fx.commit("b").as_deref(), Some("aaaa1111"));
        assert_eq!(fx.commit("a"), None);
        let problem = statuses["a"].problems.join("\n");
        assert!(problem.contains("access refused"), "{problem}");
        assert!(!problem.contains("s3cr3t"), "{problem}");
    }

    #[test]
    fn a_bad_listed_path_is_a_set_problem_and_the_copy_stays() {
        // (set file listing, extra repository files, expected problem)
        type Case<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a str);
        let cases: [Case; 4] = [
            (
                "workflows: [flows/missing.yaml]",
                &[],
                "'flows/missing.yaml' is not in the repository",
            ),
            (
                "workflows: [flows/out.yaml]",
                &[("flows/out.yaml", "->/etc/hostname")],
                "'flows/out.yaml' leaves the repository",
            ),
            (
                "workflows: [flows/dir.yaml]",
                &[("flows/dir.yaml/x", "x")],
                "'flows/dir.yaml' is not a file",
            ),
            (
                "automations: [auto/a]",
                &[("auto/a/x.sh", "x"), ("auto/a/link", "->x.sh")],
                "'auto/a' holds the symbolic link 'link'",
            ),
        ];
        for (listing, files, expected) in cases {
            let fx = Fixture::new();
            fx.fetcher.serve(URL, "aaaa1111", &good_files());
            fx.sync
                .sync_one(&team(None), now(), SyncTrigger::Start)
                .unwrap();
            let set_file = format!("name: Team\n{listing}\n");
            let mut served = vec![("narsor-set.yaml", set_file.as_str())];
            served.extend_from_slice(files);
            fx.fetcher.serve(URL, "bbbb2222", &served);

            let status = fx
                .sync
                .sync_one(&team(None), now(), SyncTrigger::Request)
                .unwrap();

            assert!(
                status.problems.iter().any(|p| p.contains(expected)),
                "{listing}: {status:?}"
            );
            assert_eq!(fx.commit("team").as_deref(), Some("aaaa1111"), "{listing}");
        }
    }

    #[test]
    fn items_and_sets_that_are_no_longer_listed_are_removed() {
        let fx = Fixture::new();
        fx.register(&format!(
            "sets:\n- {{prefix: team, url: '{URL}', file: narsor-set.yaml}}\n"
        ));
        fx.fetcher.serve(URL, "aaaa1111", &good_files());
        fx.sync
            .sync_one(&team(None), now(), SyncTrigger::Start)
            .unwrap();
        fx.fetcher.serve(
            URL,
            "bbbb2222",
            &[
                (
                    "narsor-set.yaml",
                    "name: Team\nautomations: [auto/ci-green]\n",
                ),
                ("auto/ci-green/check.sh", "#!/bin/sh\n"),
            ],
        );

        fx.sync
            .sync_one(&team(None), now(), SyncTrigger::Request)
            .unwrap();
        assert_eq!(fx.copy("team/workflows/review.yaml"), None);
        assert!(fx.copy("team/automations/ci-green/check.sh").is_some());

        fx.register("sets: []\n");
        let removed = fx
            .sync
            .remove_unregistered(&fx.sync.read_registrations())
            .unwrap();
        assert_eq!(removed, vec!["team".to_string()]);
        assert_eq!(fx.commit("team"), None);
        assert_eq!(fx.sync.status("team"), None);
    }

    #[test]
    fn a_bad_registration_entry_skips_its_sync_and_removes_no_set() {
        let fx = Fixture::new();
        fx.fetcher.serve(URL, "aaaa1111", &good_files());
        fx.sync
            .sync_one(&team(None), now(), SyncTrigger::Start)
            .unwrap();
        let mut other = team(None);
        other.prefix = "other".into();
        fx.sync.sync_one(&other, now(), SyncTrigger::Start).unwrap();
        fx.register(&format!(
            "sets:\n- {{prefix: team, url: '{URL}', file: narsor-set.yaml, secret: 'bad name'}}\n"
        ));
        let calls = fx.fetcher.calls.load(Ordering::SeqCst);

        let later = now() + Duration::hours(48);
        let (registrations, synced) = fx.pass(later, true, SyncTrigger::Request);

        assert!(registrations.has_problems());
        assert!(synced.is_empty());
        assert_eq!(fx.fetcher.calls.load(Ordering::SeqCst), calls);
        assert_eq!(fx.commit("team").as_deref(), Some("aaaa1111"));
        assert_eq!(fx.commit("other").as_deref(), Some("aaaa1111"));
    }

    #[test]
    fn a_missing_secret_file_is_a_problem_and_nothing_is_fetched() {
        let fx = Fixture::with_secrets(Some("secrets"));
        fs::create_dir_all(fx.scratch.0.join("secrets")).unwrap();
        let mut set = team(None);
        set.secret = Some("team-git".into());

        let status = fx.sync.sync_one(&set, now(), SyncTrigger::Start).unwrap();

        assert_eq!(fx.fetcher.calls.load(Ordering::SeqCst), 0);
        assert_eq!(status.problems.len(), 1);
        assert!(status.problems[0].contains("'team-git'"), "{status:?}");
        assert_eq!(status.next_attempt_at, now() + Duration::hours(1));
    }

    #[test]
    fn a_copy_not_shown_to_come_from_the_registered_repository_is_dropped_even_when_the_fetch_fails(
    ) {
        // A prefix pointed at another repository, and a copy whose source
        // cannot be read: neither keeps serving, even if the fetch fails.
        let other_url = "https://git.example.com/other/catalog.git";
        for case in ["moved", "unreadable source"] {
            let fx = Fixture::new();
            fx.fetcher.serve(URL, "aaaa1111", &good_files());
            fx.sync
                .sync_one(&team(None), now(), SyncTrigger::Start)
                .unwrap();
            let mut registered = team(None);
            if case == "moved" {
                registered.url = other_url.into();
                fx.fetcher.fail(other_url, "access refused");
            } else {
                fs::write(fx.scratch.0.join("catalog/sets/team/set.json"), "{").unwrap();
                fx.fetcher.fail(URL, "access refused");
            }

            let status = fx
                .sync
                .sync_one(&registered, now(), SyncTrigger::Request)
                .unwrap();

            assert_eq!(fx.copy("team/workflows/review.yaml"), None, "{case}");
            assert!(
                status.problems.iter().any(|p| p.contains("access refused")),
                "{case}: {status:?}"
            );
        }
    }

    #[test]
    fn a_refused_swap_leaves_no_staging_generation() {
        let fx = Fixture::new();
        fx.fetcher.serve(URL, "aaaa1111", &good_files());
        let plain = fx.scratch.0.join("catalog/sets/team");
        fs::create_dir_all(&plain).unwrap();

        let status = fx
            .sync
            .sync_one(&team(None), now(), SyncTrigger::Start)
            .unwrap();

        assert!(
            status.problems.iter().any(|p| p.contains("could not swap")),
            "{status:?}"
        );
        let generations = fx.scratch.0.join("catalog/sets/.generations/team");
        let leftovers: Vec<_> = fs::read_dir(&generations)
            .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
            .unwrap_or_default();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        assert!(plain.is_dir());
    }

    #[test]
    fn due_follows_copy_schedule_registration_changes_and_requests() {
        let fx = Fixture::new();
        fx.register(&format!(
            "sets:\n- {{prefix: team, url: '{URL}', ref: main, file: narsor-set.yaml}}\n"
        ));
        let registrations = fx.sync.read_registrations();
        let is_due = |at: DateTime<Utc>, requested: bool| {
            !fx.sync.due(&registrations, at, &|_| requested).is_empty()
        };
        assert!(is_due(now(), false), "no copy yet");

        fx.fetcher.serve(URL, "aaaa1111", &good_files());
        fx.sync
            .sync_one(&team(Some("main")), now(), SyncTrigger::Start)
            .unwrap();
        assert!(!is_due(now() + Duration::hours(23), false));
        assert!(is_due(now() + Duration::hours(25), false));
        assert!(is_due(now() + Duration::hours(1), true), "requested");

        fx.register(&format!(
            "sets:\n- {{prefix: team, url: '{URL}', ref: v2, file: narsor-set.yaml}}\n"
        ));
        let changed = fx.sync.read_registrations();
        assert_eq!(
            fx.sync.due(&changed, now(), &|_| false).len(),
            1,
            "ref changed"
        );
    }
}
