//! The runtimes of an instance: the owner's
//! `{catalog}/runtime/runtime-runner.yaml` (tasks) and
//! `{catalog}/runtime/runtime-automation.yaml` (automation scripts), and the
//! same two kinds that a catalog set may bring,
//! `{catalog}/sets/<prefix>/runtime/runner.yaml` and `…/automations.yaml`.
//! Each names a base image and the components installed on it, in order. A
//! client checks, builds and publishes them; no controller runs from them.
//!
//! ```yaml
//! base: debian:trixie-slim
//! components:
//!   - glab          # {catalog}/runtime/components/glab/
//!   - jira-api
//!   - team/lint     # {catalog}/sets/team/components/lint/, of a catalog set
//! ```
//!
//! A component is a directory with a `component.yaml`, which both runtimes
//! can name. It has at least one of an install script, a secret, a `start`
//! script and files:
//!
//! ```yaml
//! install: install.sh                     # a path inside the directory,
//! version: { inline: "glab --version" }   # or the script text itself
//! secrets: [{ name: gitlab-token, env: GITLAB_TOKEN }]
//! start: start.sh                         # runs when a container starts
//! ```
//!
//! The files are in the folder `files/` next to `component.yaml`; no key
//! names them. They and the `start` script are not part of the image
//! ([`RuntimeDefinition::start`]): a change of them builds nothing.
//!
//! A component of a catalog set can also declare slots for files of the
//! owner ([`LocalFileSlot`]); the owner's own components have `files/`
//! instead:
//!
//! ```yaml
//! local_files:
//!   - { name: agents, to: .claude/AGENTS.md }
//!   - { name: skills, to: .claude/skills, optional: true }
//! ```
//!
//! The client puts the content of each slot into `files/` of the approved
//! version, so every reader after it sees plain files.
//!
//! The owner's runtime takes each component name as written, so it names a
//! component of a set by its qualified name. A set's runtime names
//! components by their plain names, looked up as every item of a set looks
//! up another one: the component of its own set if the set has it, else the
//! local one. A qualified name is refused there: the set does not know the
//! prefix the instance gave it.
//!
//! [`load_runtime`] reads a runtime with everything it names. The one
//! `runtime.yaml` of older versions is refused with the steps of the
//! migration ([`old_format_problem`]); a set has no such older file.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use narsor_protocol::controller::{
    is_automation_secret_env, ComponentStartManifest, RuntimeKey, RuntimeKind,
};
use narsor_shared::catalog_paths::{
    runtime_definition_path, CatalogPaths, COMPONENTS_DIR, COMPONENT_FILE, OLD_RUNTIME_FILES,
};
use serde::{Deserialize, Deserializer};

use crate::domain::catalog_set::{resolve_reference, set_prefix_problem, split_qualified, Lookup};
use crate::domain::{
    is_reference_name, ComponentSecret, ImageReference, ImageSpec, SecretDelivery, TaskImage,
    TaskImageComponent,
};

/// The component older versions supplied themselves. The program is now a
/// fixed part of the environment of automation scripts.
const REMOVED_NARSOR_CLI_COMPONENT: &str = "narsor-cli";

/// The keys of the older `runtime.yaml` at its top level.
const OLD_KEYS: [&str; 3] = ["task_image", "tools", "bundle"];

/// The folder of a component with the files its `start` script gets.
pub const COMPONENT_FILES_DIR: &str = "files";

/// The most bytes the files and the `start` script of one component have
/// together. A Kubernetes ConfigMap, which holds them there, has at most
/// 1 MiB.
pub const MAX_COMPONENT_START_BYTES: u64 = 512 * 1024;

/// A runtime with everything it names, read and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeDefinition {
    /// Whose runtime of which kind it is.
    pub key: RuntimeKey,
    /// The base and the components with the text of their scripts. Its
    /// image-level `secrets` are always empty.
    pub image: TaskImage,
    /// What the components bring to the start of a container, in the order of
    /// `components`; without the components that bring nothing.
    pub start: Vec<ComponentStart>,
}

/// What a component brings to the start of a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentStart {
    /// The component, plain or qualified.
    pub component: String,
    /// The text of the `start` script.
    pub script: Option<String>,
    /// The files of `files/`, by path.
    pub files: Vec<ComponentFile>,
}

/// One file of the `files/` folder of a component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentFile {
    /// The path below `files/`, with `/` between its parts.
    pub path: String,
    /// Whether its owner may execute it.
    pub executable: bool,
    pub content: Vec<u8>,
}

/// One problem of a runtime, with the file it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeProblem {
    /// The definition file, the `component.yaml`, or a file of `files/`.
    pub file: PathBuf,
    /// What is wrong, naming the field or the component.
    pub text: String,
}

/// A component read on its own, for a check that needs no runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentDefinition {
    /// What a build uses.
    pub image: TaskImageComponent,
    pub start: ComponentStart,
}

/// Why a runtime cannot be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeError {
    /// The runtime has no definition file.
    NotDefined { key: RuntimeKey, file: PathBuf },
    /// Every problem with the definition and the components it names.
    Unusable {
        file: PathBuf,
        problems: Vec<String>,
    },
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotDefined { key, file } => {
                write!(f, "{key} is not defined: there is no {}", file.display())
            }
            Self::Unusable { file, problems } => write!(
                f,
                "{} is not usable:\n  {}",
                file.display(),
                problems.join("\n  ")
            ),
        }
    }
}

impl std::error::Error for RuntimeError {}

/// Loads the runtime `key` of the catalogue at `catalog`.
pub fn load_runtime(catalog: &Path, key: &RuntimeKey) -> Result<RuntimeDefinition, RuntimeError> {
    let file = runtime_file(catalog, key);
    check_runtime(catalog, key)?.map_err(|problems| {
        unusable(
            &file,
            problems.into_iter().map(|problem| problem.text).collect(),
        )
    })
}

/// The definition file of the runtime `key` of the catalogue at `catalog`.
pub fn runtime_file(catalog: &Path, key: &RuntimeKey) -> PathBuf {
    catalog.join(runtime_definition_path(key))
}

/// [`load_runtime`] with the file of each problem of the definition and of
/// the components it names. The outer error is a definition file that
/// cannot be read at all.
pub fn check_runtime(
    catalog: &Path,
    key: &RuntimeKey,
) -> Result<Result<RuntimeDefinition, Vec<RuntimeProblem>>, RuntimeError> {
    let file = &runtime_file(catalog, key);
    let kind = key.kind();
    let runtime = read_runtime_file(key, file)?;
    let mut problems = Vec::new();
    let mut refuse = |text: String| {
        problems.push(RuntimeProblem {
            file: file.to_path_buf(),
            text,
        })
    };
    if let Err(error) = ImageReference::parse(&runtime.base.reference) {
        refuse(format!("base: {error}"));
    }
    let paths = CatalogPaths::new(catalog);
    let mut names = BTreeSet::new();
    let mut listed = Vec::new();
    for ComponentName(written) in runtime.components {
        let name = match key.set() {
            None => Ok(written),
            Some(prefix) => resolve_reference(
                "component",
                &written,
                Lookup::InSet(prefix),
                |set, plain| match set {
                    Some(set) => paths
                        .sets_dir()
                        .join(set)
                        .join(COMPONENTS_DIR)
                        .join(plain)
                        .is_dir(),
                    None => paths.runtime_components_dir().join(plain).is_dir(),
                },
                Vec::new,
            ),
        };
        match name {
            Err(problem) => refuse(format!("components: {problem}")),
            Ok(name) => {
                if let Some(problem) = component_name_problem(&name) {
                    refuse(format!("components: {problem}"));
                } else if !names.insert(name.clone()) {
                    refuse(format!("components: '{name}' is listed twice"));
                } else {
                    listed.push(name);
                }
            }
        }
    }
    let mut targets = BTreeMap::new();
    let mut components = Vec::new();
    let mut start = Vec::new();
    for name in &listed {
        let dir = paths.component_dir(name);
        match load_component(name, kind, &dir, &mut targets) {
            Ok(component) => {
                components.push(component.image);
                if component.start.script.is_some() || !component.start.files.is_empty() {
                    start.push(component.start);
                }
            }
            // A component that is not there is a problem of the file that
            // names it.
            Err(found) => problems.extend(found.into_iter().map(|problem| {
                if problem.file.exists() {
                    problem
                } else {
                    RuntimeProblem {
                        file: file.to_path_buf(),
                        ..problem
                    }
                }
            })),
        }
    }
    if !problems.is_empty() {
        return Ok(Err(problems));
    }
    Ok(Ok(RuntimeDefinition {
        key: key.clone(),
        image: TaskImage {
            base: runtime.base,
            components,
            secrets: Vec::new(),
        },
        start,
    }))
}

/// Reads the component `name` of the catalogue at `catalog`, whether or not a
/// runtime names it.
pub fn check_component(
    catalog: &Path,
    name: &str,
) -> Result<ComponentDefinition, Vec<RuntimeProblem>> {
    let dir = CatalogPaths::new(catalog).component_dir(name);
    // The runner takes every variable; the rule of the automation scripts
    // applies only when their runtime names the component.
    load_component(name, RuntimeKind::Runner, &dir, &mut BTreeMap::new())
}

/// Reads and checks the component `name` in `dir`. `targets` holds the
/// deliveries of the components before it.
fn load_component(
    name: &str,
    kind: RuntimeKind,
    dir: &Path,
    targets: &mut BTreeMap<String, String>,
) -> Result<ComponentDefinition, Vec<RuntimeProblem>> {
    let field = format!("component '{name}'");
    let in_definition = |text: String| RuntimeProblem {
        file: dir.join(COMPONENT_FILE),
        text,
    };
    let config = read_component(name, dir)
        .map_err(|problem| vec![in_definition(format!("{field}: {problem}"))])?;
    let mut problems = Vec::new();
    let files = read_component_files(dir).unwrap_or_else(|(file, problem)| {
        problems.push(RuntimeProblem {
            file,
            text: format!("{field} {COMPONENT_FILES_DIR}: {problem}"),
        });
        // Not empty: a component whose files cannot be read does have some.
        None
    });
    let mut in_config = Vec::new();
    let sealed = config.seal(name.to_string(), kind, dir, files, targets, &mut in_config);
    problems.extend(in_config.into_iter().map(in_definition));
    match sealed {
        Some(component) if problems.is_empty() => Ok(component),
        _ => Err(problems),
    }
}

/// The files of the `files/` folder of the component in `dir`, by path; empty
/// without the folder. The first one that cannot be used otherwise, with the
/// reason.
fn read_component_files(dir: &Path) -> Result<Option<Vec<ComponentFile>>, (PathBuf, String)> {
    let root = dir.join(COMPONENT_FILES_DIR);
    match std::fs::symlink_metadata(&root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Some(Vec::new())),
        Err(error) => return Err((root, format!("it cannot be read: {error}"))),
        Ok(metadata) if !metadata.is_dir() => return Err((root, "it is not a folder".to_string())),
        Ok(_) => {}
    }
    let mut files = Vec::new();
    let mut bytes = 0;
    let mut pending = vec![(root.clone(), String::new())];
    while let Some((folder, shown)) = pending.pop() {
        let unreadable =
            |error: std::io::Error| (folder.clone(), format!("it cannot be read: {error}"));
        for entry in std::fs::read_dir(&folder).map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            let file = entry.path();
            let refused = |problem: String| (file.clone(), problem);
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| refused("a file name is not UTF-8".to_string()))?;
            let path = format!("{shown}{name}");
            if !is_relative_inside(&path) {
                return Err(refused(format!("'{path}' is not a usable path")));
            }
            // The type of the entry itself: a link is never followed, so no
            // file from outside the folder gets in.
            let metadata = entry
                .metadata()
                .map_err(|error| refused(format!("'{path}' cannot be read: {error}")))?;
            if metadata.is_dir() {
                pending.push((file.clone(), format!("{path}/")));
                continue;
            }
            if !metadata.is_file() {
                return Err(refused(format!(
                    "'{path}' is a link or a special file; only files and folders inside the \
                     folder of the component are permitted"
                )));
            }
            bytes += metadata.len();
            if bytes > MAX_COMPONENT_START_BYTES {
                return Err((root, too_large()));
            }
            files.push(ComponentFile {
                executable: is_executable(&metadata),
                content: std::fs::read(&file)
                    .map_err(|error| refused(format!("'{path}' cannot be read: {error}")))?,
                path,
            });
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Some(files))
}

fn too_large() -> String {
    format!(
        "the files and the 'start' script have more than {} KiB together",
        MAX_COMPONENT_START_BYTES / 1024
    )
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    metadata.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &std::fs::Metadata) -> bool {
    false
}

fn unusable(file: &Path, problems: Vec<String>) -> RuntimeError {
    RuntimeError::Unusable {
        file: file.to_path_buf(),
        problems,
    }
}

fn runtime_dir_of(file: &Path) -> &Path {
    file.parent().unwrap_or(Path::new("."))
}

/// Reads the definition `file` of the runtime `key`, without its
/// components. For the owner's runtime, the `runtime.yaml` of an older
/// version, also next to it, is refused.
fn read_runtime_file(key: &RuntimeKey, file: &Path) -> Result<RuntimeFile, RuntimeError> {
    if key.is_owner() {
        if let Some(problem) = old_format_problem(runtime_dir_of(file)) {
            return Err(unusable(file, vec![problem]));
        }
    }
    let text = std::fs::read_to_string(file).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => RuntimeError::NotDefined {
            key: key.clone(),
            file: file.to_path_buf(),
        },
        _ => unusable(file, vec![format!("it cannot be read: {error}")]),
    })?;
    serde_yaml::from_str(&text).map_err(|error| {
        let problem = if has_old_keys(&text) {
            migration_text(file)
        } else {
            error.to_string()
        };
        unusable(file, vec![problem])
    })
}

/// The migration steps when `runtime_dir` still has the `runtime.yaml` (or
/// `runtime.yml`) of an older version, also next to the new files.
pub fn old_format_problem(runtime_dir: &Path) -> Option<String> {
    OLD_RUNTIME_FILES
        .iter()
        .map(|name| runtime_dir.join(name))
        .find(|file| file.symlink_metadata().is_ok())
        .map(|file| migration_text(&file))
}

fn has_old_keys(text: &str) -> bool {
    serde_yaml::from_str::<serde_yaml::Value>(text)
        .is_ok_and(|value| OLD_KEYS.iter().any(|key| value.get(key).is_some()))
}

fn migration_text(file: &Path) -> String {
    format!(
        "{} has the format of an older Narsor, which is not read any more. Nothing is converted. \
         Move it by hand, then delete it:\n\
         \x20   - Write 'base' and a list 'components' with only names to runtime-runner.yaml \
         (tasks) and to runtime-automation.yaml (automation scripts).\n\
         \x20   - Move each component to components/<name>/component.yaml with its 'install', \
         'version' and 'secrets'. Script paths are relative to that folder. Replace 'home' with \
         a folder 'files' and a 'start' script that copies the files.\n\
         \x20   - Make each entry of 'task_image.secrets' a component that has only this \
         secret.\n\
         \x20   - Delete the component 'narsor-cli': Narsor supplies the program to automation \
         scripts.\n\
         \x20   - Replace 'tools', also in profiles, with components that install the tool, or \
         with a base image that has it.\n\
         \x20   - Replace a component with {{ set: <prefix>/<component>/<file> }} scripts with \
         the name <prefix>/<component>. The set must supply a component.yaml in the folder of \
         the component first.",
        file.display()
    )
}

/// A runtime file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeFile {
    /// The base image. Only its syntax is checked here: `docker` pulls a
    /// tag itself.
    base: ImageSpec,
    #[serde(default)]
    components: Vec<ComponentName>,
}

/// An entry of `components`: only a name.
struct ComponentName(String);

impl<'de> Deserialize<'de> for ComponentName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match serde_yaml::Value::deserialize(deserializer)? {
            serde_yaml::Value::String(name) => Ok(Self(name)),
            _ => Err(serde::de::Error::custom(
                "an entry of 'components' is only the name of a component; define the component \
                 in components/<name>/component.yaml",
            )),
        }
    }
}

/// `component.yaml`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ComponentConfig {
    /// The install script; a component without one adds nothing to the image.
    install: Option<ScriptSource>,
    /// The script that prints the version to install.
    version: Option<ScriptSource>,
    /// The script that runs when a container starts.
    start: Option<ScriptSource>,
    /// Token store entries the component needs.
    #[serde(default)]
    secrets: Vec<ComponentSecretConfig>,
    /// The slots the owner fills with local files; only in a component of a
    /// catalog set.
    #[serde(default)]
    local_files: Vec<LocalFileSlot>,
}

/// A slot of a component of a catalog set: a place below its files that the
/// owner fills with a local file or directory, named in the set's entry of
/// `catalog-sets.yaml`. The client reads the content at a check and an
/// approval and puts it into the component's `files/` of the approved
/// version.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalFileSlot {
    /// The name the owner's mapping uses.
    pub name: String,
    /// Where the content goes, relative to the files of the component.
    pub to: String,
    /// Whether the slot may stay empty.
    #[serde(default)]
    pub optional: bool,
}

/// The slots of the `component.yaml` with the text `text`, for a reader that
/// has the text, not the folder.
pub fn local_file_slots(text: &str) -> Result<Vec<LocalFileSlot>, String> {
    serde_yaml::from_str::<ComponentConfig>(text)
        .map(|config| config.local_files)
        .map_err(|error| format!("{COMPONENT_FILE}: {error}"))
}

/// Whether `path` is `target` or lies below it; both are relative paths with
/// `/` between their parts.
pub fn is_at_or_below(path: &str, target: &str) -> bool {
    path.strip_prefix(target)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Whether `target` can be the target of a slot: a relative path below the
/// files of the component, without `~` or `.git` parts.
pub fn is_usable_slot_target(target: &str) -> bool {
    is_relative_inside(target) && target.split('/').all(|part| part != "~" && part != ".git")
}

/// Adds the problems of the slots of the component at `field` to `problems`.
/// `of_set` tells whether the component is one of a catalog set.
fn check_local_files(
    field: &str,
    slots: &[LocalFileSlot],
    of_set: bool,
    problems: &mut Vec<String>,
) {
    if slots.is_empty() {
        return;
    }
    if !of_set {
        return problems.push(format!(
            "{field} local_files: local_files is only for a component of a catalog set; put the \
             files in {COMPONENT_FILES_DIR}/"
        ));
    }
    let mut names = BTreeSet::new();
    for (index, slot) in slots.iter().enumerate() {
        let field = format!("{field} local_files[{index}]");
        let name = &slot.name;
        let target = &slot.to;
        if !is_plain_component_name(name) {
            problems.push(format!("{field}: '{name}' must match [a-z0-9][a-z0-9-]*"));
        } else if !names.insert(name.as_str()) {
            problems.push(format!("{field}: '{name}' is declared twice"));
        }
        if !is_usable_slot_target(target) {
            problems.push(format!(
                "{field}: the target '{target}' of slot '{name}' must be a relative path below \
                 the files of the component, without '.', '..', '~' or '.git' parts"
            ));
            continue;
        }
        let overlapped = slots[..index]
            .iter()
            .find(|other| is_at_or_below(target, &other.to) || is_at_or_below(&other.to, target));
        if let Some(other) = overlapped {
            problems.push(format!(
                "{field}: the target '{target}' of slot '{name}' overlaps the target '{}' of slot \
                 '{}'",
                other.to, other.name
            ));
        }
    }
}

/// Reads the `component.yaml` of the component `name` in `dir`.
fn read_component(name: &str, dir: &Path) -> Result<ComponentConfig, String> {
    let file = dir.join(COMPONENT_FILE);
    if !file.exists() {
        return Err(match split_qualified(name) {
            Some((prefix, plain)) => format!(
                "the catalog set '{prefix}' supplies no {COMPONENT_FILE} for its component \
                 '{plain}' ({} is missing)",
                file.display()
            ),
            None if name == REMOVED_NARSOR_CLI_COMPONENT => {
                "delete it from the list: Narsor supplies the program to automation scripts"
                    .to_string()
            }
            None => format!("there is no {}", file.display()),
        });
    }
    let text = read_inside(dir, COMPONENT_FILE)?;
    serde_yaml::from_str(&text).map_err(|error| format!("{COMPONENT_FILE}: {error}"))
}

impl ComponentConfig {
    /// The component with the text of its scripts read from `dir`. Adds every
    /// problem to `problems` and then gives `None`. `files` is `None` when the
    /// files cannot be used, which the caller reports. `targets` holds the
    /// deliveries of the components before it.
    fn seal(
        self,
        name: String,
        kind: RuntimeKind,
        dir: &Path,
        files: Option<Vec<ComponentFile>>,
        targets: &mut BTreeMap<String, String>,
        problems: &mut Vec<String>,
    ) -> Option<ComponentDefinition> {
        let field = format!("component '{name}'");
        let before = problems.len();
        let has_files =
            files.as_ref().is_none_or(|files| !files.is_empty()) || !self.local_files.is_empty();
        check_local_files(
            &field,
            &self.local_files,
            split_qualified(&name).is_some(),
            problems,
        );
        if self.install.is_none() && self.secrets.is_empty() && self.start.is_none() && !has_files {
            problems.push(format!(
                "{field}: it has neither an install script nor a secret, a 'start' script or a \
                 folder '{COMPONENT_FILES_DIR}' with files"
            ));
        } else if self.install.is_none() && self.version.is_some() {
            problems.push(format!(
                "{field} version: delete it, or add 'install': there is nothing to install"
            ));
        }
        let mut text = |script_field: &str, script: Option<ScriptSource>| {
            script?
                .text(dir)
                .map_err(|problem| problems.push(format!("{field} {script_field}: {problem}")))
                .ok()
        };
        let install = text("install", self.install);
        let version = text("version", self.version);
        let script = text("start", self.start);
        let files = files.unwrap_or_default();
        let bytes = script.as_ref().map_or(0, String::len)
            + files.iter().map(|file| file.content.len()).sum::<usize>();
        if bytes as u64 > MAX_COMPONENT_START_BYTES {
            problems.push(format!("{field}: {}", too_large()));
        }
        for (index, secret) in self.secrets.iter().enumerate() {
            let field = format!("{field} secrets[{index}]");
            let found = problems.len();
            secret.check(&field, targets, problems);
            if let (RuntimeKind::Automation, Some(env)) = (kind, &secret.env) {
                if problems.len() == found && !is_automation_secret_env(env) {
                    problems.push(format!(
                        "{field}: environment variable '{env}' must be [A-Z_][A-Z0-9_]* for \
                         automation scripts"
                    ));
                }
            }
        }
        (problems.len() == before).then(|| ComponentDefinition {
            image: TaskImageComponent {
                name: name.clone(),
                install,
                version,
                secrets: self
                    .secrets
                    .iter()
                    .filter_map(ComponentSecretConfig::sealed)
                    .collect(),
            },
            start: ComponentStart {
                component: name,
                script,
                files,
            },
        })
    }
}

/// A component script: a bare string is a path relative to the directory of
/// the component, `{ inline: … }` is the script text itself.
enum ScriptSource {
    Path(String),
    Inline(String),
}

impl<'de> Deserialize<'de> for ScriptSource {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Inline {
            inline: String,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Either {
            Path(String),
            Inline(Inline),
        }
        match Either::deserialize(deserializer).map_err(|_| {
            serde::de::Error::custom(
                "a script is a path relative to the folder of the component, or a mapping with \
                 'inline' and the script text",
            )
        })? {
            Either::Path(path) => Ok(Self::Path(path)),
            Either::Inline(Inline { inline }) => Ok(Self::Inline(inline)),
        }
    }
}

impl ScriptSource {
    fn text(self, dir: &Path) -> Result<String, String> {
        match self {
            Self::Inline(text) if text.trim().is_empty() => {
                Err("the inline script is blank".to_string())
            }
            Self::Inline(text) => Ok(text),
            Self::Path(path) if !is_relative_inside(&path) => Err(format!(
                "script path '{path}' must be relative to the folder of the component, without \
                 '.' or '..' components"
            )),
            Self::Path(path) => read_inside(dir, &path),
        }
    }
}

/// Reads the file `path` of the component in `dir`, refusing one that lies
/// outside `dir` once canonicalized (through a symbolic link, too).
fn read_inside(dir: &Path, path: &str) -> Result<String, String> {
    let unreadable = |error: std::io::Error| format!("'{path}' cannot be read: {error}");
    let root = dir.canonicalize().map_err(unreadable)?;
    let file = root.join(path).canonicalize().map_err(unreadable)?;
    if !file.starts_with(&root) {
        return Err(format!(
            "'{path}' lies outside the folder of the component '{}'",
            dir.display()
        ));
    }
    std::fs::read_to_string(&file).map_err(unreadable)
}

/// Environment variables the runner's contract or its scrub owns, which a
/// component secret may never be delivered as. The names of the harness API
/// keys repeat `narsor_shared::config::API_KEY_ENVS`, which the runner
/// removes from every harness environment.
fn reserved_env_problem(name: &str) -> Option<String> {
    let reserved = name.starts_with("LD_")
        || name.starts_with("NARSOR_")
        || narsor_shared::config::API_KEY_ENVS.contains(&name);
    reserved.then(|| format!("environment variable '{name}' is reserved for the runner"))
}

/// One token store entry a component needs, as `component.yaml` writes it: `{ name, env: VAR }` or
/// `{ name, file: path/under/home }`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentSecretConfig {
    /// The token store entry.
    pub name: String,
    /// Deliver as this environment variable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// Deliver as this file, relative to the private HOME.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

impl ComponentSecretConfig {
    /// How the runner receives the secret: exactly one of `env` and `file`,
    /// else the problem.
    pub fn delivery(&self) -> Result<SecretDelivery, String> {
        match (&self.env, &self.file) {
            (Some(env), None) => Ok(SecretDelivery::Env(env.clone())),
            (None, Some(file)) => Ok(SecretDelivery::File(file.clone())),
            _ => Err("set exactly one of 'env' and 'file'".to_string()),
        }
    }

    /// Adds the problems of the entry at `field` to `problems`, and refuses
    /// a target (an environment variable or a file) that an entry checked
    /// before already delivers: `targets` maps each target to that entry.
    pub(crate) fn check(
        &self,
        field: &str,
        targets: &mut BTreeMap<String, String>,
        problems: &mut Vec<String>,
    ) {
        if !is_reference_name(&self.name) {
            problems.push(format!(
                "{field}.name: '{}' is not a usable name",
                self.name
            ));
        }
        let delivery = match self.delivery() {
            Ok(delivery) => delivery,
            Err(problem) => return problems.push(format!("{field}: {problem}")),
        };
        let problem = delivery.problem().or_else(|| match &delivery {
            SecretDelivery::Env(name) => reserved_env_problem(name),
            SecretDelivery::File(_) => None,
        });
        if let Some(problem) = problem {
            return problems.push(format!("{field}: {problem}"));
        }
        let target = delivery.to_string();
        match targets.get(&target) {
            Some(first) => {
                problems.push(format!("{field}: {target} is already delivered by {first}"))
            }
            None => {
                targets.insert(target, field.to_string());
            }
        }
    }

    fn sealed(&self) -> Option<ComponentSecret> {
        Some(ComponentSecret {
            name: self.name.clone(),
            delivery: self.delivery().ok()?,
        })
    }
}

/// Why `name` is not the name of a component, if it is not:
/// `[a-z0-9][a-z0-9-]*`, or `<prefix>/<name>` for one of a catalog set.
pub fn component_name_problem(name: &str) -> Option<String> {
    let valid = match split_qualified(name) {
        Some((prefix, plain)) => {
            set_prefix_problem(prefix).is_none() && is_plain_component_name(plain)
        }
        None => is_plain_component_name(name),
    };
    (!valid).then(|| {
        format!(
            "'{name}' must match [a-z0-9][a-z0-9-]*, or be <prefix>/<name> for a component of a \
             catalog set"
        )
    })
}

/// Why `manifest` cannot be used, if it cannot. A controller asks it about
/// what the server sent: the names become paths and requests.
pub fn start_manifest_problem(manifest: &ComponentStartManifest) -> Option<String> {
    let of_component = |problem: String| {
        let component = &manifest.component;
        Some(format!("the component '{component}': {problem}"))
    };
    if let Some(problem) = component_name_problem(&manifest.component) {
        return of_component(problem);
    }
    if let Some(path) = manifest.files.keys().find(|path| !is_relative_inside(path)) {
        return of_component(format!("'{path}' is not a path inside its files"));
    }
    let files = manifest.files.values().map(|file| &file.sha256);
    let wrong = manifest
        .script
        .iter()
        .chain(files)
        .find(|sha256| !is_fingerprint(sha256))?;
    of_component(format!("'{wrong}' is not a hash"))
}

pub(crate) fn is_fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_plain_component_name(name: &str) -> bool {
    name.bytes()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Whether `path` is a non-empty relative path made only of normal
/// components. Shared with the set file of a catalog set and the paths of a
/// catalogue.
pub fn is_relative_inside(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A catalogue in a temporary directory, removed when dropped.
    struct Catalog(PathBuf);

    impl Catalog {
        /// `runtime` is the text of both runtime files.
        fn new(runtime: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("narsor-runtime-{}", uuid::Uuid::new_v4()));
            let catalog = Self(root);
            for kind in RuntimeKind::ALL {
                catalog.write(&format!("runtime/{}.yaml", kind.definition_name()), runtime);
            }
            catalog
        }

        fn with_components(names: &str) -> Self {
            Self::new(&format!(
                "base: debian:trixie-slim\ncomponents: [{names}]\n"
            ))
        }

        fn write(&self, path: &str, text: &str) -> &Self {
            let file = self.0.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
            self
        }

        fn load(&self, kind: RuntimeKind) -> Result<RuntimeDefinition, RuntimeError> {
            load_runtime(&self.0, &kind.into())
        }

        fn problems(&self, kind: RuntimeKind) -> Vec<String> {
            match self.load(kind) {
                Err(RuntimeError::Unusable { problems, .. }) => problems,
                other => panic!("not refused: {other:?}"),
            }
        }
    }

    impl Drop for Catalog {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn a_component_named_in_both_runtimes_is_the_same_in_both() {
        let catalog = Catalog::with_components("glab, jira-api");
        catalog
            .write("runtime/components/glab/install.sh", "install glab\n")
            .write(
                "runtime/components/glab/component.yaml",
                "install: install.sh\nversion: { inline: glab --version }\n\
                 secrets: [{ name: gitlab-token, env: GITLAB_TOKEN }, { name: netrc, file: .netrc }]\n",
            )
            .write(
                "runtime/components/jira-api/component.yaml",
                "secrets: [{ name: jira-token, env: JIRA_TOKEN }]\n",
            );

        let runner = catalog.load(RuntimeKind::Runner).unwrap();
        let automation = catalog.load(RuntimeKind::Automation).unwrap();

        assert_eq!(runner.image, automation.image);
        let [glab, jira] = runner.image.components.as_slice() else {
            panic!("{:?}", runner.image);
        };
        assert_eq!(glab.install.as_deref(), Some("install glab\n"));
        assert_eq!(glab.version.as_deref(), Some("glab --version"));
        assert_eq!(glab.secrets.len(), 2);
        assert_eq!((&jira.install, jira.secrets.len()), (&None, 1));
    }

    #[test]
    fn a_set_component_is_read_from_the_copy_of_the_set() {
        let catalog = Catalog::with_components("team/glab");
        catalog
            .write("sets/team/components/glab/install.sh", "from the set\n")
            .write(
                "sets/team/components/glab/component.yaml",
                "install: install.sh\n",
            );

        let runtime = catalog.load(RuntimeKind::Runner).unwrap();

        let component = &runtime.image.components[0];
        assert_eq!(component.name, "team/glab");
        assert_eq!(component.install.as_deref(), Some("from the set\n"));
    }

    fn team_runner() -> RuntimeKey {
        RuntimeKey::of_set("team", RuntimeKind::Runner)
    }

    #[test]
    fn a_set_runtime_resolves_a_plain_component_to_its_set_first_then_local() {
        let component = "install: install.sh\n";
        for (set_has, local_has, expected) in [
            (true, true, Some("team/rust")),
            (false, true, Some("rust")),
            (false, false, None),
        ] {
            let catalog = Catalog::with_components("");
            catalog.write(
                "sets/team/runtime/runner.yaml",
                "base: debian:trixie-slim\ncomponents: [rust]\n",
            );
            for (has, dir) in [
                (set_has, "sets/team/components/rust"),
                (local_has, "runtime/components/rust"),
            ] {
                if has {
                    catalog
                        .write(&format!("{dir}/component.yaml"), component)
                        .write(&format!("{dir}/install.sh"), dir);
                }
            }

            let loaded = load_runtime(&catalog.0, &team_runner());

            match expected {
                Some(name) => {
                    let runtime = loaded.unwrap();
                    assert_eq!(runtime.key, team_runner());
                    assert_eq!(runtime.image.components[0].name, name);
                }
                None => {
                    let Err(RuntimeError::Unusable { file, problems }) = loaded else {
                        panic!("not refused: {loaded:?}");
                    };
                    assert!(file.ends_with("sets/team/runtime/runner.yaml"), "{file:?}");
                    assert!(problems[0].contains("component 'rust'"), "{problems:?}");
                }
            }
        }
    }

    #[test]
    fn a_set_runtime_refuses_a_qualified_component_name() {
        for written in ["other/rust", "team/rust"] {
            let catalog = Catalog::with_components("");
            catalog
                .write(
                    "sets/team/runtime/runner.yaml",
                    &format!("base: debian:trixie-slim\ncomponents: [{written}]\n"),
                )
                .write(
                    "sets/team/components/rust/component.yaml",
                    "install: i.sh\n",
                )
                .write("sets/team/components/rust/i.sh", "x\n")
                .write(
                    "sets/other/components/rust/component.yaml",
                    "install: i.sh\n",
                )
                .write("sets/other/components/rust/i.sh", "x\n");

            let Err(RuntimeError::Unusable { problems, .. }) =
                load_runtime(&catalog.0, &team_runner())
            else {
                panic!("{written} is not refused");
            };

            assert!(
                problems[0].contains("the prefix is chosen by the instance"),
                "{written}: {problems:?}"
            );
        }
    }

    #[test]
    fn an_unusable_component_is_refused_by_name() {
        let delivered_as = |delivery: &str| {
            format!("install: {{ inline: x }}\nsecrets: [{{ name: t, {delivery} }}]\n")
        };
        let cases = [
            ("{}".to_string(), "neither an install script nor a secret"),
            (
                "install: { inline: x }\nhome: [{ from: ~/.x, to: .x }]".to_string(),
                "unknown field `home`",
            ),
            (
                "version: { inline: x }\nsecrets: [{ name: t, env: T }]".to_string(),
                "version: delete it",
            ),
            ("install: ../outside.sh".to_string(), "install: script path"),
            ("install: /etc/profile".to_string(), "install: script path"),
            ("install: missing.sh".to_string(), "install: 'missing.sh'"),
            (
                "install: { inline: ' ' }".to_string(),
                "install: the inline",
            ),
            ("install: { set: a/b/c }".to_string(), "component.yaml: "),
            (delivered_as("env: PATH"), "secrets[0]: "),
            (delivered_as("env: LD_PRELOAD"), "secrets[0]: "),
            (delivered_as("env: NARSOR_TOKEN"), "secrets[0]: "),
            (delivered_as("env: ANTHROPIC_API_KEY"), "secrets[0]: "),
            (delivered_as("file: ../x"), "secrets[0]: "),
            (delivered_as("env: X, file: x"), "secrets[0]: "),
        ];
        for (component, expected) in cases {
            let catalog = Catalog::with_components("one");
            catalog.write("runtime/components/one/component.yaml", &component);

            let problems = catalog.problems(RuntimeKind::Runner);

            assert!(
                problems.len() == 1
                    && problems[0].starts_with("component 'one'")
                    && problems[0].contains(expected),
                "{component}: {problems:?}"
            );
        }
    }

    #[test]
    fn a_name_that_leads_to_no_usable_component_is_refused() {
        let cases = [
            ("unknown", "component 'unknown': there is no "),
            ("narsor-cli", "component 'narsor-cli': delete it"),
            ("Glab", "components: 'Glab' must match"),
            ("team/../x", "components: 'team/../x' must match"),
            ("one, one", "components: 'one' is listed twice"),
            ("{ name: one }", "components: an entry"),
            ("team/bare", "component 'team/bare': the catalog set 'team'"),
            ("team/linked", "component 'team/linked' install: 'link.sh' lies outside"),
            ("one, two", "component 'two' secrets[0]: env T is already delivered by component 'one' secrets[0]"),
        ];
        let secret = "secrets: [{ name: t, env: T }]\n";
        for (names, expected) in cases {
            let catalog = Catalog::with_components(names);
            catalog
                .write("runtime/components/one/component.yaml", secret)
                .write("runtime/components/two/component.yaml", secret)
                .write("sets/team/components/bare/install.sh", "x")
                .write(
                    "sets/team/components/linked/component.yaml",
                    "install: link.sh\n",
                );
            std::os::unix::fs::symlink(
                catalog.0.join("sets/team/components/bare/install.sh"),
                catalog.0.join("sets/team/components/linked/link.sh"),
            )
            .unwrap();

            let problems = catalog.problems(RuntimeKind::Runner);

            assert!(
                problems.len() == 1 && problems[0].starts_with(expected),
                "{names}: {problems:?}"
            );
        }
    }

    #[test]
    fn files_and_the_start_script_are_read_apart_from_the_image() {
        let catalog = Catalog::with_components("notes, glab");
        catalog
            .write("runtime/components/notes/component.yaml", "start: go.sh\n")
            .write("runtime/components/notes/go.sh", "cp\n")
            .write("runtime/components/notes/files/b/run", "run\n")
            .write("runtime/components/notes/files/AGENTS.md", "# A\n")
            .write(
                "runtime/components/glab/component.yaml",
                "install: { inline: x }\n",
            );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let run = catalog.0.join("runtime/components/notes/files/b/run");
            std::fs::set_permissions(run, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let runtime = catalog.load(RuntimeKind::Runner).unwrap();

        let [notes] = runtime.start.as_slice() else {
            panic!("only 'notes' brings something: {:?}", runtime.start);
        };
        assert_eq!(notes.component, "notes");
        assert_eq!(notes.script.as_deref(), Some("cp\n"));
        let files: Vec<(&str, bool)> = notes
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.executable))
            .collect();
        assert_eq!(files, [("AGENTS.md", false), ("b/run", cfg!(unix))]);
        // A changed file must not change what a build uses.
        catalog.write("runtime/components/notes/files/AGENTS.md", "# B\n");
        let changed = catalog.load(RuntimeKind::Runner).unwrap();
        assert_eq!(changed.image, runtime.image);
        assert_ne!(changed.start, runtime.start);
    }

    fn set_component_problems(catalog: &Catalog, component: &str) -> Vec<String> {
        catalog.write("sets/team/components/home/component.yaml", component);
        match check_component(&catalog.0, "team/home") {
            Ok(_) => Vec::new(),
            Err(problems) => problems.into_iter().map(|problem| problem.text).collect(),
        }
    }

    #[test]
    fn a_local_file_target_outside_the_files_of_the_component_is_refused() {
        let catalog = Catalog::with_components("");
        for target in ["../x", "/etc/x", "~/x", "a/../b", "", ".git/config", "a/~"] {
            let component = format!("local_files: [{{ name: agents, to: '{target}' }}]\n");

            let problems = set_component_problems(&catalog, &component);

            assert!(
                problems.len() == 1
                    && problems[0].starts_with("component 'team/home' local_files[0]")
                    && problems[0].contains("'agents'")
                    && problems[0].contains(&format!("'{target}'")),
                "{target}: {problems:?}"
            );
        }
    }

    #[test]
    fn local_file_slots_that_overlap_or_repeat_a_name_are_refused() {
        let catalog = Catalog::with_components("");
        let slots = |a: &str, b: &str, second: &str| {
            format!("local_files: [{{ name: one, to: {a} }}, {{ name: {second}, to: {b} }}]\n")
        };
        for (component, expected) in [
            (
                slots(".claude", ".claude/AGENTS.md", "two"),
                Some("overlaps"),
            ),
            (slots(".claude/a", ".claude", "two"), Some("overlaps")),
            (slots("x", "x", "two"), Some("overlaps")),
            (slots("a", "b", "one"), Some("'one' is declared twice")),
            (slots("a", "b", "Two"), Some("'Two' must match")),
            (slots(".claude/a", ".claude/b", "two"), None),
            (slots(".claude/a", ".claude/ab", "two"), None),
        ] {
            let problems = set_component_problems(&catalog, &component);

            match expected {
                Some(expected) => assert!(
                    problems.len() == 1 && problems[0].contains(expected),
                    "{component}: {problems:?}"
                ),
                None => assert!(problems.is_empty(), "{component}: {problems:?}"),
            }
        }
    }

    #[test]
    fn local_files_are_content_of_a_set_component_but_refused_in_an_own_one() {
        let slot = "local_files: [{ name: agents, to: .claude/AGENTS.md, optional: true }]\n";
        let catalog = Catalog::with_components("one");
        catalog.write("runtime/components/one/component.yaml", slot);

        assert!(set_component_problems(&catalog, slot).is_empty());
        let problems = catalog.problems(RuntimeKind::Runner);
        assert!(
            problems.len() == 1 && problems[0].contains("only for a component of a catalog set"),
            "{problems:?}"
        );
    }

    /// The worker hands a script only upper-case variables; a task gets any.
    #[test]
    fn a_variable_the_worker_does_not_hand_over_is_refused_only_for_automations() {
        let catalog = Catalog::with_components("one");
        catalog.write(
            "runtime/components/one/component.yaml",
            "secrets: [{ name: t, env: npm_token }]\n",
        );

        assert!(catalog.load(RuntimeKind::Runner).is_ok());
        let problems = catalog.problems(RuntimeKind::Automation);
        assert!(problems[0].contains("'npm_token'"), "{problems:?}");
    }

    #[test]
    fn a_runtime_in_the_old_format_is_refused_with_the_migration_steps() {
        let old = "task_image:\n  base: debian:trixie-slim\n  \
                   components: [{ name: glab, install: a.sh }]\n";
        let beside = |name: &str| {
            let catalog = Catalog::with_components("");
            catalog.write(name, old);
            catalog
        };
        for catalog in [
            beside("runtime/runtime.yaml"),
            beside("runtime/runtime.yml"),
            Catalog::new(old),
        ] {
            let problems = catalog.problems(RuntimeKind::Automation);

            for step in [
                "components/<name>/component.yaml",
                "task_image.secrets",
                "'narsor-cli'",
                "'tools'",
                "{ set: ",
            ] {
                assert!(problems[0].contains(step), "{step}: {problems:?}");
            }
        }
    }

    #[test]
    fn a_runtime_without_a_file_is_not_defined() {
        let catalog = Catalog::with_components("");
        std::fs::remove_file(catalog.0.join("runtime/runtime-automation.yaml")).unwrap();

        assert!(catalog.load(RuntimeKind::Runner).is_ok());
        assert!(matches!(
            catalog.load(RuntimeKind::Automation),
            Err(RuntimeError::NotDefined { .. })
        ));
    }
}
