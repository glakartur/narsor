//! The strict check of a complete catalogue: the owner's folder with the
//! copies of its sets, as it will be approved and activated.
//!
//! The loaders of a running instance are tolerant: they skip a bad file so
//! that the others keep working, and give a name that they do not find back
//! as written. Before an approval both are errors. [`validate`] uses the same
//! loaders and adds what they leave open.
//!
//! The directory is one that a client staged or that a server received. It
//! has plain files only: the live catalogue of an older server, where a set is
//! a link to a generation folder, does not pass.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use narsor_protocol::controller::{
    CatalogueProblem, CatalogueProblemItem, RuntimeKey, MAX_CATALOGUE_BYTES,
};
use narsor_shared::catalog_paths::{
    CatalogPaths, CATALOG_SETS_FILE, COMPONENTS_DIR, COMPONENT_FILE, REPOSITORIES_DIR, RUNTIME_DIR,
    SETS_DIR,
};
use narsor_shared::git::{has_login, repository_address};

use crate::automations::{set_secret_problem, AutomationCatalog};
use crate::domain::catalog_set::{split_qualified, RegisteredSet, SetItemKind};
use crate::domain::runtime_catalog::{
    check_component, check_runtime, component_name_problem, old_format_problem, RuntimeError,
};
use crate::domain::{ActionConfig, RepositorySource, WorkflowDefinition};
use crate::layout::{place_of, CatalogItem, CatalogSource, ItemKind};
use crate::persistence::read_json;
use crate::profiles::CatalogReader;
use crate::registry::RepositoryRegistry;
use crate::sets::store::SET_META_FILE;
use crate::sets::sync::{MAX_SET_BYTES, MAX_SET_FILES};
use crate::sets::{has_file_item, ReadRegistrations, SetMeta};
use crate::workflows::WorkflowResolver;

/// One reason why a catalogue cannot be approved.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ValidationProblem {
    /// The file or folder, relative to the catalogue, with `/` between its
    /// parts.
    pub file: String,
    /// Where it comes from.
    pub source: CatalogSource,
    /// The item it belongs to, if it belongs to one.
    pub item: Option<CatalogItem>,
    /// What is wrong. It can hold text of the file, so a client must make it
    /// safe before it shows it.
    pub reason: String,
}

impl ValidationProblem {
    /// A problem of `file`, with the source and the item that its path names.
    pub fn of_file(file: &str, reason: impl ToString) -> Self {
        Self {
            file: file.to_string(),
            source: CatalogSource::of(file),
            item: place_of(file).ok().and_then(|place| place.item),
            reason: reason.to_string(),
        }
    }
}

impl From<ValidationProblem> for CatalogueProblem {
    fn from(problem: ValidationProblem) -> Self {
        Self {
            file: problem.file,
            set: match problem.source {
                CatalogSource::Own => None,
                CatalogSource::Set(prefix) => Some(prefix),
            },
            item: problem.item.map(|item| CatalogueProblemItem {
                kind: item.kind.noun().to_string(),
                name: item.name,
            }),
            reason: problem.reason,
        }
    }
}

impl fmt::Display for ValidationProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}): {}", self.file, self.source, self.reason)
    }
}

/// The largest file that a loader opens. A set may have this size in total,
/// so no set within its limits has a larger one.
const MAX_FILE_BYTES: u64 = MAX_SET_BYTES;

/// Every problem with the catalogue in `dir`, by file; empty when it can be
/// approved. Nothing is changed, no script runs and git does not start.
///
/// The content is read only when the walk found nothing that is dangerous to
/// open: a link leads out of the directory, a pipe never answers, and a very
/// large file fills the memory. Then the problems of the walk are the answer.
pub fn validate(dir: &Path) -> Vec<ValidationProblem> {
    let mut check = Check {
        root: dir,
        items: BTreeMap::new(),
        sets: BTreeMap::new(),
        bytes: 0,
        refused: Vec::new(),
        is_unsafe_to_read: false,
        problems: Vec::new(),
    };
    check.files();
    if !check.is_unsafe_to_read {
        check.registrations();
        check.workflows();
        check.repositories();
        check.profiles();
        check.automations();
        check.runtimes();
        check.components();
    }
    let mut problems = check.problems;
    // One component is read on its own and for each runtime that names it.
    problems.sort();
    problems.dedup();
    problems
}

/// A version is stored for good and other people can read it.
const LOGIN_IN_ADDRESS: &str = "its address has a user name, a password or a token in it, which \
     an approval would store in the instance: remove the login from the address and name a secret \
     instead";

/// How much a set holds.
#[derive(Default)]
struct SetSize {
    files: usize,
    bytes: u64,
}

struct Check<'a> {
    root: &'a Path,
    /// Every item with its first file.
    items: BTreeMap<CatalogItem, String>,
    /// The set copies, by prefix.
    sets: BTreeMap<String, SetSize>,
    /// The size of all files together.
    bytes: u64,
    /// The paths the walk refused. What a loader says about them is only a
    /// consequence.
    refused: Vec<String>,
    /// Whether the walk found an entry that no loader may open, or did not
    /// look into.
    is_unsafe_to_read: bool,
    problems: Vec<ValidationProblem>,
}

impl Check<'_> {
    /// Adds a problem of `file`, a path relative to the catalogue.
    fn refuse(&mut self, file: &str, reason: impl ToString) {
        let is_consequence = self.refused.iter().any(|refused| {
            file.strip_prefix(refused.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        });
        if !is_consequence {
            self.add(file, CatalogSource::of(file), reason);
        }
    }

    /// The same for a path as a loader gives it, below the catalogue.
    fn refuse_path(&mut self, path: &Path, reason: impl ToString) {
        let file = path
            .strip_prefix(self.root)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned();
        self.refuse(&file, reason);
    }

    fn add(&mut self, file: &str, source: CatalogSource, reason: impl ToString) {
        // The directory is a temporary one, so its own path helps nobody.
        let reason = reason
            .to_string()
            .replace(&format!("{}/", self.root.display()), "");
        self.problems.push(ValidationProblem {
            source,
            ..ValidationProblem::of_file(file, reason)
        });
    }

    /// Refuses a path itself, whatever is in it.
    fn refuse_entry(&mut self, path: String, reason: impl ToString) {
        self.refuse(&path, reason);
        self.refused.push(path);
    }

    /// The same for a path that no loader may open.
    fn refuse_unsafe(&mut self, path: String, reason: impl ToString) {
        self.refuse_entry(path, reason);
        self.is_unsafe_to_read = true;
    }

    /// Walks the directory: only files at paths of the layout, no links, one
    /// file for each item, and the limits of a set and of the catalogue.
    fn files(&mut self) {
        let mut pending = vec![String::new()];
        while let Some(folder) = pending.pop() {
            let entries = std::fs::read_dir(self.root.join(&folder))
                .and_then(|entries| entries.collect::<Result<Vec<_>, _>>());
            let mut entries = match entries {
                Ok(entries) => entries,
                Err(error) => {
                    self.refuse_unsafe(folder, format!("it cannot be read: {error}"));
                    continue;
                }
            };
            // `.yaml` before `.yml`, the order in which the loaders look.
            entries.sort_by_key(std::fs::DirEntry::file_name);
            for entry in entries {
                let name = entry.file_name();
                let shown = name.to_string_lossy();
                let path = if folder.is_empty() {
                    shown.to_string()
                } else {
                    format!("{folder}/{shown}")
                };
                if name.to_str().is_none() {
                    self.refuse_unsafe(path, "the name is not UTF-8");
                    continue;
                }
                match entry.metadata() {
                    Err(error) => {
                        self.refuse_unsafe(path, format!("it cannot be read: {error}"));
                    }
                    Ok(metadata) if metadata.is_dir() => {
                        // Once, not for each file of a repository.
                        if name.eq_ignore_ascii_case(".git") {
                            self.refuse_unsafe(path, "a catalogue may not hold '.git'");
                        } else {
                            pending.push(path);
                        }
                    }
                    Ok(metadata) if metadata.is_file() && metadata.len() > MAX_FILE_BYTES => self
                        .refuse_unsafe(
                            path,
                            format!("it is larger than {} MiB", MAX_FILE_BYTES / (1024 * 1024)),
                        ),
                    Ok(metadata) if metadata.is_file() => {
                        self.bytes += metadata.len();
                        self.file(path, metadata.len());
                    }
                    Ok(_) => self.refuse_unsafe(
                        path,
                        "it is a link or a special file; a catalogue has only files and folders, \
                         and nothing from outside its folder",
                    ),
                }
            }
        }
        if self.bytes > MAX_CATALOGUE_BYTES {
            self.refuse_unsafe(
                ".".to_string(),
                format!(
                    "the catalogue is larger than {} MiB",
                    MAX_CATALOGUE_BYTES / (1024 * 1024)
                ),
            );
        }
        let too_large: Vec<(String, String)> = self
            .sets
            .iter()
            .filter_map(|(prefix, size)| {
                let reason = if size.files > MAX_SET_FILES {
                    format!("the set has more than {MAX_SET_FILES} files")
                } else if size.bytes > MAX_SET_BYTES {
                    format!(
                        "the set is larger than {} MiB",
                        MAX_SET_BYTES / (1024 * 1024)
                    )
                } else {
                    return None;
                };
                Some((format!("{SETS_DIR}/{prefix}"), reason))
            })
            .collect();
        for (file, reason) in too_large {
            self.refuse_unsafe(file, reason);
        }
    }

    fn file(&mut self, path: String, bytes: u64) {
        let place = match place_of(&path) {
            Ok(place) => place,
            Err(problem) => return self.refuse_entry(path, problem),
        };
        if let CatalogSource::Set(prefix) = &place.source {
            let size = self.sets.entry(prefix.clone()).or_default();
            // The limits are for the files of the set. The fetch adds the
            // metadata, which belongs to no item.
            if place.item.is_some() {
                size.files += 1;
                size.bytes += bytes;
            }
        }
        let Some(item) = place.item else { return };
        match self.items.get(&item) {
            None => {
                self.items.insert(item, path);
            }
            // A second `.yml` beside a `.yaml` is never read. The loader of
            // the queues says so itself.
            Some(first)
                if matches!(
                    item.kind,
                    ItemKind::Workflow | ItemKind::Repository | ItemKind::Profile
                ) =>
            {
                let reason = format!("'{first}' already defines {item}");
                self.refuse(&path, reason);
            }
            Some(_) => {}
        }
    }

    /// The items of `kind` with their first file.
    fn items_of(&self, kind: ItemKind) -> Vec<(String, String)> {
        self.items
            .iter()
            .filter(|(item, _)| item.kind == kind)
            .map(|(item, file)| (item.name.clone(), file.clone()))
            .collect()
    }

    /// The registration file, and that each set copy comes from its
    /// registration. A registration belongs to the source of its set.
    fn registrations(&mut self) {
        let file = CatalogPaths::new(self.root).catalog_sets_file();
        let read = match std::fs::read_to_string(&file) {
            Ok(text) => ReadRegistrations::parse(&text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                ReadRegistrations::default()
            }
            Err(error) => return self.refuse(CATALOG_SETS_FILE, error),
        };
        if read.entries.is_empty() && read.has_problems() {
            for problem in &read.problems {
                self.refuse(CATALOG_SETS_FILE, problem);
            }
            return;
        }
        for entry in &read.entries {
            for problem in &entry.problems {
                self.add(
                    CATALOG_SETS_FILE,
                    CatalogSource::Set(entry.set.prefix.clone()),
                    problem,
                );
            }
            if has_login(&entry.set.url) {
                self.add(
                    CATALOG_SETS_FILE,
                    CatalogSource::Set(entry.set.prefix.clone()),
                    LOGIN_IN_ADDRESS,
                );
            }
        }
        for prefix in self.sets.keys().cloned().collect::<Vec<_>>() {
            let registered = read.entries.iter().find(|entry| entry.set.prefix == prefix);
            match registered {
                Some(entry) => self.origin(&entry.set),
                None => self.refuse(
                    &format!("{SETS_DIR}/{prefix}"),
                    format!("the set is not registered in {CATALOG_SETS_FILE}"),
                ),
            }
        }
    }

    /// That the copy of `set` was fetched from the repository and the ref
    /// that are registered now. The registration gives rights to the items of
    /// the copy, so it must not apply to the items of another repository.
    /// Also that every task egress allowlist entry of the copy is usable:
    /// the entries reach the instance with this approval.
    fn origin(&mut self, set: &RegisteredSet) {
        let file = format!("{SETS_DIR}/{}/{SET_META_FILE}", set.prefix);
        let meta: SetMeta = match read_json(&self.root.join(&file)) {
            Ok(meta) => meta,
            Err(error) => {
                return self.refuse(
                    &file,
                    format!(
                        "the copy does not say where it comes from; fetch the set again: {error}"
                    ),
                )
            }
        };
        let ref_name = |git_ref: &Option<String>| match git_ref {
            Some(git_ref) => format!("the ref '{git_ref}'"),
            None => "the default branch".to_string(),
        };
        if !meta.is_of_repository(set) {
            self.refuse(
                &file,
                format!(
                    "the copy comes from '{}', but '{}' is registered; fetch the set again",
                    repository_address(&meta.url),
                    repository_address(&set.url)
                ),
            );
        } else if meta.git_ref != set.git_ref {
            self.refuse(
                &file,
                format!(
                    "the copy comes from {}, but {} is registered; fetch the set again",
                    ref_name(&meta.git_ref),
                    ref_name(&set.git_ref)
                ),
            );
        }
        for entry in &meta.egress {
            for problem in entry.problems() {
                self.refuse(&file, format!("egress: {problem}"));
            }
        }
    }

    fn workflows(&mut self) {
        // Without the user directory: only what is approved counts.
        let resolver = WorkflowResolver::new(self.root);
        for (name, file) in self.items_of(ItemKind::Workflow) {
            let resolved = match resolver.resolve_name(&name) {
                Ok(resolved) => resolved,
                Err(error) => {
                    self.refuse(&file, error);
                    continue;
                }
            };
            match resolved.validate() {
                Ok(problems) => {
                    for problem in problems {
                        self.refuse(&file, problem);
                    }
                }
                Err(error) => {
                    self.refuse(&file, error);
                    continue;
                }
            }
            match resolved.load() {
                Ok(definition) => {
                    for problem in self.unknown_names(&definition) {
                        self.refuse(&file, problem);
                    }
                }
                Err(error) => self.refuse(&file, error),
            }
        }
    }

    /// The queues and repositories that a loaded workflow names and the
    /// catalogue does not have. An item with a problem of its own counts: it
    /// is there.
    fn unknown_names(&self, definition: &WorkflowDefinition) -> Vec<String> {
        let queues = definition
            .states
            .values()
            .filter_map(|state| match &state.action {
                Some(ActionConfig::Decision(decision)) => decision.watch.as_ref(),
                _ => None,
            })
            .map(|watch| (SetItemKind::Queue, watch.queue.trim()));
        let repositories = definition
            .repositories
            .iter()
            .filter_map(|repository| match &repository.source {
                RepositorySource::Git { repository } => {
                    Some((SetItemKind::Repository, repository.trim()))
                }
                _ => None,
            })
            // A Git repository on the controller's disk has no entry.
            .filter(|(_, repository)| !Path::new(repository).is_absolute());
        queues
            .chain(repositories)
            .filter(|(kind, name)| {
                let (set, plain) = match split_qualified(name) {
                    Some((prefix, plain)) => (Some(prefix), plain),
                    None => (None, *name),
                };
                !has_file_item(self.root, set, *kind, plain)
            })
            .map(|(kind, name)| format!("{} '{name}' is not in the catalogue", kind.noun()))
            .collect()
    }

    fn repositories(&mut self) {
        let listing = match RepositoryRegistry::new(self.root).list() {
            Ok(listing) => listing,
            Err(error) => return self.refuse(REPOSITORIES_DIR, error),
        };
        for failure in listing.failures {
            self.refuse_path(&failure.path, failure.reason);
        }
        for entry in &listing.entries {
            let item = CatalogItem {
                kind: ItemKind::Repository,
                name: entry.id.clone(),
            };
            let Some(file) = self.items.get(&item).cloned() else {
                continue;
            };
            // The listing checks an entry of a set; an own one was checked
            // only when a command wrote it.
            if !entry.is_from_set() {
                if let Err(error) = entry.validate() {
                    self.refuse(&file, error);
                }
            }
            if has_login(&entry.remote) {
                self.refuse(&file, LOGIN_IN_ADDRESS);
            }
        }
    }

    fn profiles(&mut self) {
        let reader = CatalogReader::new(self.root);
        for (name, file) in self.items_of(ItemKind::Profile) {
            match reader.profile(&name) {
                Ok(Some(profile)) => {
                    for problem in profile.problems() {
                        self.refuse(&file, problem);
                    }
                }
                Ok(None) => self.refuse(&file, format!("'{name}' is not a usable profile name")),
                Err(error) => self.refuse(&file, error),
            }
        }
    }

    fn automations(&mut self) {
        for problem in AutomationCatalog::new(self.root).load().problems {
            self.refuse_path(&problem.file, problem.reason);
        }
    }

    /// The owner's runtimes and those of the sets, each from its file. One
    /// that is not defined is no problem: the instance then has no image for
    /// it, and a set's items use the owner's.
    fn runtimes(&mut self) {
        let paths = CatalogPaths::new(self.root);
        let old_format = old_format_problem(&paths.runtime_dir());
        if let Some(steps) = &old_format {
            // The walk refused the old file; the steps help more. Without
            // them, each runtime would repeat them.
            self.add(RUNTIME_DIR, CatalogSource::Own, steps);
        }
        let keys: Vec<RuntimeKey> = self
            .items_of(ItemKind::Runtime)
            .iter()
            .filter_map(|(name, _)| RuntimeKey::from_name(name))
            .filter(|key| !key.is_owner() || old_format.is_none())
            .collect();
        for key in keys {
            match check_runtime(self.root, &key) {
                Ok(Ok(_)) | Err(RuntimeError::NotDefined { .. }) => {}
                Ok(Err(problems)) => {
                    for problem in problems {
                        self.refuse_path(&problem.file, problem.text);
                    }
                }
                Err(RuntimeError::Unusable { file, problems }) => {
                    for problem in problems {
                        self.refuse_path(&file, problem);
                    }
                }
            }
        }
    }

    /// Every component, also one that no runtime names: it is approved too.
    fn components(&mut self) {
        let fetch_secrets = AutomationCatalog::new(self.root).fetch_secrets();
        for (name, _) in self.items_of(ItemKind::Component) {
            let file = match split_qualified(&name) {
                Some((prefix, plain)) => {
                    format!("{SETS_DIR}/{prefix}/{COMPONENTS_DIR}/{plain}/{COMPONENT_FILE}")
                }
                None => format!("{RUNTIME_DIR}/{COMPONENTS_DIR}/{name}/{COMPONENT_FILE}"),
            };
            if let Some(problem) = component_name_problem(&name) {
                self.refuse(&file, problem);
                continue;
            }
            match check_component(self.root, &name) {
                Ok(component) if split_qualified(&name).is_some() => {
                    let refused = set_secret_problem(
                        &format!("the component '{name}' of a catalog set"),
                        component
                            .image
                            .secrets
                            .iter()
                            .map(|secret| secret.name.as_str()),
                        fetch_secrets.as_ref(),
                    );
                    if let Some(problem) = refused {
                        self.refuse(&file, problem);
                    }
                }
                Ok(_) => {}
                Err(problems) => {
                    for problem in problems {
                        self.refuse_path(&problem.file, problem.text);
                    }
                }
            }
        }
    }
}
