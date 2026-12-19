//! Where a workflow definition comes from.
//!
//! `narsor run template` has to work from an installed
//! binary, and `cargo install --path .` installs the binary and nothing else.
//! So the shipped definition is **embedded** with `include_str!`
//! ([`BUILTIN_WORKFLOWS`]): they travel with the binary that runs them and can
//! never drift from it.
//!
//! # Precedence
//!
//! [`WorkflowResolver::resolve`] turns what the operator typed into a
//! [`ResolvedWorkflow`], trying, in this order and stopping at the first hit:
//!
//! 1. **a file that exists** at that exact path, relative or absolute — the
//!    behaviour the CLI has always had, and the one that must keep winning so
//!    that `narsor run ./draft.yaml` never resolves to something else;
//! 2. `{root}/workflows/<name>.yaml` (then `.yml`) — the checkout's own copies,
//!    and a directory `workflow eject --to` can target;
//! 3. the user directory — `$XDG_CONFIG_HOME/narsor/workflows/<name>.yaml`,
//!    or `$HOME/.config/narsor/workflows/<name>.yaml` when
//!    `XDG_CONFIG_HOME` is unset;
//! 4. the **built-in** of that name.
//!
//! A local copy therefore overrides a built-in, which is the point: eject the
//! built-in, edit it, and every later `run` picks up the edited one. The name
//! may be written with or without a `.yaml`/`.yml` suffix.
//!
//! # Workflows of a shared catalog set
//!
//! A qualified name `<prefix>/<name>` is looked up only in the local copy of
//! the set, `{root}/sets/<prefix>/workflows/<name>.yaml` (then `.yml`), and
//! never in the user directory or the built-ins. A local name cannot hold
//! `/`, so a set workflow never shadows a local one, and a local one never
//! shadows a set workflow. When a set definition is loaded, a plain
//! `watch.queue` that the set has as `queues/<name>.yaml` is qualified with
//! the prefix ([`ResolvedWorkflow::load`]).
//!
//! # Nothing here reads the environment twice
//!
//! The user directory is resolved from the environment **once**, when the
//! resolver is built ([`WorkflowResolver::new`]), and can be set explicitly
//! ([`WorkflowResolver::with_user_dir`]). That is what lets the tests point the
//! user directory at a temporary directory without mutating the process
//! environment — and what guarantees no test can write into a developer's real
//! `~/.config`.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::catalog_sets::set_prefixes;
use crate::domain::catalog_set::{
    qualify, set_prefix_problem, split_qualified, QUALIFIED_SEPARATOR,
};
use crate::domain::{ActionConfig, RepositorySource, ValidationError, WorkflowDefinition};
use crate::persistence::paths::{QUEUES_DIR, REPOSITORIES_DIR};
use crate::persistence::CatalogPaths;
use crate::workflow::{load_from_str, validate_source, LoadError};

pub use crate::persistence::paths::WORKFLOWS_DIR;

/// Directory of this application inside the user's config directory.
pub const USER_CONFIG_DIR: &str = "narsor";

/// The file extensions a workflow definition may use, in lookup order.
pub const EXTENSIONS: [&str; 2] = ["yaml", "yml"];

/// A workflow definition compiled into the binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinWorkflow {
    /// The name it is reached by, without an extension.
    pub name: &'static str,
    /// The YAML, byte for byte as it is in `workflows/` in the repository.
    pub source: &'static str,
}

/// Every workflow shipped inside the binary.
///
/// `include_str!` rather than a file read: an installed `narsor` has no
/// checkout to read from, and an embedded copy cannot fall out of step with
/// the binary. `tests/builtin_workflows.rs` asserts these strings are
/// byte-identical to the files under `workflows/`.
pub const BUILTIN_WORKFLOWS: &[BuiltinWorkflow] = &[BuiltinWorkflow {
    name: "template",
    source: include_str!("../../../../workflows/template.yaml"),
}];

/// The built-in of that name, if there is one.
pub fn builtin(name: &str) -> Option<&'static BuiltinWorkflow> {
    let name = workflow_name(name);
    BUILTIN_WORKFLOWS
        .iter()
        .find(|builtin| builtin.name == name)
}

/// The names of the built-ins, for an error message or a listing.
pub fn builtin_names() -> Vec<&'static str> {
    BUILTIN_WORKFLOWS.iter().map(|entry| entry.name).collect()
}

/// Strips a `.yaml`/`.yml` suffix, so `foo`, `foo.yaml` and `foo.yml` are one
/// name.
pub fn workflow_name(reference: &str) -> &str {
    for extension in EXTENSIONS {
        if let Some(stem) = reference.strip_suffix(&format!(".{extension}")) {
            return stem;
        }
    }
    reference
}

/// Where a resolved definition was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowOrigin {
    /// An existing file the operator pointed at.
    File(PathBuf),
    /// `{root}/workflows/<name>.yaml`.
    Root(PathBuf),
    /// The user's own directory.
    User(PathBuf),
    /// Compiled into the binary.
    BuiltIn,
    /// `{root}/sets/<prefix>/workflows/<name>.yaml`: the local copy of a
    /// shared catalog set.
    Set {
        /// The prefix the set is registered under.
        prefix: String,
        /// The file in the set's current copy.
        path: PathBuf,
    },
}

impl WorkflowOrigin {
    /// The word printed in a listing or after `workflow show`.
    pub fn label(&self) -> &'static str {
        match self {
            WorkflowOrigin::File(_) => "file",
            WorkflowOrigin::Root(_) => "root",
            WorkflowOrigin::User(_) => "user",
            WorkflowOrigin::BuiltIn => "built-in",
            WorkflowOrigin::Set { .. } => "set",
        }
    }

    /// The prefix of the set it comes from, for a set workflow.
    pub fn set_prefix(&self) -> Option<&str> {
        match self {
            WorkflowOrigin::Set { prefix, .. } => Some(prefix),
            _ => None,
        }
    }

    /// The file it was read from — `None` for a built-in, which has no path.
    pub fn path(&self) -> Option<&Path> {
        match self {
            WorkflowOrigin::File(path)
            | WorkflowOrigin::Root(path)
            | WorkflowOrigin::User(path)
            | WorkflowOrigin::Set { path, .. } => Some(path),
            WorkflowOrigin::BuiltIn => None,
        }
    }
}

impl fmt::Display for WorkflowOrigin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.path() {
            Some(path) => write!(formatter, "{} ({})", self.label(), path.display()),
            None => write!(formatter, "{}", self.label()),
        }
    }
}

/// A definition that was found, together with where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkflow {
    /// The canonical name, without an extension.
    pub name: String,
    /// Where it was found.
    pub origin: WorkflowOrigin,
    /// The YAML itself.
    pub source: String,
}

impl ResolvedWorkflow {
    /// The file it was read from, if it has one.
    pub fn path(&self) -> Option<&Path> {
        self.origin.path()
    }

    /// Compiles it into the domain model.
    ///
    /// For a set workflow, a plain `watch.queue` that names a queue of the
    /// same set, and a plain repository id that names a repository of the
    /// same set, are qualified with the set's prefix here, the one place a
    /// set definition is loaded: task creation, validation and views see the
    /// same names, and the sealed definition names `<prefix>/<queue>` and
    /// `<prefix>/<id>`. A plain name the set does not have stays local.
    ///
    /// The id of a set definition is its qualified name (`team/review`), not
    /// the plain `name` its file declares: a task's launch spec names the
    /// workflow by this id, and a clone resolves it again by the same id.
    pub fn load(&self) -> Result<WorkflowDefinition, LoadError> {
        let mut definition = load_from_str(&self.source)?;
        if let WorkflowOrigin::Set { prefix, path } = &self.origin {
            definition.id = self.name.clone();
            if let Some(set_dir) = path.parent().and_then(Path::parent) {
                qualify_set_queues(&mut definition, prefix, set_dir);
                qualify_set_repositories(&mut definition, prefix, set_dir);
            }
        }
        Ok(definition)
    }

    /// Every static violation it has, all at once.
    pub fn validate(&self) -> Result<Vec<ValidationError>, LoadError> {
        validate_source(&self.source)
    }
}

/// One entry of the listing behind `narsor workflow list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowEntry {
    /// The name it is reached by.
    pub name: String,
    /// Where the copy that *wins* lives.
    pub origin: WorkflowOrigin,
    /// The definition's `description`, when the file declares a readable one.
    pub description: Option<String>,
    /// The copies this one shadows, in the order they would have been tried.
    ///
    /// Never silently dropped: an operator has to be able to see that the
    /// workflow they are about to run is their own copy and not the shipped
    /// one.
    pub shadows: Vec<WorkflowOrigin>,
}

impl WorkflowEntry {
    /// Whether this entry hides another copy of the same name.
    pub fn is_override(&self) -> bool {
        !self.shadows.is_empty()
    }

    /// The sources this entry hides, as `workflow list` prints them.
    pub fn shadow_labels(&self) -> String {
        self.shadows
            .iter()
            .map(|origin| origin.label())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Everything that can stop a reference from resolving.
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    /// Nothing matched — the message says where it looked.
    #[error(
        "No workflow matches '{reference}'.\n  Looked for:\n{}\n  Available built-in workflows: {}.",
        searched.iter().map(|place| format!("    - {place}")).collect::<Vec<_>>().join("\n"),
        builtins.join(", ")
    )]
    NotFound {
        /// What the operator typed.
        reference: String,
        /// Every place that was tried, in order.
        searched: Vec<String>,
        /// The names that are always available.
        builtins: Vec<String>,
    },

    /// A candidate file was there but could not be read.
    #[error("Could not read workflow file '{path}': {source}")]
    Read {
        /// The file that failed.
        path: PathBuf,
        /// What the filesystem said.
        #[source]
        source: std::io::Error,
    },
}

/// A directory that is searched, and the origin a hit in it carries.
type SearchDir = (PathBuf, fn(PathBuf) -> WorkflowOrigin);

/// Resolves a workflow reference against the search path.
#[derive(Debug, Clone)]
pub struct WorkflowResolver {
    root: PathBuf,
    user_dir: Option<PathBuf>,
}

impl WorkflowResolver {
    /// A resolver for one data directory, with the user directory taken from
    /// the environment.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            user_dir: user_workflows_dir(),
        }
    }

    /// The same, with the user directory named explicitly.
    ///
    /// `None` disables that step entirely, which is how a test guarantees it
    /// never reads — or writes — the developer's own `~/.config`.
    pub fn with_user_dir(root: impl Into<PathBuf>, user_dir: Option<PathBuf>) -> Self {
        Self {
            root: root.into(),
            user_dir,
        }
    }

    /// `{root}/workflows`.
    pub fn root_dir(&self) -> PathBuf {
        self.root.join(WORKFLOWS_DIR)
    }

    /// The user's own workflow directory, when there is one.
    pub fn user_dir(&self) -> Option<&Path> {
        self.user_dir.as_deref()
    }

    /// Resolves a workflow *name*: the search directories and then the
    /// built-ins. `foo`, `foo.yaml` and `foo.yml` are one name.
    ///
    /// A reference is never opened as a path: a workflow file outside the
    /// search directories cannot be reached, whoever sends the reference.
    pub fn resolve_name(&self, reference: &str) -> Result<ResolvedWorkflow, ResolveError> {
        let name = workflow_name(reference).to_string();
        let mut searched = Vec::new();

        if name.contains(QUALIFIED_SEPARATOR) {
            return self.resolve_set_name(reference, &name);
        }

        // A name is a name, not a path: `../../etc/passwd` never becomes a
        // directory lookup.
        if !is_plain_name(&name) {
            return Err(self.not_found(reference, searched));
        }

        for (directory, origin) in self.search_dirs() {
            for extension in EXTENSIONS {
                let file_name = format!("{name}.{extension}");
                searched.push(format!("'{}'", directory.join(&file_name).display()));
                if let Some(path) = definition_file_in(&directory, &file_name) {
                    let source =
                        std::fs::read_to_string(&path).map_err(|source| ResolveError::Read {
                            path: path.clone(),
                            source,
                        })?;
                    return Ok(ResolvedWorkflow {
                        name,
                        origin: origin(path),
                        source,
                    });
                }
            }
        }

        searched.push("the built-in workflows".to_string());
        if let Some(builtin) = builtin(&name) {
            return Ok(ResolvedWorkflow {
                name,
                origin: WorkflowOrigin::BuiltIn,
                source: builtin.source.to_string(),
            });
        }

        Err(self.not_found(reference, searched))
    }

    /// Every workflow reachable right now, by name, overrides marked.
    ///
    /// Sorted by name, so two runs of `workflow list` never disagree. The
    /// workflows of the shared catalog sets follow the local ones, by
    /// qualified name.
    pub fn list(&self) -> Vec<WorkflowEntry> {
        let mut names: Vec<String> = builtin_names()
            .into_iter()
            .map(ToString::to_string)
            .collect();
        for (directory, _) in self.search_dirs() {
            names.extend(definition_names_in(&directory));
        }
        names.sort();
        names.dedup();

        let mut entries = Vec::new();
        for name in names {
            let mut origins = self.origins_of(&name);
            if origins.is_empty() {
                continue;
            }
            let winner = origins.remove(0);
            let description = self
                .resolve_name(&name)
                .ok()
                .and_then(|resolved| description_of(&resolved.source));
            entries.push(WorkflowEntry {
                name,
                origin: winner,
                description,
                shadows: origins,
            });
        }
        entries.extend(self.set_entries());
        entries
    }

    /// A qualified name: only the set's own copy, never the user directory
    /// or the built-ins.
    fn resolve_set_name(
        &self,
        reference: &str,
        name: &str,
    ) -> Result<ResolvedWorkflow, ResolveError> {
        let mut searched = Vec::new();
        let Some((prefix, plain)) = split_qualified(name)
            .filter(|(prefix, plain)| set_prefix_problem(prefix).is_none() && is_plain_name(plain))
        else {
            return Err(self.not_found(reference, searched));
        };
        let directory = self.set_dir(prefix).join(WORKFLOWS_DIR);
        for extension in EXTENSIONS {
            let file_name = format!("{plain}.{extension}");
            searched.push(format!("'{}'", directory.join(&file_name).display()));
            if let Some(path) = definition_file_in(&directory, &file_name) {
                let source =
                    std::fs::read_to_string(&path).map_err(|source| ResolveError::Read {
                        path: path.clone(),
                        source,
                    })?;
                return Ok(ResolvedWorkflow {
                    name: name.to_string(),
                    origin: WorkflowOrigin::Set {
                        prefix: prefix.to_string(),
                        path,
                    },
                    source,
                });
            }
        }
        Err(self.not_found(reference, searched))
    }

    /// `{root}/sets/<prefix>`: a link to the set's current copy.
    fn set_dir(&self, prefix: &str) -> PathBuf {
        CatalogPaths::new(&self.root).sets_dir().join(prefix)
    }

    /// The workflows of every set copy, by qualified name, sorted.
    fn set_entries(&self) -> Vec<WorkflowEntry> {
        let mut listed = Vec::new();
        for prefix in set_prefixes(&CatalogPaths::new(&self.root).sets_dir()) {
            let mut names = definition_names_in(&self.set_dir(&prefix).join(WORKFLOWS_DIR));
            names.retain(|name| is_plain_name(name));
            names.sort();
            names.dedup();
            for name in names {
                let qualified = qualify(&prefix, &name);
                let Ok(resolved) = self.resolve_name(&qualified) else {
                    continue;
                };
                listed.push(WorkflowEntry {
                    name: qualified,
                    description: description_of(&resolved.source),
                    origin: resolved.origin,
                    shadows: Vec::new(),
                });
            }
        }
        listed
    }

    /// Every copy of one name, in precedence order.
    fn origins_of(&self, name: &str) -> Vec<WorkflowOrigin> {
        let mut origins = Vec::new();
        if !is_plain_name(name) {
            return origins;
        }
        for (directory, origin) in self.search_dirs() {
            for extension in EXTENSIONS {
                if let Some(path) = definition_file_in(&directory, &format!("{name}.{extension}")) {
                    origins.push(origin(path));
                }
            }
        }
        if builtin(name).is_some() {
            origins.push(WorkflowOrigin::BuiltIn);
        }
        origins
    }

    /// The directories searched, in precedence order.
    fn search_dirs(&self) -> Vec<SearchDir> {
        let mut dirs: Vec<SearchDir> = vec![(self.root_dir(), WorkflowOrigin::Root)];
        if let Some(user) = &self.user_dir {
            dirs.push((user.clone(), WorkflowOrigin::User));
        }
        dirs
    }

    /// The "nothing matched" error, with the places it looked.
    fn not_found(&self, reference: &str, searched: Vec<String>) -> ResolveError {
        ResolveError::NotFound {
            reference: reference.to_string(),
            searched,
            builtins: builtin_names()
                .into_iter()
                .map(ToString::to_string)
                .collect(),
        }
    }
}

/// `$XDG_CONFIG_HOME/narsor`, or `$HOME/.config/narsor`.
///
/// `None` when neither variable is set, which is a normal state in a
/// container: the step that would have used it is skipped rather than guessed
/// at (R9). An empty `XDG_CONFIG_HOME` counts as unset, because that is how
/// an unset key of a ConfigMap renders.
pub fn user_config_dir() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from(std::env::var_os("HOME")?).join(".config"),
    };
    Some(base.join(USER_CONFIG_DIR))
}

/// `$XDG_CONFIG_HOME/narsor/workflows`, or `$HOME/.config/…`.
pub fn user_workflows_dir() -> Option<PathBuf> {
    Some(user_config_dir()?.join(WORKFLOWS_DIR))
}

/// Whether a reference can be looked up as a bare name in a directory.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('/') && !name.contains('\\') && name != "." && name != ".."
}

/// The regular file called exactly `file_name` in `directory`, if there is one.
///
/// The path comes from the directory listing, never from `file_name`, so a
/// name a client sent can only select a file that is already in the
/// directory: it cannot leave the directory or name some other file.
fn definition_file_in(directory: &Path, file_name: &str) -> Option<PathBuf> {
    std::fs::read_dir(directory)
        .ok()?
        .flatten()
        .find(|entry| entry.file_name().to_str() == Some(file_name))
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
}

/// Qualifies each plain `watch.queue` of `definition` that the set at
/// `set_dir` has as `queues/<name>.yaml` (or `.yml`) with `prefix`.
fn qualify_set_queues(definition: &mut WorkflowDefinition, prefix: &str, set_dir: &Path) {
    let queues = set_dir.join(QUEUES_DIR);
    for state in definition.states.values_mut() {
        let Some(ActionConfig::Decision(decision)) = &mut state.action else {
            continue;
        };
        let Some(watch) = &mut decision.watch else {
            continue;
        };
        if let Some(qualified) = qualified_in_set(&queues, prefix, &watch.queue) {
            watch.queue = qualified;
        }
    }
}

/// Qualifies, in the definition of a set workflow, each plain repository id
/// (`globals.repositories[].repository`, or the converted `repository` of a
/// `v1` file) that names a repository of the same set. A plain id the set
/// does not have stays a local repository.
fn qualify_set_repositories(definition: &mut WorkflowDefinition, prefix: &str, set_dir: &Path) {
    let repositories = set_dir.join(REPOSITORIES_DIR);
    for definition in &mut definition.repositories {
        let RepositorySource::Git { repository } = &mut definition.source else {
            continue;
        };
        if let Some(qualified) = qualified_in_set(&repositories, prefix, repository) {
            *repository = qualified;
        }
    }
}

/// `<prefix>/<name>` when `name` is plain and `directory` (a folder of the
/// set) holds `<name>.yaml` or `<name>.yml`.
fn qualified_in_set(directory: &Path, prefix: &str, name: &str) -> Option<String> {
    let name = name.trim();
    let in_set = is_plain_name(name)
        && EXTENSIONS.iter().any(|extension| {
            definition_file_in(directory, &format!("{name}.{extension}")).is_some()
        });
    in_set.then(|| qualify(prefix, name))
}

/// The definition names a directory holds.
fn definition_names_in(directory: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let matches = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| EXTENSIONS.contains(&extension));
        if !matches {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
            names.push(stem.to_string());
        }
    }
    names
}

/// The `description` of a definition, without compiling it.
///
/// A file that cannot be parsed still belongs in the listing — with no
/// description rather than not at all.
fn description_of(source: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Head {
        #[serde(default)]
        description: Option<String>,
    }

    serde_yaml::from_str::<Head>(source)
        .ok()
        .and_then(|head| head.description)
        .map(|description| description.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|description| !description.is_empty())
}
