//! The runtime catalogue (R20), `{catalog}/runtime/runtime.yaml`.
//!
//! It names the tool packages profiles may pick from and the definition of
//! the task image (KTD8), which a client checks, builds and publishes. No
//! controller reads it. A bare-string script is a path relative to the
//! directory of `runtime.yaml`, so the scripts sit beside it in
//! `{catalog}/runtime/components/`:
//!
//! ```yaml
//! tools:
//!   gh: ghcr.io/narsor/tools/gh@sha256:…
//! task_image:
//!   base: debian:trixie-slim
//!   secrets: [{ name: db-password, env: DATABASE_PASSWORD }] # every task
//!   components:
//!     - name: glab
//!       install: components/glab.sh          # a path inside the runtime directory,
//!       version: { inline: "glab --version" } # or the script text itself
//!       secrets: [{ name: gitlab-token, env: GITLAB_TOKEN }]
//!       home: [{ from: ~/.config/glab-cli, to: .config/glab-cli }]
//!     - name: team-glab
//!       install: { set: team/glab/install.sh } # a file of a set component
//!     - name: narsor-cli                     # no script: Narsor supplies it
//! ```
//!
//! `{ set: <prefix>/<component>/<file> }` names a file of the component
//! `<component>` of the shared catalog set `<prefix>`, read from
//! `{catalog}/sets/<prefix>/components/<component>/<file>`.
//!
//! The keys `bundle` and `task_image.built` of older versions are refused
//! with a message that says to delete them: the runtime bundle comes from
//! the controller's configuration, and a built image is published through
//! the server.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use serde::{Deserialize, Deserializer, Serialize};

use crate::domain::catalog_set::{set_prefix_problem, SetItemKind};
use crate::domain::{
    is_reference_name, ComponentSecret, HomeSource, ImageReference, ImageSpec, SecretDelivery,
    TaskImage, TaskImageComponent, NARSOR_CLI_COMPONENT,
};

/// The tool packages (R20) and the global task image (KTD8).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RuntimeCatalogFile")]
pub struct RuntimeCatalog {
    /// Tool package images, by tool name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, ImageSpec>,
    /// The global task image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_image: Option<TaskImageConfig>,
}

/// `runtime.yaml` as it is read: [`RuntimeCatalog`] and the refused key
/// `bundle`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeCatalogFile {
    #[serde(default, deserialize_with = "refuse_bundle")]
    #[allow(dead_code)]
    bundle: (),
    #[serde(default)]
    tools: BTreeMap<String, ImageSpec>,
    #[serde(default)]
    task_image: Option<TaskImageConfig>,
}

impl From<RuntimeCatalogFile> for RuntimeCatalog {
    fn from(file: RuntimeCatalogFile) -> Self {
        Self {
            tools: file.tools,
            task_image: file.task_image,
        }
    }
}

/// Refuses the key `bundle` of an older `runtime.yaml`.
fn refuse_bundle<'de, D: Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(serde::de::Error::custom(
        "'bundle' is no longer read from runtime.yaml: delete it. The runtime bundle now comes \
         from the controller's configuration (NARSOR_RUNTIME_BUNDLE or runtime_bundle in the \
         Kubernetes backend configuration)",
    ))
}

/// Refuses the key `task_image.built` of an older `runtime.yaml`.
fn refuse_built<'de, D: Deserializer<'de>>(_: D) -> Result<(), D::Error> {
    Err(serde::de::Error::custom(
        "'task_image.built' is no longer read from runtime.yaml: delete it. A built task image \
         is now published through the server (`narsor-cli image build`)",
    ))
}

impl RuntimeCatalog {
    /// Every problem with the catalogue, empty when it is usable.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for (name, image) in &self.tools {
            if !is_reference_name(name) {
                problems.push(format!("tools: '{name}' is not a usable name"));
            }
            if let Err(error) = image.check() {
                problems.push(format!("tools.{name}: {error}"));
            }
        }
        if let Some(task_image) = &self.task_image {
            problems.extend(task_image.problems());
        }
        problems
    }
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

/// The global task image as `runtime.yaml` writes it: a base and the
/// components installed on it, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "TaskImageConfigFile")]
pub struct TaskImageConfig {
    /// The base image. Only its syntax is checked here: the local Docker
    /// mode lets `docker` pull a tag itself, and a backend that runs images
    /// applies the digest policy when it falls back to it (KTD9).
    pub base: ImageSpec,
    /// The components, in installation order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<ComponentConfig>,
    /// Token store entries every task of the image receives, independent
    /// of any component.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<ComponentSecretConfig>,
}

/// `task_image` as it is read: [`TaskImageConfig`] and the refused key
/// `built`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskImageConfigFile {
    base: ImageSpec,
    #[serde(default)]
    components: Vec<ComponentConfig>,
    #[serde(default)]
    secrets: Vec<ComponentSecretConfig>,
    #[serde(default, deserialize_with = "refuse_built")]
    #[allow(dead_code)]
    built: (),
}

impl From<TaskImageConfigFile> for TaskImageConfig {
    fn from(file: TaskImageConfigFile) -> Self {
        Self {
            base: file.base,
            components: file.components,
            secrets: file.secrets,
        }
    }
}

/// One component of the task image as `runtime.yaml` writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentConfig {
    /// Name, `[a-z0-9][a-z0-9-]*`, unique in the definition.
    pub name: String,
    /// The install script; only [`NARSOR_CLI_COMPONENT`] may leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<ScriptSource>,
    /// The script that prints the version to install.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<ScriptSource>,
    /// Token store entries the component needs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<ComponentSecretConfig>,
    /// Host configuration copied into the private HOME.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub home: Vec<HomeSourceConfig>,
}

/// A component script: a bare string is a path relative to the catalogue
/// directory, `{ inline: … }` is the script text itself and
/// `{ set: <prefix>/<component>/<file> }` is a file of a set component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ScriptSource {
    /// A file inside the catalogue directory.
    Path(String),
    /// The script text.
    Inline {
        /// The text.
        inline: String,
    },
    /// A file of a component of a shared catalog set.
    Set {
        /// `<prefix>/<component>/<relative file>`.
        set: String,
    },
}

impl<'de> Deserialize<'de> for ScriptSource {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Inline {
            inline: String,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Set {
            set: String,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Either {
            Path(String),
            Inline(Inline),
            Set(Set),
        }
        match Either::deserialize(deserializer).map_err(|_| {
            serde::de::Error::custom(
                "a script is a path relative to the catalogue, a mapping with 'inline' \
                 and the script text, or a mapping with 'set' and \
                 '<prefix>/<component>/<file>' of a set component",
            )
        })? {
            Either::Path(path) => Ok(Self::Path(path)),
            Either::Inline(Inline { inline }) => Ok(Self::Inline { inline }),
            Either::Set(Set { set }) => Ok(Self::Set { set }),
        }
    }
}

/// One token store entry the task image or one of its components needs, as
/// `runtime.yaml` writes it: `{ name, env: VAR }` or
/// `{ name, file: path/under/home }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// Host configuration copied into the private HOME, as `runtime.yaml`
/// writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeSourceConfig {
    /// An absolute host path, or one that starts with `~`; the controller
    /// expands `~`.
    pub from: String,
    /// The target, relative to the private HOME.
    pub to: String,
}

impl TaskImageConfig {
    /// Every problem with the definition, empty when it is usable. Each one
    /// names its field.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if let Err(error) = ImageReference::parse(&self.base.reference) {
            problems.push(format!("task_image.base: {error}"));
        }
        let mut targets = BTreeMap::new();
        for (index, secret) in self.secrets.iter().enumerate() {
            secret.check(
                &format!("task_image.secrets[{index}]"),
                &mut targets,
                &mut problems,
            );
        }
        let mut names = BTreeSet::new();
        for (index, component) in self.components.iter().enumerate() {
            let field = format!("task_image.components[{index}]");
            if !is_component_name(&component.name) {
                problems.push(format!(
                    "{field}.name: '{}' must match [a-z0-9][a-z0-9-]*",
                    component.name
                ));
            } else if !names.insert(component.name.as_str()) {
                problems.push(format!(
                    "{field}.name: '{}' is listed twice",
                    component.name
                ));
            }
            let scripts = std::iter::once(("install", component.install.as_ref()))
                .chain(std::iter::once(("version", component.version.as_ref())));
            for (script_field, script) in scripts {
                if let Some(problem) = script.and_then(ScriptSource::problem) {
                    problems.push(format!("{field}.{script_field}: {problem}"));
                }
            }
            if component.install.is_none() {
                if component.name != NARSOR_CLI_COMPONENT {
                    problems.push(format!(
                        "{field}.install: missing; only the component '{NARSOR_CLI_COMPONENT}' \
                         needs no script"
                    ));
                } else if component.version.is_some() {
                    problems.push(format!(
                        "{field}.version: delete it, or add 'install': Narsor supplies \
                         '{NARSOR_CLI_COMPONENT}' and knows its version"
                    ));
                }
            }
            for (secret_index, secret) in component.secrets.iter().enumerate() {
                secret.check(
                    &format!("{field}.secrets[{secret_index}]"),
                    &mut targets,
                    &mut problems,
                );
            }
            for (home_index, home) in component.home.iter().enumerate() {
                let field = format!("{field}.home[{home_index}]");
                if let Some(problem) = home_from_problem(&home.from) {
                    problems.push(format!("{field}.from: {problem}"));
                }
                if !is_relative_inside(&home.to) {
                    problems.push(format!(
                        "{field}.to: '{}' must be a relative path inside the private HOME, \
                         without '.' or '..' components",
                        home.to
                    ));
                }
            }
        }
        problems
    }

    /// The names of the components whose `version` script is a file of a
    /// catalog set, text that others push (KTD11). [`Self::seal`] keeps only
    /// the script texts, so a check takes the origin from here.
    pub fn set_version_scripts(&self) -> BTreeSet<String> {
        self.components
            .iter()
            .filter(|component| matches!(component.version, Some(ScriptSource::Set { .. })))
            .map(|component| component.name.clone())
            .collect()
    }

    /// The definition as a task seals it, with the text of every script
    /// read from under `script_dir`, the directory of the `runtime.yaml` in
    /// use, and every set component script from under `sets_dir`, the
    /// catalogue's sets folder (`None` for a reader without one). A script
    /// outside its directory (through a symbolic link, too) is refused.
    /// Call it on a definition without [`Self::problems`].
    pub fn seal(
        &self,
        script_dir: &Path,
        sets_dir: Option<&Path>,
    ) -> Result<TaskImage, Vec<String>> {
        let mut problems = Vec::new();
        let mut components = Vec::new();
        for (index, component) in self.components.iter().enumerate() {
            let field = format!("task_image.components[{index}]");
            let mut load = |script_field: &str, script: &ScriptSource| {
                script
                    .text(script_dir, sets_dir)
                    .map_err(|problem| problems.push(format!("{field}.{script_field}: {problem}")))
                    .ok()
            };
            // `None` when the script failed to load; `Some(None)` when the
            // component has no such script.
            let mut load_optional = |script_field: &str, script: &Option<ScriptSource>| match script
            {
                Some(script) => load(script_field, script).map(Some),
                None => Some(None),
            };
            let install = load_optional("install", &component.install);
            let version = load_optional("version", &component.version);
            let secrets = component
                .secrets
                .iter()
                .filter_map(ComponentSecretConfig::sealed)
                .collect();
            let home = component
                .home
                .iter()
                .map(|home| HomeSource {
                    from: home.from.clone(),
                    to: home.to.clone(),
                })
                .collect();
            if let (Some(install), Some(version)) = (install, version) {
                components.push(TaskImageComponent {
                    name: component.name.clone(),
                    install,
                    version,
                    secrets,
                    home,
                });
            }
        }
        if problems.is_empty() {
            Ok(TaskImage {
                base: self.base.clone(),
                components,
                secrets: self
                    .secrets
                    .iter()
                    .filter_map(ComponentSecretConfig::sealed)
                    .collect(),
            })
        } else {
            Err(problems)
        }
    }
}

impl ScriptSource {
    fn problem(&self) -> Option<String> {
        match self {
            ScriptSource::Path(path) if !is_relative_inside(path) => Some(format!(
                "script path '{path}' must be relative to the directory of runtime.yaml, \
                 without '.' or '..' components"
            )),
            ScriptSource::Inline { inline } if inline.trim().is_empty() => {
                Some("the inline script is blank".to_string())
            }
            ScriptSource::Set { set } => split_set_script(set).err(),
            _ => None,
        }
    }

    fn text(&self, script_dir: &Path, sets_dir: Option<&Path>) -> Result<String, String> {
        match self {
            ScriptSource::Inline { inline } => Ok(inline.clone()),
            ScriptSource::Path(path) => {
                read_inside(script_dir, path, path, "the runtime directory")
            }
            ScriptSource::Set { set } => {
                let (prefix, component, file) = split_set_script(set)?;
                let sets_dir = sets_dir.ok_or_else(|| {
                    format!(
                        "set component script '{set}' needs the catalogue's sets folder, \
                         which this reader does not have"
                    )
                })?;
                let component_dir = sets_dir
                    .join(prefix)
                    .join(SetItemKind::Component.key())
                    .join(component);
                read_inside(
                    &component_dir,
                    file,
                    set,
                    &format!("the folder of set component '{prefix}/{component}'"),
                )
            }
        }
    }
}

/// Reads `path` under `root`, refusing a file that lies outside `root` once
/// canonicalized (through a symbolic link, too). `shown` names the script in
/// problems and `place` names `root`.
fn read_inside(root: &Path, path: &str, shown: &str, place: &str) -> Result<String, String> {
    let unreadable = |error: std::io::Error| format!("script '{shown}' cannot be read: {error}");
    let canonical_root = root.canonicalize().map_err(unreadable)?;
    let file = canonical_root
        .join(path)
        .canonicalize()
        .map_err(unreadable)?;
    if !file.starts_with(&canonical_root) {
        return Err(format!(
            "script '{shown}' lies outside {place} '{}'",
            root.display()
        ));
    }
    std::fs::read_to_string(&file).map_err(unreadable)
}

/// The prefix, the component and the relative file of a set component
/// script `<prefix>/<component>/<file>`, else the problem.
fn split_set_script(set: &str) -> Result<(&str, &str, &str), String> {
    let shape = || {
        format!(
            "set script '{set}' must be '<prefix>/<component>/<file>': a set prefix, a \
             component name ([a-z0-9][a-z0-9-]*) and a relative file inside the component, \
             without '.' or '..' components"
        )
    };
    let (prefix, rest) = set.split_once('/').ok_or_else(shape)?;
    let (component, file) = rest.split_once('/').ok_or_else(shape)?;
    if let Some(problem) = set_prefix_problem(prefix) {
        return Err(format!("set script '{set}': prefix {problem}"));
    }
    if !is_component_name(component) || !is_relative_inside(file) {
        return Err(shape());
    }
    Ok((prefix, component, file))
}

pub(crate) fn is_fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn is_component_name(name: &str) -> bool {
    name.bytes()
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Whether `path` is a non-empty relative path made only of normal
/// components. Shared with the set file of a catalog set.
pub(crate) fn is_relative_inside(path: &str) -> bool {
    !path.is_empty()
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Why a home source's host path cannot be used, if it cannot. It must be
/// absolute or start with `~`, and must name neither a filesystem root nor
/// the Docker socket: either would hand the task the whole host.
pub(crate) fn home_from_problem(from: &str) -> Option<String> {
    let path = Path::new(from);
    if !(from.starts_with('/') || from == "~" || from.starts_with("~/")) {
        return Some(format!(
            "'{from}' must be an absolute path or start with '~/'"
        ));
    }
    if from.chars().any(char::is_control)
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Some(format!("'{from}' must not contain '.' or '..' components"));
    }
    if !path
        .components()
        .any(|part| matches!(part, Component::Normal(_)))
    {
        return Some(format!("'{from}' is a filesystem root"));
    }
    if path.file_name().is_some_and(|name| name == "docker.sock") {
        return Some(format!("'{from}' is the Docker socket"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime(yaml: &str) -> RuntimeCatalog {
        serde_yaml::from_str(yaml).expect("runtime.yaml parses")
    }

    const VALID_COMPONENT: &str = concat!(
        "    - name: glab\n",
        "      install: components/glab.sh\n",
        "      version: { inline: \"glab --version\" }\n",
        "      secrets: [{ name: gitlab-token, env: GITLAB_TOKEN }, { name: netrc, file: .netrc }]\n",
        "      home: [{ from: ~/.config/glab-cli, to: .config/glab-cli }]\n",
    );

    #[test]
    fn a_runtime_with_only_a_task_image_is_valid() {
        let runtime = runtime(&format!(
            "task_image:\n  base: debian:trixie-slim\n  \
             secrets: [{{ name: db-password, env: DATABASE_PASSWORD }}]\n  \
             components:\n{VALID_COMPONENT}"
        ));
        assert_eq!(runtime.problems(), Vec::<String>::new());
    }

    #[test]
    fn an_unusable_task_image_is_refused_with_the_field_it_names() {
        let cases = [
            (
                "components: [{ name: one, install: ../outside.sh }]",
                "components[0].install",
            ),
            (
                "components: [{ name: one, install: /etc/profile }]",
                "components[0].install",
            ),
            ("components: [{ name: Glab, install: a.sh }]", "components[0].name"),
            ("components: [{ name: glab }]", "components[0].install"),
            (
                "components: [{ name: narsor-cli, version: a.sh }]",
                "components[0].version",
            ),
            (
                "components: [{ name: one, install: a.sh, secrets: [{ name: t, env: PATH }] }]",
                "components[0].secrets[0]",
            ),
            (
                "components: [{ name: one, install: a.sh, secrets: [{ name: t, env: LD_PRELOAD }] }]",
                "components[0].secrets[0]",
            ),
            (
                "components: [{ name: one, install: a.sh, secrets: [{ name: t, env: NARSOR_TOKEN }] }]",
                "components[0].secrets[0]",
            ),
            (
                "components: [{ name: one, install: a.sh, secrets: [{ name: t, env: ANTHROPIC_API_KEY }] }]",
                "components[0].secrets[0]",
            ),
            (
                "components: [{ name: one, install: a.sh, secrets: [{ name: t, env: 1X }] }]",
                "components[0].secrets[0]",
            ),
            (
                "components: [{ name: one, install: a.sh, secrets: [{ name: t, file: ../x }] }]",
                "components[0].secrets[0]",
            ),
            (
                "components: [{ name: one, install: a.sh, secrets: [{ name: t }] }]",
                "components[0].secrets[0]",
            ),
            (
                "components: [{ name: one, install: a.sh, home: [{ from: ~/.x, to: ../x }] }]",
                "components[0].home[0].to",
            ),
            (
                "components: [{ name: one, install: a.sh, home: [{ from: /, to: x }] }]",
                "components[0].home[0].from",
            ),
            (
                "components: [{ name: one, install: a.sh, home: [{ from: /var/run/docker.sock, to: x }] }]",
                "components[0].home[0].from",
            ),
            (
                "components: [{ name: one, install: a.sh, home: [{ from: relative/x, to: x }] }]",
                "components[0].home[0].from",
            ),
            (
                "secrets: [{ name: t, env: NARSOR_TOKEN }]",
                "secrets[0]",
            ),
            (
                "secrets: [{ name: t, env: X, file: x }]",
                "secrets[0]",
            ),
        ];
        for (body, field) in cases {
            let problems = runtime(&format!(
                "task_image:\n  base: debian:trixie-slim\n  {body}\n"
            ))
            .problems();
            assert!(
                problems
                    .iter()
                    .any(|problem| problem.starts_with(&format!("task_image.{field}"))),
                "{body}: {problems:?}"
            );
        }

        let duplicates = [
            (
                "components: [{ name: one, install: a.sh }, { name: one, install: b.sh }]",
                "task_image.components[1].name: 'one' is listed twice",
            ),
            (
                "secrets: [{ name: db, env: DB_PASSWORD }]\n  components: \
                 [{ name: one, install: a.sh, secrets: [{ name: db2, env: DB_PASSWORD }] }]",
                "task_image.components[0].secrets[0]: env DB_PASSWORD is already delivered by \
                 task_image.secrets[0]",
            ),
            (
                "components: [{ name: one, install: a.sh, secrets: [{ name: a, file: .netrc }] }, \
                 { name: two, install: b.sh, secrets: [{ name: b, file: .netrc }] }]",
                "task_image.components[1].secrets[0]: file ~/.netrc is already delivered by \
                 task_image.components[0].secrets[0]",
            ),
        ];
        for (body, problem) in duplicates {
            let duplicate = runtime(&format!(
                "task_image:\n  base: debian:trixie-slim\n  {body}\n"
            ));
            assert_eq!(duplicate.problems(), vec![problem.to_string()], "{body}");
        }
    }

    fn task_image(yaml: &str) -> TaskImageConfig {
        runtime(yaml).task_image.expect("a task_image")
    }

    #[test]
    fn the_keys_of_older_versions_are_refused_with_a_message_to_delete_them() {
        let digest = format!("sha256:{}", "1".repeat(64));
        let cases = [
            (
                format!("bundle: ghcr.io/narsor/runtime@{digest}\n"),
                "'bundle'",
            ),
            (
                format!(
                    "task_image:\n  base: debian:trixie-slim\n  \
                     built: {{ image: \"r.example/t@{digest}\", fingerprint: \"{}\" }}\n",
                    "2".repeat(64)
                ),
                "'task_image.built'",
            ),
        ];
        for (yaml, key) in cases {
            let error = serde_yaml::from_str::<RuntimeCatalog>(&yaml)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(key) && error.contains("delete it"),
                "{error}"
            );
        }
    }

    const SET_COMPONENT: &str = "task_image:\n  base: debian:trixie-slim\n  \
         components: [{ name: glab, install: { set: team/glab/install.sh } }]\n";

    /// A catalogue folder with `runtime/` and a set copy
    /// `sets/team/components/glab/install.sh` holding `script`.
    fn catalog_with_set(name: &str, script: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("narsor-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let component = root.join("sets/team/components/glab");
        std::fs::create_dir_all(&component).unwrap();
        std::fs::create_dir_all(root.join("runtime")).unwrap();
        std::fs::write(component.join("install.sh"), script).unwrap();
        root
    }

    #[test]
    fn a_set_component_script_seals_with_the_text_of_the_set_copy() {
        let root = catalog_with_set("set-seal", "apt-get install -y glab\n");
        let definition = task_image(SET_COMPONENT);
        assert_eq!(definition.problems(), Vec::<String>::new());

        let sealed = definition
            .seal(&root.join("runtime"), Some(&root.join("sets")))
            .expect("the set script loads");
        assert_eq!(
            sealed.components[0].install.as_deref(),
            Some("apt-get install -y glab\n")
        );

        let without_sets = definition.seal(&root.join("runtime"), None).unwrap_err();
        assert!(
            without_sets[0].contains("needs the catalogue's sets folder"),
            "{without_sets:?}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_set_script_that_is_not_prefix_component_and_file_is_refused() {
        for set in [
            "team/glab/../x",
            "glab/install.sh",
            "team/glab",
            "Team/glab/install.sh",
            "team/Glab/install.sh",
            "team/glab//install.sh",
        ] {
            let problems = runtime(&SET_COMPONENT.replace("team/glab/install.sh", set)).problems();
            assert!(
                problems
                    .iter()
                    .any(|problem| problem.starts_with("task_image.components[0].install: set")),
                "{set}: {problems:?}"
            );
        }
        let unknown_key = serde_yaml::from_str::<RuntimeCatalog>(
            &SET_COMPONENT.replace("{ set: ", "{ other: x, set: "),
        );
        assert!(unknown_key.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_set_script_linked_out_of_its_component_folder_is_refused() {
        let root = catalog_with_set("set-escape", "true\n");
        let outside = root.join("sets/team/components/secret.sh");
        std::fs::write(&outside, "cat /etc/shadow\n").unwrap();
        let link = root.join("sets/team/components/glab/link.sh");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let problems = task_image(&SET_COMPONENT.replace("install.sh", "link.sh"))
            .seal(&root.join("runtime"), Some(&root.join("sets")))
            .unwrap_err();
        assert!(
            problems[0].contains("lies outside the folder of set component 'team/glab'"),
            "{problems:?}"
        );
        std::fs::remove_dir_all(&root).ok();
    }
}
