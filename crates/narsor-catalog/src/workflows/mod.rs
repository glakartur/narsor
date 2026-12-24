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
//! 2. `{root}/workflows/<name>.yaml` (then `.yml`) — the workflows of the
//!    catalogue;
//! 3. the **built-in** of that name.
//!
//! A copy in the catalogue therefore overrides a built-in, which is the point: eject the
//! built-in, edit it, and every later `run` picks up the edited one. The name
//! may be written with or without a `.yaml`/`.yml` suffix.
//!
//! # Workflows of a shared catalog set
//!
//! A qualified name `<prefix>/<name>` is looked up only in the local copy of
//! the set, `{root}/sets/<prefix>/workflows/<name>.yaml` (then `.yml`), and
//! never in the built-ins. A local name cannot hold
//! `/`, so a set workflow never shadows a local one, and a local one never
//! shadows a set workflow. When a definition is loaded, its `watch.queue`
//! and repository ids are resolved by the lookup rule of catalog sets
//! ([`ResolvedWorkflow::load`]).

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::domain::catalog_set::{
    qualify, resolve_reference, set_prefix_problem, split_qualified, Lookup, SetItemKind,
    QUALIFIED_SEPARATOR,
};
use crate::domain::{ActionConfig, RepositorySource, ValidationError, WorkflowDefinition};
use crate::persistence::CatalogPaths;
use crate::sets::{has_file_item, set_prefixes};
use crate::workflow::{load_from_str, validate_source, LoadError};

pub use crate::persistence::paths::WORKFLOWS_DIR;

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
    /// The catalogue root the queue and repository names of the definition
    /// are looked up in when it is loaded; `None` for a file outside the
    /// search path (a pinned copy), whose names are used as written.
    pub catalog: Option<PathBuf>,
}

impl ResolvedWorkflow {
    /// The file it was read from, if it has one.
    pub fn path(&self) -> Option<&Path> {
        self.origin.path()
    }

    /// Compiles it into the domain model.
    ///
    /// Each `watch.queue` and each repository id of the definition is
    /// resolved here by the lookup rule of catalog sets
    /// ([`resolve_reference`], KTD12), the one place a definition is loaded:
    /// task creation, validation and views see the same names, and a task
    /// seals the definition with them. In a set workflow a plain name is the
    /// set's own item (`<prefix>/<name>`) when the set has it, else the
    /// local one, and a qualified name is refused. A local workflow names a
    /// local item by its plain name and a set item by its qualified name.
    ///
    /// The id of a set definition is its qualified name (`team/review`), not
    /// the plain `name` its file declares: a task's launch spec names the
    /// workflow by this id, and a clone resolves it again by the same id.
    pub fn load(&self) -> Result<WorkflowDefinition, LoadError> {
        let mut definition = load_from_str(&self.source)?;
        let set = self.origin.set_prefix();
        if set.is_some() {
            definition.id = self.name.clone();
        }
        let lookup = set.map_or(Lookup::LocalCatalog, Lookup::InSet);
        if let Some(catalog) = &self.catalog {
            resolve_references(&mut definition, catalog, lookup).map_err(LoadError::Reference)?;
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

/// Resolves a workflow reference against the search path.
#[derive(Debug, Clone)]
pub struct WorkflowResolver {
    root: PathBuf,
}

impl WorkflowResolver {
    /// A resolver for the catalogue in `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// `{root}/workflows`.
    pub fn root_dir(&self) -> PathBuf {
        self.root.join(WORKFLOWS_DIR)
    }

    /// Resolves a workflow *name*: the workflows of the catalogue and then
    /// the built-ins. `foo`, `foo.yaml` and `foo.yml` are one name.
    ///
    /// A reference is never opened as a path: a workflow file outside the
    /// catalogue cannot be reached, whoever sends the reference.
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

        let directory = self.root_dir();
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
                    origin: WorkflowOrigin::Root(path),
                    source,
                    catalog: Some(self.root.clone()),
                });
            }
        }

        searched.push("the built-in workflows".to_string());
        if let Some(builtin) = builtin(&name) {
            return Ok(ResolvedWorkflow {
                name,
                origin: WorkflowOrigin::BuiltIn,
                source: builtin.source.to_string(),
                catalog: Some(self.root.clone()),
            });
        }

        Err(self.not_found(reference, searched))
    }

    /// The workflow name `written` stands for by the lookup rule of catalog
    /// sets ([`resolve_reference`], KTD12), as `lookup` says where it is
    /// written: a plain name is a local workflow (the catalogue's own and
    /// the built-ins) or a workflow of a set. A name that is not found is
    /// returned as written, for [`Self::resolve_name`] to report.
    pub fn resolve_reference(&self, written: &str, lookup: Lookup<'_>) -> Result<String, String> {
        let written = workflow_name(written);
        let sets = CatalogPaths::new(&self.root).sets_dir();
        resolve_reference(
            SetItemKind::Workflow.noun(),
            written,
            lookup,
            |set, plain| match set {
                Some(prefix) => {
                    has_file_item(&self.root, Some(prefix), SetItemKind::Workflow, plain)
                }
                None => !self.origins_of(plain).is_empty(),
            },
            || set_prefixes(&sets),
        )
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
        names.extend(definition_names_in(&self.root_dir()));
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

    /// A qualified name: only the set's own copy, never the built-ins.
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
                    catalog: Some(self.root.clone()),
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
        let directory = self.root_dir();
        for extension in EXTENSIONS {
            if let Some(path) = definition_file_in(&directory, &format!("{name}.{extension}")) {
                origins.push(WorkflowOrigin::Root(path));
            }
        }
        if builtin(name).is_some() {
            origins.push(WorkflowOrigin::BuiltIn);
        }
        origins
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

/// Resolves each `watch.queue` and each Git repository id of `definition`
/// (`globals.workspaces.<name>.repository`) in the catalogue at `catalog`, written as `lookup` says.
fn resolve_references(
    definition: &mut WorkflowDefinition,
    catalog: &Path,
    lookup: Lookup<'_>,
) -> Result<(), String> {
    let resolve = |kind: SetItemKind, written: &mut String| -> Result<(), String> {
        let trimmed = written.trim();
        let resolved = resolve_reference(
            kind.noun(),
            trimmed,
            lookup,
            |set, plain| has_file_item(catalog, set, kind, plain),
            || set_prefixes(&CatalogPaths::new(catalog).sets_dir()),
        )?;
        if resolved != trimmed {
            *written = resolved;
        }
        Ok(())
    };
    for state in definition.states.values_mut() {
        if let Some(ActionConfig::Decision(decision)) = &mut state.action {
            if let Some(watch) = &mut decision.watch {
                resolve(SetItemKind::Queue, &mut watch.queue)?;
            }
        }
    }
    for repository in &mut definition.repositories {
        if let RepositorySource::Git { repository } = &mut repository.source {
            resolve(SetItemKind::Repository, repository)?;
        }
    }
    Ok(())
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
