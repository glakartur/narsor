//! The local copies of the shared catalog sets, one generation at a time.
//!
//! ```text
//! {catalog}/sets/<prefix>                          -> .generations/<prefix>/<generation>
//! {catalog}/sets/.generations/<prefix>/<generation>/   workflows/ automations/ ... set.json
//! {catalog}/sets/.generations/<prefix>/.staging-<generation>/   a generation being built
//! {catalog}/sets/.staging-<prefix>-<nanos>         the new link before its rename
//! {catalog}/sets/.fetch/                           temporary fetch folders
//! ```
//!
//! A generation is named `<commit12>-<unix-nanos>`. An update builds the
//! new generation under a staging name, renames it to its final name, makes
//! a new link with a temporary name and renames that link over
//! `sets/<prefix>`. `rename(2)` is atomic, so a reader sees either the old
//! generation or the new one at the same path, never a mixture.
//!
//! The link target is relative, so the store still works when the catalog
//! root is moved or mounted at another path.
//!
//! The current and the previous generation are kept: a file that a reader
//! opened before the swap stays readable. Older generations are deleted by
//! [`SetStore::prune`].
//!
//! A reader that reads several files of one set in one load resolves the
//! link once ([`SetStore::resolve`]) and reads every file from the resolved
//! generation, so one load never mixes two generations.
//!
//! Narsor deletes only what it made: links in `sets/`, and entries under
//! `.generations/`, `.fetch/` and the staging names. A plain folder at
//! `sets/<prefix>` is left alone and reported.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use narsor_shared::git::repository_address;

use crate::domain::catalog_set::{set_prefix_problem, RegisteredSet, SetItemKind};
use crate::persistence::atomic::{remove_file_if_exists, sync_parent_dir};
use crate::persistence::{read_json, write_json_atomic, CatalogPaths, PersistenceError};

/// The folder of all generations, inside `sets/`.
pub const GENERATIONS_DIR: &str = ".generations";

/// The folder of temporary fetch folders, inside `sets/`.
pub const FETCH_DIR: &str = ".fetch";

/// The metadata file of a generation.
pub const SET_META_FILE: &str = "set.json";

/// The name prefix of a staging generation and of a temporary link.
const STAGING_PREFIX: &str = ".staging-";

/// The number of commit characters in a generation name.
const COMMIT_CHARS: usize = 12;

/// Result alias for every fallible set store operation.
pub type Result<T> = std::result::Result<T, SetStoreError>;

/// Errors of the set store.
#[derive(Debug, Error)]
pub enum SetStoreError {
    /// The prefix is not a valid set prefix.
    #[error("'{prefix}' is not a valid set prefix: {problem}")]
    InvalidPrefix {
        /// The refused prefix.
        prefix: String,
        /// Why it is refused.
        problem: String,
    },

    /// `sets/<prefix>` is not a symbolic link, so Narsor did not make it
    /// and does not change or delete it.
    #[error("'{path}' is not a link that Narsor made; it is left unchanged")]
    NotALink {
        /// The entry that blocks the operation.
        path: PathBuf,
    },

    /// A filesystem operation failed.
    #[error("I/O error on '{path}': {source}")]
    Io {
        /// The path the operation was performed on.
        path: PathBuf,
        /// The underlying OS error.
        #[source]
        source: io::Error,
    },

    /// `set.json` could not be read or written.
    #[error(transparent)]
    Storage(#[from] PersistenceError),
}

impl SetStoreError {
    fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

/// The metadata of one generation, kept in its `set.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetMeta {
    /// The display name from the set file.
    pub name: String,
    /// The description from the set file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The repository the set was fetched from, without credentials.
    pub url: String,
    /// The registered ref; `None` means the default branch.
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    /// The commit that was fetched.
    pub commit: String,
    /// When the set was fetched.
    pub fetched_at: DateTime<Utc>,
}

impl SetMeta {
    /// Whether the copy came from the repository that `set` names now.
    pub fn is_of_repository(&self, set: &RegisteredSet) -> bool {
        self.url == repository_address(&set.url)
    }
}

/// A generation that is being built. The caller copies `workflows/`,
/// `automations/`, `queues/`, `repositories/` and `components/` into
/// [`path`](Self::path), then passes it to [`SetStore::commit`].
///
/// A staging generation that is never committed does not change the current
/// copy, and [`SetStore::prune`] or [`SetStore::sweep`] deletes it.
#[derive(Debug)]
pub struct StagingGeneration {
    prefix: String,
    generation: String,
    path: PathBuf,
}

impl StagingGeneration {
    /// The folder to copy the set items into.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The entries of `sets/`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SetEntries {
    /// The prefixes that have a link, sorted.
    pub prefixes: Vec<String>,
    /// Entries that are not links and do not start with `.`. Narsor did not
    /// make them and leaves them alone, sorted.
    pub not_links: Vec<PathBuf>,
}

/// The local copies of the shared catalog sets under `{catalog}/sets/`.
#[derive(Debug, Clone)]
pub struct SetStore {
    sets_dir: PathBuf,
}

impl SetStore {
    /// A store under the catalog root `catalog_root`.
    pub fn new(catalog_root: impl Into<PathBuf>) -> Self {
        Self {
            sets_dir: CatalogPaths::new(catalog_root).sets_dir(),
        }
    }

    /// `{catalog}/sets/`.
    pub fn sets_dir(&self) -> &Path {
        &self.sets_dir
    }

    /// `{catalog}/sets/.fetch/`: the folder of temporary fetch folders.
    /// [`prefixes`](Self::prefixes) skips it and [`sweep`](Self::sweep)
    /// empties it.
    pub fn fetch_dir(&self) -> PathBuf {
        self.sets_dir.join(FETCH_DIR)
    }

    /// Makes a new, empty temporary fetch folder for `prefix` under
    /// [`fetch_dir`](Self::fetch_dir). The caller deletes it when the fetch
    /// is done; [`sweep`](Self::sweep) deletes what a stopped run left.
    pub fn new_fetch_dir(&self, prefix: &str) -> Result<PathBuf> {
        check_prefix(prefix)?;
        let parent = self.fetch_dir();
        create_dir_all(&parent)?;
        let path = parent.join(format!("{prefix}-{}", unix_nanos()));
        fs::create_dir(&path).map_err(|source| SetStoreError::io(&path, source))?;
        Ok(path)
    }

    /// Starts a new generation of `prefix` for `commit`.
    pub fn begin(&self, prefix: &str, commit: &str) -> Result<StagingGeneration> {
        check_prefix(prefix)?;
        let short: String = commit
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(COMMIT_CHARS)
            .collect();
        let short = if short.is_empty() {
            "unknown".to_owned()
        } else {
            short
        };
        let generation = format!("{short}-{}", unix_nanos());
        let parent = self.generations_dir(prefix);
        create_dir_all(&parent)?;
        let path = parent.join(format!("{STAGING_PREFIX}{generation}"));
        fs::create_dir(&path).map_err(|source| SetStoreError::io(&path, source))?;
        Ok(StagingGeneration {
            prefix: prefix.to_owned(),
            generation,
            path,
        })
    }

    /// Writes `set.json` into `staging` and makes it the current generation
    /// of its prefix with one atomic rename. Returns the folder of the new
    /// generation.
    ///
    /// Refused with [`SetStoreError::NotALink`] when `sets/<prefix>` exists
    /// and is not a link. On every error the new generation is deleted and
    /// the current one stays.
    pub fn commit(&self, staging: StagingGeneration, meta: &SetMeta) -> Result<PathBuf> {
        let generation_dir = self
            .generations_dir(&staging.prefix)
            .join(&staging.generation);
        let result = self.swap_in(&staging, &generation_dir, meta);
        if result.is_err() {
            // Before the rename the staging folder is still there; after it,
            // the new generation is, and no link points at it.
            if staging.path.exists() {
                let _ = fs::remove_dir_all(&staging.path);
            } else {
                let _ = fs::remove_dir_all(&generation_dir);
            }
        }
        result.map(|()| generation_dir)
    }

    fn swap_in(
        &self,
        staging: &StagingGeneration,
        generation_dir: &Path,
        meta: &SetMeta,
    ) -> Result<()> {
        let link = self.link_path(&staging.prefix);
        if !is_link_or_missing(&link)? {
            return Err(SetStoreError::NotALink { path: link });
        }

        write_json_atomic(&staging.path.join(SET_META_FILE), meta)?;
        fs::rename(&staging.path, generation_dir)
            .map_err(|source| SetStoreError::io(generation_dir, source))?;

        let temporary = self.sets_dir.join(format!(
            "{STAGING_PREFIX}{}-{}",
            staging.prefix,
            unix_nanos()
        ));
        let target = Path::new(GENERATIONS_DIR)
            .join(&staging.prefix)
            .join(&staging.generation);
        make_link(&target, &temporary).map_err(|source| SetStoreError::io(&temporary, source))?;
        fs::rename(&temporary, &link).map_err(|source| {
            let _ = fs::remove_file(&temporary);
            SetStoreError::io(&link, source)
        })?;
        sync_parent_dir(&link);
        Ok(())
    }

    /// The metadata of the current generation of `prefix`; `None` when the
    /// prefix has no link.
    pub fn current(&self, prefix: &str) -> Result<Option<SetMeta>> {
        let Some(generation_dir) = self.resolve(prefix)? else {
            return Ok(None);
        };
        Ok(Some(read_json(&generation_dir.join(SET_META_FILE))?))
    }

    /// The folder of the current generation of `prefix`, read from the link
    /// once. `None` when the prefix has no link, the entry is not a link, or
    /// the link points at nothing.
    pub fn resolve(&self, prefix: &str) -> Result<Option<PathBuf>> {
        check_prefix(prefix)?;
        let Some(target) = self.link_target(prefix)? else {
            return Ok(None);
        };
        let resolved = self.sets_dir.join(target);
        Ok(resolved.is_dir().then_some(resolved))
    }

    /// The entries of `sets/`. Names that start with `.` are skipped.
    pub fn prefixes(&self) -> Result<SetEntries> {
        let mut entries = SetEntries::default();
        for entry in read_dir_or_empty(&self.sets_dir)? {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let file_type = entry
                .file_type()
                .map_err(|source| SetStoreError::io(entry.path(), source))?;
            if file_type.is_symlink() {
                entries.prefixes.push(name);
            } else {
                entries.not_links.push(entry.path());
            }
        }
        entries.prefixes.sort();
        entries.not_links.sort();
        Ok(entries)
    }

    /// Removes the link of `prefix`, all its generations and its staging
    /// entries. Refused with [`SetStoreError::NotALink`], and nothing is
    /// removed, when `sets/<prefix>` is not a link.
    pub fn remove(&self, prefix: &str) -> Result<()> {
        check_prefix(prefix)?;
        let link = self.link_path(prefix);
        if !is_link_or_missing(&link)? {
            return Err(SetStoreError::NotALink { path: link });
        }
        remove_file_if_exists(&link)?;
        self.remove_staging_links(prefix)?;
        remove_dir_all_if_exists(&self.generations_dir(prefix))?;
        sync_parent_dir(&link);
        Ok(())
    }

    /// Keeps the current and the previous generation of `prefix` (the most
    /// recent other one) and deletes the other generations, the staging
    /// generations and the temporary links of `prefix`.
    pub fn prune(&self, prefix: &str) -> Result<()> {
        check_prefix(prefix)?;
        let current = self.link_target(prefix)?.and_then(|target| {
            target
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        });

        let mut others: Vec<(u128, PathBuf)> = Vec::new();
        for entry in read_dir_or_empty(&self.generations_dir(prefix))? {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(STAGING_PREFIX) {
                remove_dir_all_if_exists(&entry.path())?;
            } else if current.as_deref() == Some(name.as_str()) {
                continue;
            } else if let Some(nanos) = generation_nanos(&name) {
                others.push((nanos, entry.path()));
            }
        }
        others.sort_by_key(|(nanos, _)| std::cmp::Reverse(*nanos));
        for (_, path) in others.into_iter().skip(1) {
            remove_dir_all_if_exists(&path)?;
        }
        self.remove_staging_links(prefix)
    }

    /// Deletes what a stopped run left behind for every prefix: staging
    /// generations, temporary links and temporary fetch folders. Called at
    /// the start of the sync loop.
    pub fn sweep(&self) -> Result<()> {
        for entry in read_dir_or_empty(&self.sets_dir)? {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_link = entry
                .file_type()
                .map_err(|source| SetStoreError::io(entry.path(), source))?
                .is_symlink();
            if name.starts_with(STAGING_PREFIX) && is_link {
                remove_file_if_exists(&entry.path())?;
            }
        }
        for prefix_dir in read_dir_or_empty(&self.sets_dir.join(GENERATIONS_DIR))? {
            for entry in read_dir_or_empty(&prefix_dir.path())? {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(STAGING_PREFIX)
                {
                    remove_dir_all_if_exists(&entry.path())?;
                }
            }
        }
        remove_dir_all_if_exists(&self.fetch_dir())
    }

    fn link_path(&self, prefix: &str) -> PathBuf {
        self.sets_dir.join(prefix)
    }

    fn generations_dir(&self, prefix: &str) -> PathBuf {
        self.sets_dir.join(GENERATIONS_DIR).join(prefix)
    }

    /// The target of `sets/<prefix>`; `None` when it is missing or not a link.
    fn link_target(&self, prefix: &str) -> Result<Option<PathBuf>> {
        let link = self.link_path(prefix);
        if !is_link(&link)? {
            return Ok(None);
        }
        let target = fs::read_link(&link).map_err(|source| SetStoreError::io(&link, source))?;
        Ok(Some(target))
    }

    /// Removes the temporary links `.staging-<prefix>-<nanos>` of `prefix`.
    fn remove_staging_links(&self, prefix: &str) -> Result<()> {
        for entry in read_dir_or_empty(&self.sets_dir)? {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some((owner, nanos)) = name
                .strip_prefix(STAGING_PREFIX)
                .and_then(|rest| rest.rsplit_once('-'))
            else {
                continue;
            };
            if owner == prefix && is_digits(nanos) && is_link(&entry.path())? {
                remove_file_if_exists(&entry.path())?;
            }
        }
        Ok(())
    }
}

/// The names under `sets_dir` that are valid set prefixes, sorted: the
/// set copies a reader looks into. A link and a plain folder both count, so
/// a hand-made copy is read like a fetched one. An unreadable or missing
/// `sets_dir` has none.
pub fn set_prefixes(sets_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(sets_dir) else {
        return Vec::new();
    };
    let mut prefixes: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|prefix| set_prefix_problem(prefix).is_none())
        .collect();
    prefixes.sort();
    prefixes
}

/// Whether the catalogue at `catalog` has the file item `name` of `kind`
/// (`<kind>/<name>.yaml` or `.yml`): the local one for `set` `None`, else
/// the one in the copy of that set. A folder kind (automations,
/// components), an invalid prefix and a name that is not one plain file
/// name are never found.
pub fn has_file_item(catalog: &Path, set: Option<&str>, kind: SetItemKind, name: &str) -> bool {
    if kind.is_folder()
        || set.is_some_and(|prefix| set_prefix_problem(prefix).is_some())
        || name.is_empty()
        || name.starts_with('.')
        || name.contains(['/', '\\'])
    {
        return false;
    }
    let paths = CatalogPaths::new(catalog);
    let dir = match set {
        Some(prefix) => paths.sets_dir().join(prefix),
        None => catalog.to_path_buf(),
    }
    .join(kind.key());
    ["yaml", "yml"]
        .iter()
        .any(|extension| dir.join(format!("{name}.{extension}")).is_file())
}

fn check_prefix(prefix: &str) -> Result<()> {
    match set_prefix_problem(prefix) {
        Some(problem) => Err(SetStoreError::InvalidPrefix {
            prefix: prefix.to_owned(),
            problem,
        }),
        None => Ok(()),
    }
}

/// The nanos of a generation name `<commit12>-<unix-nanos>`; `None` for a
/// name the store did not make.
fn generation_nanos(name: &str) -> Option<u128> {
    let (commit, nanos) = name.rsplit_once('-')?;
    if commit.is_empty() || !commit.bytes().all(|b| b.is_ascii_alphanumeric()) || !is_digits(nanos)
    {
        return None;
    }
    nanos.parse().ok()
}

fn is_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default()
}

fn is_link(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.file_type().is_symlink()),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(false),
        Err(source) => Err(SetStoreError::io(path, source)),
    }
}

fn is_link_or_missing(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.file_type().is_symlink()),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(true),
        Err(source) => Err(SetStoreError::io(path, source)),
    }
}

fn read_dir_or_empty(dir: &Path) -> Result<Vec<fs::DirEntry>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(SetStoreError::io(dir, source)),
    };
    entries
        .map(|entry| entry.map_err(|source| SetStoreError::io(dir, source)))
        .collect()
}

fn create_dir_all(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).map_err(|source| SetStoreError::io(dir, source))
}

fn remove_dir_all_if_exists(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Err(source) if source.kind() != ErrorKind::NotFound => Err(SetStoreError::io(path, source)),
        _ => Ok(()),
    }
}

#[cfg(unix)]
fn make_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn make_link(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(
        ErrorKind::Unsupported,
        "shared catalog sets need symbolic links, which Narsor supports on Linux and macOS",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Read;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("narsor-set-store-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn meta(commit: &str) -> SetMeta {
        SetMeta {
            name: "Team tools".into(),
            description: None,
            url: "https://git.example.com/team/catalog.git".into(),
            git_ref: Some("main".into()),
            commit: commit.into(),
            fetched_at: Utc::now(),
        }
    }

    /// Commits a generation of `prefix` whose `workflows/x.yaml` holds `content`.
    fn commit_generation(store: &SetStore, prefix: &str, commit: &str, content: &str) -> PathBuf {
        let staging = store.begin(prefix, commit).unwrap();
        fs::create_dir_all(staging.path().join("workflows")).unwrap();
        fs::write(staging.path().join("workflows/x.yaml"), content).unwrap();
        store.commit(staging, &meta(commit)).unwrap()
    }

    #[test]
    fn a_commit_swaps_the_set_at_the_same_path_and_keeps_the_previous_generation() {
        let scratch = Scratch::new();
        let store = SetStore::new(&scratch.0);
        let visible = store.sets_dir().join("team/workflows/x.yaml");

        let a = commit_generation(&store, "team", "aaaaaaaaaaaaaaaa", "A");
        assert_eq!(fs::read_to_string(&visible).unwrap(), "A");
        let mut opened_from_a = fs::File::open(&visible).unwrap();
        let resolved_a = store.resolve("team").unwrap().unwrap();

        let b = commit_generation(&store, "team", "bbbbbbbbbbbbbbbb", "B");
        store.prune("team").unwrap();

        assert_eq!(fs::read_to_string(&visible).unwrap(), "B");
        assert_eq!(
            store.current("team").unwrap().unwrap().commit,
            "bbbbbbbbbbbbbbbb"
        );
        let mut old = String::new();
        opened_from_a.read_to_string(&mut old).unwrap();
        assert_eq!(old, "A");
        assert_eq!(
            fs::read_to_string(resolved_a.join("workflows/x.yaml")).unwrap(),
            "A"
        );

        commit_generation(&store, "team", "cccccccccccccccc", "C");
        store.prune("team").unwrap();

        assert!(
            !a.exists(),
            "the generation before the previous one is deleted"
        );
        assert!(b.exists(), "the previous generation is kept");
        assert_eq!(fs::read_to_string(&visible).unwrap(), "C");
    }

    #[test]
    fn a_begun_but_uncommitted_generation_keeps_the_current_copy_and_is_pruned() {
        let scratch = Scratch::new();
        let store = SetStore::new(&scratch.0);
        commit_generation(&store, "team", "aaaaaaaaaaaa", "A");

        let failed = store.begin("team", "bbbbbbbbbbbb").unwrap();
        fs::create_dir_all(failed.path().join("workflows")).unwrap();
        fs::write(failed.path().join("workflows/x.yaml"), "B").unwrap();
        let failed_path = failed.path().to_path_buf();
        drop(failed);

        assert_eq!(
            store.current("team").unwrap().unwrap().commit,
            "aaaaaaaaaaaa"
        );
        store.prune("team").unwrap();
        assert!(!failed_path.exists());
        assert_eq!(
            fs::read_to_string(store.sets_dir().join("team/workflows/x.yaml")).unwrap(),
            "A"
        );
    }

    #[test]
    fn remove_deletes_the_link_and_generations_but_never_a_plain_folder() {
        let scratch = Scratch::new();
        let store = SetStore::new(&scratch.0);
        commit_generation(&store, "team", "aaaaaaaaaaaa", "A");
        commit_generation(&store, "team", "bbbbbbbbbbbb", "B");
        let plain = store.sets_dir().join("other");
        fs::create_dir_all(plain.join("workflows")).unwrap();

        store.remove("team").unwrap();
        let refused = store.remove("other");

        assert!(fs::symlink_metadata(store.sets_dir().join("team")).is_err());
        assert!(!store.sets_dir().join(GENERATIONS_DIR).join("team").exists());
        assert!(matches!(refused, Err(SetStoreError::NotALink { .. })));
        assert!(plain.join("workflows").is_dir());
    }

    #[test]
    fn prefixes_lists_links_skips_dot_entries_and_reports_plain_folders() {
        let scratch = Scratch::new();
        let store = SetStore::new(&scratch.0);
        commit_generation(&store, "team", "aaaaaaaaaaaa", "A");
        std::os::unix::fs::symlink(
            ".generations/team",
            store.sets_dir().join(".staging-team-123"),
        )
        .unwrap();
        store.new_fetch_dir("team").unwrap();
        fs::create_dir_all(store.sets_dir().join("other")).unwrap();

        let entries = store.prefixes().unwrap();

        assert_eq!(entries.prefixes, vec!["team".to_owned()]);
        assert_eq!(entries.not_links, vec![store.sets_dir().join("other")]);
    }

    #[test]
    fn sweep_deletes_leftovers_of_a_stopped_run_and_keeps_the_current_copy() {
        let scratch = Scratch::new();
        let store = SetStore::new(&scratch.0);
        commit_generation(&store, "team", "aaaaaaaaaaaa", "A");
        let staging = store.begin("team", "bbbbbbbbbbbb").unwrap();
        let fetch = store.new_fetch_dir("team").unwrap();
        let temporary_link = store.sets_dir().join(".staging-team-123");
        std::os::unix::fs::symlink(".generations/team", &temporary_link).unwrap();

        store.sweep().unwrap();

        assert!(!staging.path().exists());
        assert!(!fetch.exists());
        assert!(fs::symlink_metadata(&temporary_link).is_err());
        assert_eq!(
            store.current("team").unwrap().unwrap().commit,
            "aaaaaaaaaaaa"
        );
    }
}
