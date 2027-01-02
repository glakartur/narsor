//! One sync of one shared catalog set, from fetch to swap.
//!
//! ```text
//! sync_one: fetch into sets/.fetch/<prefix>-<nanos>
//!           -> read the set file -> check every listed path
//!           -> copy into a staging generation -> commit (swap) -> prune
//! ```
//!
//! Besides the listed items, the `runtimes` map of the set file may name the
//! runtime files of the set (`runner`, `automation`) by path. A named one is
//! checked like a listed file and copied to `runtime/runner.yaml` or
//! `runtime/automations.yaml` in the copy. The fixed paths in the repository
//! root are not read.
//!
//! A failure at any step is a problem of that set: the staging generation is
//! dropped and the previous generation stays in use. The temporary fetch
//! folder is always removed. Only a copy that came from another URL than the
//! registered one is removed first: the registration must never apply to the
//! items of another repository.
//!
//! An item whose *contents* are broken (a workflow that is not valid) is
//! copied: it shows in the views of its kind, like a broken local item. Only
//! problems of the set as a whole (the set file, a listed path, a symbolic
//! link, a limit, the fetch) stop the sync.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use narsor_protocol::controller::RuntimeKind;
use narsor_shared::catalog_paths::{set_runtime_file_name, RUNTIME_DIR};
use narsor_shared::git::{repository_address, without_credentials};

use super::fetch::SetFetcher;
use super::store::{SetMeta, SetStore, StagingGeneration};
use crate::domain::catalog_set::{RegisteredSet, Registrations, SetFile, SetItemKind};
use crate::git::command::redact_remote;

/// The most files one set may copy.
pub const MAX_SET_FILES: usize = 1000;

/// The most bytes one set may copy: 20 MiB.
pub const MAX_SET_BYTES: u64 = 20 * 1024 * 1024;

/// The most bytes of a set file that are read.
const MAX_SET_FILE_BYTES: u64 = 1024 * 1024;

/// The git metadata folder of a checkout, which no listed path may name.
const GIT_DIR: &str = ".git";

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
    /// The entries, in file order. Empty when the file cannot be parsed.
    pub entries: Vec<RegistrationEntry>,
    /// Every problem of the file: a parse error, or the problems of its
    /// entries.
    pub problems: Vec<String>,
}

impl ReadRegistrations {
    /// Whether the file has any problem.
    pub fn has_problems(&self) -> bool {
        !self.problems.is_empty()
    }

    /// Whether the file cannot be parsed: it says nothing about which sets
    /// it registers.
    pub fn is_unreadable(&self) -> bool {
        self.entries.is_empty() && self.has_problems()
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
        let entries = registrations
            .sets
            .iter()
            .map(|set| RegistrationEntry {
                set: set.clone(),
                problems: set.problems(),
            })
            .collect();
        Self {
            entries,
            problems: registrations.problems(),
        }
    }
}

/// Syncs registered sets into the [`SetStore`] of one catalog.
#[derive(Clone)]
pub struct SetSync {
    store: SetStore,
    fetcher: Arc<dyn SetFetcher>,
}

impl SetSync {
    /// Syncs into `{catalog_root}/sets/`, fetching with `fetcher`.
    pub fn new(catalog_root: impl Into<PathBuf>, fetcher: Arc<dyn SetFetcher>) -> Self {
        Self {
            store: SetStore::new(catalog_root),
            fetcher,
        }
    }

    /// The store of the local copies.
    pub fn store(&self) -> &SetStore {
        &self.store
    }

    /// Fetches, checks, copies and swaps in `set` at `now`; its problems
    /// otherwise, without the credentials of its URL. A copy that came from
    /// another URL than the registered one is removed before the fetch, so a
    /// failed fetch leaves no copy.
    pub fn sync_one(&self, set: &RegisteredSet, now: DateTime<Utc>) -> Result<(), Vec<String>> {
        self.attempt(set, now).map_err(|problems| {
            problems
                .iter()
                .map(|problem| redact_remote(problem, &set.url))
                .collect()
        })
    }

    fn attempt(&self, set: &RegisteredSet, now: DateTime<Utc>) -> Result<(), Vec<String>> {
        self.remove_copy_of_another_repository(set)?;
        let fetch_dir = self
            .store
            .new_fetch_dir(&set.prefix)
            .map_err(|error| vec![format!("could not make the fetch folder: {error}")])?;
        let result = self.fetch_and_swap(set, &fetch_dir, now);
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

    fn fetch_and_swap(
        &self,
        set: &RegisteredSet,
        fetch_dir: &Path,
        now: DateTime<Utc>,
    ) -> Result<(), Vec<String>> {
        let commit = self
            .fetcher
            .fetch(&set.url, set.git_ref.as_deref(), fetch_dir)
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
            egress: set_file.egress.clone(),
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
        let runtimes = set_file.runtimes.clone().unwrap_or_default();
        for (kind, key, path) in [
            (RuntimeKind::Runner, "runtimes.runner", runtimes.runner),
            (
                RuntimeKind::Automation,
                "runtimes.automation",
                runtimes.automation,
            ),
        ] {
            let Some(path) = path else { continue };
            let name = set_runtime_file_name(kind);
            let copied = checked_path(checkout, key, false, &path)
                .map_err(CopyStop::Problem)
                .and_then(|source| {
                    copy_file(&source, &staging.join(RUNTIME_DIR).join(name), &mut budget)
                });
            match copied {
                Ok(()) => {}
                Err(CopyStop::Problem(problem)) => problems.push(problem),
                Err(CopyStop::Limit(problem)) => {
                    problems.push(problem);
                    return Err(problems);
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
    checked_path(checkout, kind.key(), kind.is_folder(), path)
}

/// The canonical path of `path` of the checkout, checked: inside the
/// checkout and outside `.git`, a folder when `is_folder` and a file
/// otherwise. A problem names it as `<key>: '<path>' …`.
fn checked_path(
    checkout: &Path,
    key: &str,
    is_folder: bool,
    path: &str,
) -> Result<PathBuf, String> {
    let source = checkout
        .join(path)
        .canonicalize()
        .map_err(|_| format!("{key}: '{path}' is not in the repository"))?;
    if !is_inside_checkout(checkout, &source) {
        return Err(format!("{key}: '{path}' leaves the repository"));
    }
    let metadata = fs::metadata(&source).map_err(|error| format!("{key}: '{path}': {error}"))?;
    match (is_folder, metadata.is_dir(), metadata.is_file()) {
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
    use crate::sets::fetch::FetchError;
    use std::collections::HashMap;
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
            let error = FetchError::Failed(reason.to_string());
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
            target: &Path,
        ) -> Result<String, FetchError> {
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
            let scratch = Scratch::new();
            let fetcher = Arc::new(FakeFetcher::default());
            let sync = SetSync::new(scratch.0.join("catalog"), fetcher.clone());
            Self {
                scratch,
                fetcher,
                sync,
            }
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
            local_files: Default::default(),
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
    fn a_sync_copies_the_listed_items() {
        let fx = Fixture::new();
        fx.fetcher.serve(URL, "aaaa1111", &good_files());

        fx.sync.sync_one(&team(None), now()).unwrap();

        assert_eq!(
            fx.copy("team/workflows/review.yaml").unwrap(),
            "name: review\n"
        );
        assert_eq!(
            fx.copy("team/automations/ci-green/check.sh").unwrap(),
            "#!/bin/sh\n"
        );
        assert_eq!(fx.commit("team").as_deref(), Some("aaaa1111"));
        assert!(fx.fetch_dir_is_empty());
    }

    const RUNTIMES_SET_FILE: &str = "name: Team tools\n\
                                     workflows: [flows/review.yaml]\n\
                                     automations: [auto/ci-green]\n\
                                     runtimes: {runner: sub/r.yaml, automation: sub/a.yaml}\n";

    fn files_with_set_file(set_file: &'static str) -> Vec<(&'static str, &'static str)> {
        let mut files = good_files();
        files[0] = ("narsor-set.yaml", set_file);
        files
    }

    #[test]
    fn a_sync_copies_the_runtime_files_named_in_the_set_file_and_ignores_fixed_paths() {
        let fx = Fixture::new();
        let mut files = files_with_set_file(RUNTIMES_SET_FILE);
        files.push(("sub/r.yaml", "base: debian\n"));
        files.push(("sub/a.yaml", "base: alpine\n"));
        fx.fetcher.serve(URL, "aaaa1111", &files);

        fx.sync.sync_one(&team(None), now()).unwrap();

        assert_eq!(
            fx.copy("team/runtime/runner.yaml").as_deref(),
            Some("base: debian\n")
        );
        assert_eq!(
            fx.copy("team/runtime/automations.yaml").as_deref(),
            Some("base: alpine\n")
        );

        let mut fixed = good_files();
        fixed.push(("runtime/runner.yaml", "base: debian\n"));
        fixed.push(("runtime/automations.yaml", "base: alpine\n"));
        fx.fetcher.serve(URL, "bbbb2222", &fixed);
        fx.sync.sync_one(&team(None), now()).unwrap();

        assert_eq!(fx.commit("team").as_deref(), Some("bbbb2222"));
        assert_eq!(fx.copy("team/runtime/runner.yaml"), None);
        assert_eq!(fx.copy("team/runtime/automations.yaml"), None);
    }

    #[test]
    fn two_sets_of_one_repository_get_their_own_runtimes() {
        let fx = Fixture::new();
        fx.fetcher.serve(
            URL,
            "aaaa1111",
            &[
                (
                    "a/set.yaml",
                    "name: A\nruntimes: {runner: a/runtime/r.yaml}\n",
                ),
                ("a/runtime/r.yaml", "base: debian\n"),
                (
                    "b/set.yaml",
                    "name: B\nruntimes: {runner: b/runtime/r.yaml}\n",
                ),
                ("b/runtime/r.yaml", "base: alpine\n"),
            ],
        );

        for (prefix, file) in [("a", "a/set.yaml"), ("b", "b/set.yaml")] {
            let set = RegisteredSet {
                prefix: prefix.into(),
                file: file.into(),
                ..team(None)
            };
            fx.sync.sync_one(&set, now()).unwrap();
        }

        assert_eq!(
            fx.copy("a/runtime/runner.yaml").as_deref(),
            Some("base: debian\n")
        );
        assert_eq!(
            fx.copy("b/runtime/runner.yaml").as_deref(),
            Some("base: alpine\n")
        );
    }

    #[test]
    fn a_set_file_with_only_a_runner_runtime_copies_only_it() {
        let fx = Fixture::new();
        let mut files = files_with_set_file(
            "name: Team tools\nworkflows: [flows/review.yaml]\nruntimes: {runner: r.yaml}\n",
        );
        files.push(("r.yaml", "base: debian\n"));
        fx.fetcher.serve(URL, "aaaa1111", &files);

        fx.sync.sync_one(&team(None), now()).unwrap();

        assert!(fx.copy("team/runtime/runner.yaml").is_some());
        assert_eq!(fx.copy("team/runtime/automations.yaml"), None);
    }

    #[test]
    fn a_named_runtime_path_that_is_missing_a_folder_or_leaves_the_repository_is_a_set_problem() {
        let cases: [(&[(&str, &str)], &str); 3] = [
            (
                &[("sub/a.yaml", "x")],
                "runtimes.runner: 'sub/r.yaml' is not in the repository",
            ),
            (
                &[("sub/r.yaml/x", "x"), ("sub/a.yaml", "x")],
                "runtimes.runner: 'sub/r.yaml' is not a file",
            ),
            (
                &[("sub/r.yaml", "x"), ("sub/a.yaml", "->/etc/hostname")],
                "runtimes.automation: 'sub/a.yaml' leaves the repository",
            ),
        ];
        for (files, expected) in cases {
            let fx = Fixture::new();
            fx.fetcher.serve(URL, "aaaa1111", &good_files());
            fx.sync.sync_one(&team(None), now()).unwrap();
            let mut served = files_with_set_file(RUNTIMES_SET_FILE);
            served.extend_from_slice(files);
            fx.fetcher.serve(URL, "bbbb2222", &served);

            let problems = fx.sync.sync_one(&team(None), now()).unwrap_err();

            assert_eq!(problems, [expected], "{expected}");
            assert_eq!(fx.commit("team").as_deref(), Some("aaaa1111"));
        }
    }

    #[test]
    fn a_broken_set_file_keeps_the_previous_copy() {
        let fx = Fixture::new();
        fx.fetcher.serve(URL, "aaaa1111", &good_files());
        fx.sync.sync_one(&team(None), now()).unwrap();
        fx.fetcher
            .serve(URL, "bbbb2222", &[("narsor-set.yaml", "name: [broken")]);

        let problems = fx.sync.sync_one(&team(None), now()).unwrap_err();

        assert_eq!(fx.commit("team").as_deref(), Some("aaaa1111"));
        assert_eq!(
            fx.copy("team/workflows/review.yaml").unwrap(),
            "name: review\n"
        );
        assert!(
            problems[0].contains("set file 'narsor-set.yaml'"),
            "{problems:?}"
        );
        assert!(fx.fetch_dir_is_empty());
    }

    #[test]
    fn the_problem_of_a_failed_fetch_has_no_credentials() {
        let fx = Fixture::new();
        let mut set = team(None);
        set.url = "https://bot:s3cr3t@git.example.com/a.git".into();
        fx.fetcher.fail(
            &set.url,
            &format!("fatal: could not read from '{}': access refused", set.url),
        );

        let problem = fx.sync.sync_one(&set, now()).unwrap_err().join("\n");

        assert_eq!(fx.commit("team"), None);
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
            fx.sync.sync_one(&team(None), now()).unwrap();
            let set_file = format!("name: Team\n{listing}\n");
            let mut served = vec![("narsor-set.yaml", set_file.as_str())];
            served.extend_from_slice(files);
            fx.fetcher.serve(URL, "bbbb2222", &served);

            let problems = fx.sync.sync_one(&team(None), now()).unwrap_err();

            assert!(
                problems.iter().any(|p| p.contains(expected)),
                "{listing}: {problems:?}"
            );
            assert_eq!(fx.commit("team").as_deref(), Some("aaaa1111"), "{listing}");
        }
    }

    #[test]
    fn items_that_are_no_longer_listed_are_removed() {
        let fx = Fixture::new();
        fx.fetcher.serve(URL, "aaaa1111", &good_files());
        fx.sync.sync_one(&team(None), now()).unwrap();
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

        fx.sync.sync_one(&team(None), now()).unwrap();

        assert_eq!(fx.copy("team/workflows/review.yaml"), None);
        assert!(fx.copy("team/automations/ci-green/check.sh").is_some());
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
            fx.sync.sync_one(&team(None), now()).unwrap();
            let mut registered = team(None);
            if case == "moved" {
                registered.url = other_url.into();
                fx.fetcher.fail(other_url, "access refused");
            } else {
                fs::write(fx.scratch.0.join("catalog/sets/team/set.json"), "{").unwrap();
                fx.fetcher.fail(URL, "access refused");
            }

            let problems = fx.sync.sync_one(&registered, now()).unwrap_err();

            assert_eq!(fx.copy("team/workflows/review.yaml"), None, "{case}");
            assert!(
                problems.iter().any(|p| p.contains("access refused")),
                "{case}: {problems:?}"
            );
        }
    }

    #[test]
    fn a_refused_swap_leaves_no_staging_generation() {
        let fx = Fixture::new();
        fx.fetcher.serve(URL, "aaaa1111", &good_files());
        let plain = fx.scratch.0.join("catalog/sets/team");
        fs::create_dir_all(&plain).unwrap();

        let problems = fx.sync.sync_one(&team(None), now()).unwrap_err();

        assert!(
            problems.iter().any(|p| p.contains("could not swap")),
            "{problems:?}"
        );
        let generations = fx.scratch.0.join("catalog/sets/.generations/team");
        let leftovers: Vec<_> = fs::read_dir(&generations)
            .map(|entries| entries.flatten().map(|entry| entry.file_name()).collect())
            .unwrap_or_default();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        assert!(plain.is_dir());
    }

    #[test]
    fn a_registration_file_in_another_shape_has_no_usable_set() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "list form",
                "sets:\n  - {prefix: team, url: u, file: f.yaml}\n",
                "catalog-sets.yaml:",
            ),
            (
                "repeated key",
                "sets:\n  ops: {url: u, file: f.yaml}\n  ops: {url: v, file: f.yaml}\n",
                "ops",
            ),
            (
                "prefix field",
                "sets:\n  team: {prefix: team, url: u, file: f.yaml}\n",
                "unknown field `prefix`",
            ),
        ];
        for (name, text, expected) in cases {
            let read = ReadRegistrations::parse(text);
            assert!(read.entries.is_empty(), "{name}");
            assert_eq!(read.usable().count(), 0, "{name}");
            assert_eq!(read.problems.len(), 1, "{name}: {:?}", read.problems);
            assert!(
                read.problems[0].contains(expected),
                "{name}: {:?}",
                read.problems
            );
            assert!(read.problems[0].starts_with("catalog-sets.yaml:"), "{name}");
        }
    }

    #[test]
    fn a_bad_key_leaves_the_other_sets_usable() {
        let read = ReadRegistrations::parse(concat!(
            "sets:\n",
            "  zeta: {url: u, file: f.yaml}\n",
            "  Team: {url: u, file: f.yaml}\n",
            "  alpha: {url: u, file: f.yaml}\n",
        ));

        let usable: Vec<&str> = read.usable().map(|set| set.prefix.as_str()).collect();
        assert_eq!(usable, ["zeta", "alpha"]);
        assert_eq!(read.problems.len(), 1, "{:?}", read.problems);
        assert!(read.problems[0].starts_with("sets.Team:"));
        assert!(!read.entries[1].problems.is_empty());
    }
}
