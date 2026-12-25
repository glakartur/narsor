//! Reads `{catalog}/automations/*/` and `{catalog}/queues/*.yaml`.
//!
//! ```text
//! automations/{name}/automation.yaml
//!     description: Adds and removes a merge request label
//!     params: [mr_url]                    # names the scripts read
//!     secrets:                            # names only, never values (R5)
//!       - {name: gitlab-token, env: GITLAB_TOKEN}
//! automations/{name}/check.sh             # required (R3)
//! automations/{name}/in.sh, out.sh        # optional
//!
//! queues/{name}.yaml
//!     automations: [gitlab-mr-label]
//!     mode: on_episodes                   # or always
//!     schedule: {cron: "*/5 * * * *"}     # or {interval_secs: 300}
//!     condition: {}                       # optional, handed to the scripts
//! ```
//!
//! The directory or file name is the identifier, as in the environment
//! catalogue. A load never fails as a whole: each file that cannot be used
//! is one [`CatalogProblem`] and the rest still load (R7, AE8). A queue that
//! names a missing or invalid automation is a problem and is not active.
//!
//! Nothing is cached. The loader records which scripts exist; the script
//! text is read with [`AutomationCatalog::script`] when a run is claimed,
//! so a change applies to the next run (R2).
//!
//! # Automations and queues of shared catalog sets
//!
//! The copy of a set, `sets/<prefix>/{automations,queues}/`, loads beside
//! the local catalogue under qualified names `<prefix>/<name>`. Its link is
//! resolved once per load, so a load never mixes two generations of a set;
//! a problem still names the file as `sets/<prefix>/…`. In a set's queue a
//! plain automation name is the set's own automation when the set has it,
//! and the local one otherwise; a qualified name is refused. A local
//! queue names a set automation by its qualified name only. A set automation
//! that declares the fetch secret of any registration in
//! `catalog-sets.yaml` is a problem and does not run.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::definition::{
    ScheduleConfig, SecretRef, MAX_CONDITION_BYTES, MAX_SCRIPT_BYTES, MAX_SECRET_REFS,
};
use crate::digest::script_digest;
use crate::domain::catalog_set::{
    qualify, resolve_reference, set_prefix_problem, split_qualified, Lookup, SetItemKind,
};
use crate::domain::observer_name::{name_like_problem, param_name_problem, queue_name_problem};
use crate::persistence::CatalogPaths;
use crate::EXTENSIONS;
use narsor_protocol::controller::ObserverMode;
use narsor_shared::catalog_paths::{AUTOMATIONS_DIR, QUEUES_DIR, SETS_DIR};

/// The definition file inside an automation directory.
pub const AUTOMATION_FILE: &str = "automation.yaml";

/// The script phases of an automation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookPhase {
    /// Runs when a gate episode enters the queue (optional).
    In,
    /// Runs on the queue schedule (required).
    Check,
    /// Runs when a gate episode leaves the queue (optional).
    Out,
}

impl HookPhase {
    /// Every phase, in run order.
    pub const ALL: [HookPhase; 3] = [Self::In, Self::Check, Self::Out];

    /// The wire name (`in`, `check`, `out`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Check => "check",
            Self::Out => "out",
        }
    }

    /// The script file of the phase inside an automation directory.
    pub fn script_file(self) -> &'static str {
        match self {
            Self::In => "in.sh",
            Self::Check => "check.sh",
            Self::Out => "out.sh",
        }
    }
}

impl fmt::Display for HookPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One valid automation of the catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Automation {
    /// The directory name.
    pub name: String,
    /// What it does, for the views.
    pub description: String,
    /// The params it reads from a queue entry.
    pub params: Vec<String>,
    /// The secrets the worker hands to its scripts, by name.
    pub secrets: Vec<SecretRef>,
    /// The phases whose script exists; `check` is always there.
    pub scripts: BTreeSet<HookPhase>,
    /// `sha256:` digest of `automation.yaml` as it was read: a stopped pair
    /// runs again when it changes.
    pub definition_digest: String,
}

impl Automation {
    /// Whether the automation has a script for `phase`.
    pub fn has(&self, phase: HookPhase) -> bool {
        self.scripts.contains(&phase)
    }
}

/// One active queue of the catalogue: every automation it names is valid.
#[derive(Debug, Clone, PartialEq)]
pub struct Queue {
    /// The file stem.
    pub name: String,
    /// The automations that serve it, in file order.
    pub automations: Vec<String>,
    /// Whether its automations run for entries only or on every tick.
    pub mode: ObserverMode,
    /// When its automations run.
    pub schedule: ScheduleConfig,
    /// Parameters handed to the scripts as they are (a JSON object).
    pub condition: serde_json::Value,
    /// `sha256:` digest of the queue file as it was read: a stopped pair
    /// runs again when it changes.
    pub definition_digest: String,
}

/// The fingerprint of one (queue, automation) pair's definition: the queue
/// file, the automation's `automation.yaml` and its `check` script, each by
/// its digest. A stopped pair runs again when it changes. An empty
/// `check_digest` stands for a script that could not be read.
pub fn pair_definition_digest(
    queue: &Queue,
    automation: &Automation,
    check_digest: &str,
) -> String {
    script_digest(
        format!(
            "{}\n{}\n{check_digest}",
            queue.definition_digest, automation.definition_digest
        )
        .as_bytes(),
    )
}

/// One catalogue file that could not be used, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogProblem {
    /// The file or directory, relative to the catalogue root.
    pub file: PathBuf,
    /// Why it is not used.
    pub reason: String,
}

impl fmt::Display for CatalogProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.file.display(), self.reason)
    }
}

/// What one load of the catalogue found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AutomationCatalogLoad {
    /// The active queues, by name.
    pub queues: BTreeMap<String, Queue>,
    /// The valid automations, by name.
    pub automations: BTreeMap<String, Automation>,
    /// Every file that was not used, in path order.
    pub problems: Vec<CatalogProblem>,
}

impl AutomationCatalogLoad {
    /// The `on_episodes` queue `name`, whose automations can answer a gate;
    /// otherwise why none can (R9, R27): the queue runs in mode `always`,
    /// its file cannot be used, or it is not in the catalogue.
    pub fn gate_queue(&self, name: &str) -> Result<&Queue, String> {
        match self.queues.get(name) {
            Some(queue) if queue.mode == ObserverMode::OnEpisodes => Ok(queue),
            Some(_) => Err(format!(
                "queue '{name}' runs its automations in mode always, which cannot answer a \
                 gate; the gate waits for a person"
            )),
            None if self
                .problems
                .iter()
                .any(|problem| problem_names_queue(&problem.file, name)) =>
            {
                Err(format!(
                    "the catalogue file of queue '{name}' cannot be used; the gate waits for a \
                     person"
                ))
            }
            None => Err(format!(
                "queue '{name}' is not in the catalogue; the gate waits for a person"
            )),
        }
    }

    /// The problem that makes the pair (`queue`, `automation`) unusable
    /// now, when one does: the queue (loaded or not) may still name the
    /// automation, which is not loaded and a file of it has a problem; or
    /// the queue is not loaded and a file of it has a problem. The pair may be
    /// back once the file is fixed, so what it has not run yet waits rather
    /// than counting as removed. A problem that leaves the pair usable (a
    /// second file of a loaded queue) holds nothing back, and a loaded
    /// queue that no longer names the automation removed it for good.
    pub fn pair_problem(&self, queue: &str, automation: &str) -> Option<&CatalogProblem> {
        let named =
            |test: &dyn Fn(&Path) -> bool| self.problems.iter().find(|problem| test(&problem.file));
        let loaded_queue = self.queues.get(queue);
        let still_named = loaded_queue
            .is_none_or(|loaded| loaded.automations.iter().any(|name| name == automation));
        // The automation's own file first: a broken automation also makes
        // every queue that names it unusable.
        if still_named && !self.automations.contains_key(automation) {
            if let Some(problem) = named(&|file| problem_names_automation(file, automation)) {
                return Some(problem);
            }
        }
        if loaded_queue.is_none() {
            return named(&|file| problem_names_queue(file, queue));
        }
        None
    }

    /// The automations of `queue` that have a `hook` script, in the queue
    /// file's order.
    pub fn automations_with(&self, queue: &Queue, hook: HookPhase) -> Vec<String> {
        queue
            .automations
            .iter()
            .filter(|name| {
                self.automations
                    .get(*name)
                    .is_some_and(|automation| automation.has(hook))
            })
            .cloned()
            .collect()
    }
}

/// Why `who`, an item of a catalog set, may not get the secrets `names`:
/// one of them fetches a set (`fetch_secrets`, see
/// [`AutomationCatalog::fetch_secrets`]). When those cannot be told, no
/// secret is given.
pub fn set_secret_problem<'a>(
    who: &str,
    mut names: impl Iterator<Item = &'a str>,
    fetch_secrets: Option<&BTreeSet<String>>,
) -> Option<String> {
    match fetch_secrets {
        Some(fetch_secrets) => names
            .find(|name| fetch_secrets.contains(*name))
            .map(|name| {
                format!(
                    "secret '{name}' is the fetch secret of a catalog set registration: {who} \
                     may not declare it"
                )
            }),
        None => names.next().map(|_| {
            format!(
                "the fetch secrets of catalog-sets.yaml cannot be read, so {who} may not \
                 declare secrets until that file is fixed"
            )
        }),
    }
}

/// The queue whose file `file` (relative to the catalogue root) is:
/// `queues/<n>.yaml` is queue `<n>`, and `sets/<prefix>/queues/<n>.yaml` is
/// queue `<prefix>/<n>` of a shared catalog set. `None` for any other file.
pub fn problem_queue_name(file: &Path) -> Option<String> {
    let stem = file.file_stem()?.to_str()?;
    let parent = file.parent()?;
    if parent == Path::new(QUEUES_DIR) {
        return Some(stem.to_string());
    }
    let prefix = set_part(parent, QUEUES_DIR)?;
    Some(qualify(prefix, stem))
}

/// Whether the catalogue file `file` (relative to the catalogue root) is the
/// file of queue `queue`, plain or qualified.
pub fn problem_names_queue(file: &Path, queue: &str) -> bool {
    problem_queue_name(file).as_deref() == Some(queue)
}

/// The file a problem names for queue `queue` when the catalogue has none:
/// `queues/<n>.yaml`, or `sets/<prefix>/queues/<n>.yaml` for a qualified
/// name.
pub fn queue_file(queue: &str) -> String {
    match split_qualified(queue) {
        Some((prefix, plain)) => format!("{SETS_DIR}/{prefix}/{QUEUES_DIR}/{plain}.yaml"),
        None => format!("{QUEUES_DIR}/{queue}.yaml"),
    }
}

/// Whether the catalogue file or directory `file` (relative to the
/// catalogue root) belongs to automation `automation`, plain or qualified.
fn problem_names_automation(file: &Path, automation: &str) -> bool {
    match split_qualified(automation) {
        Some((prefix, plain)) => file.starts_with(
            Path::new(SETS_DIR)
                .join(prefix)
                .join(AUTOMATIONS_DIR)
                .join(plain),
        ),
        None => file.starts_with(Path::new(AUTOMATIONS_DIR).join(automation)),
    }
}

/// The prefix of `dir` when it is `sets/<prefix>/<kind>`.
fn set_part<'a>(dir: &'a Path, kind: &str) -> Option<&'a str> {
    let mut parts = dir.iter().map(|part| part.to_str());
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Some(SETS_DIR)), Some(Some(prefix)), Some(Some(found)), None) if found == kind => {
            Some(prefix)
        }
        _ => None,
    }
}

/// Why a script could not be read.
#[derive(Debug, Error)]
pub enum AutomationCatalogError {
    /// The automation has no script for the phase (or does not exist).
    #[error("automation '{automation}' has no {phase} script")]
    MissingScript {
        /// The automation.
        automation: String,
        /// The phase.
        phase: HookPhase,
    },
    /// The script is there but cannot be used.
    #[error("script '{path}' cannot be used: {reason}")]
    Unusable {
        /// The script file.
        path: PathBuf,
        /// Why.
        reason: String,
    },
}

/// A script's text as read now, and its `sha256:` digest for the run history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationScript {
    /// The script text.
    pub text: String,
    /// `sha256:` digest of the text.
    pub digest: String,
}

/// The automations and queues under one catalogue root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationCatalog {
    paths: CatalogPaths,
}

// ---------------------------------------------------------------------------
// File formats
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AutomationFile {
    description: String,
    #[serde(default)]
    params: Vec<String>,
    #[serde(default)]
    secrets: Vec<SecretFile>,
}

/// `name` and `env` default to empty so that an entry carrying a `value`
/// is refused for its value, not for a missing name.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretFile {
    #[serde(default)]
    name: String,
    #[serde(default)]
    env: String,
    #[serde(default)]
    value: Option<serde_yaml::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueFile {
    automations: Vec<String>,
    mode: ObserverMode,
    schedule: ScheduleFile,
    #[serde(default)]
    condition: Option<serde_json::Value>,
    /// Removed: refused with a clear reason, see [`REMOVED_TASKS`].
    #[serde(default)]
    tasks: Option<serde_yaml::Value>,
}

/// Why a queue file with `tasks` is refused.
const REMOVED_TASKS: &str = "'tasks' is removed: a script creates a task with \
     `narsor-cli task create` and names the workflow, inputs and repositories itself";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleFile {
    #[serde(default)]
    interval_secs: Option<u64>,
    #[serde(default)]
    cron: Option<String>,
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

impl AutomationCatalog {
    /// The catalogue under `root`. Nothing is read here.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            paths: CatalogPaths::new(root),
        }
    }

    /// Reads every automation and queue now: the local ones, then those of
    /// each shared catalog set under their qualified names.
    pub fn load(&self) -> AutomationCatalogLoad {
        let mut load = AutomationCatalogLoad::default();
        let mut sources = vec![Source::local(self.paths.root())];
        sources.extend(self.set_sources(&mut load.problems));
        // Only an automation of a set is checked against the fetch secrets.
        let fetch_secrets = if sources.iter().any(|source| source.prefix.is_some()) {
            self.fetch_secrets()
        } else {
            Some(BTreeSet::new())
        };
        let mut invalid = BTreeSet::new();
        for source in &sources {
            let dir = source.dir.join(AUTOMATIONS_DIR);
            for (name, path) in self.list(source, &dir, &mut load.problems) {
                let qualified = source.qualified(&name);
                match self.read_automation(source, &name, &path, &fetch_secrets) {
                    Ok(automation) => {
                        load.automations.insert(qualified, automation);
                    }
                    Err(problem) => {
                        invalid.insert(qualified);
                        load.problems.push(problem);
                    }
                }
            }
        }
        let known = KnownAutomations {
            valid: &load.automations,
            invalid: &invalid,
        };
        let mut queues = BTreeMap::new();
        for source in &sources {
            for (stem, path) in self.queue_files(source, &mut load.problems) {
                match self.read_queue(source, &stem, &path, &known) {
                    Ok(queue) => {
                        queues.insert(queue.name.clone(), queue);
                    }
                    Err(reason) => load.problems.push(self.problem(source, &path, reason)),
                }
            }
        }
        load.queues = queues;
        load.problems.sort_by(|a, b| a.file.cmp(&b.file));
        load
    }

    /// The text of `automation`'s `phase` script as it is on disk now. A
    /// qualified name reads the script from the set's current copy.
    pub fn script(
        &self,
        automation: &str,
        phase: HookPhase,
    ) -> Result<AutomationScript, AutomationCatalogError> {
        let missing = || AutomationCatalogError::MissingScript {
            automation: automation.to_string(),
            phase,
        };
        let dir = match split_qualified(automation) {
            Some((prefix, plain))
                if set_prefix_problem(prefix).is_none()
                    && name_like_problem(plain, true).is_none() =>
            {
                self.paths
                    .sets_dir()
                    .join(prefix)
                    .join(AUTOMATIONS_DIR)
                    .join(plain)
            }
            Some(_) => return Err(missing()),
            None if name_like_problem(automation, true).is_some() => return Err(missing()),
            None => self.paths.automations_dir().join(automation),
        };
        let path = dir.join(phase.script_file());
        let unusable = |reason: String| AutomationCatalogError::Unusable {
            path: path.clone(),
            reason,
        };
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Err(missing()),
            Err(error) => return Err(unusable(error.to_string())),
        };
        if bytes.len() > MAX_SCRIPT_BYTES {
            return Err(unusable(format!(
                "it has more than {MAX_SCRIPT_BYTES} bytes"
            )));
        }
        let digest = script_digest(&bytes);
        let text = String::from_utf8(bytes).map_err(|_| unusable("it is not UTF-8".into()))?;
        Ok(AutomationScript { text, digest })
    }

    /// The copy of each shared catalog set: every entry of `sets/` that is
    /// not hidden and is named like a prefix. The link of a set is resolved
    /// once here, so one load reads all files of a set from one generation
    /// even while an update swaps the link.
    fn set_sources(&self, problems: &mut Vec<CatalogProblem>) -> Vec<Source> {
        let local = Source::local(self.paths.root());
        let sets_dir = self.paths.sets_dir();
        let mut sources = Vec::new();
        for (prefix, path) in self.list(&local, &sets_dir, problems) {
            if set_prefix_problem(&prefix).is_some() {
                continue;
            }
            match std::fs::canonicalize(&path) {
                Ok(dir) if dir.is_dir() => sources.push(Source {
                    shown: Path::new(SETS_DIR).join(&prefix),
                    prefix: Some(prefix),
                    dir,
                }),
                Ok(_) => problems.push(self.problem(
                    &local,
                    &path,
                    "not a directory: the copy of a catalog set is a directory",
                )),
                Err(error) => problems.push(self.problem(
                    &local,
                    &path,
                    format!("the copy of the catalog set cannot be read: {error}"),
                )),
            }
        }
        sources
    }

    /// The fetch secrets of the registrations in `catalog-sets.yaml`, read
    /// as loosely as possible: an entry with another problem still names
    /// its secret, so the boundary holds while the file has a typo. An
    /// absent file names none. `None` when the file is there but its
    /// secrets cannot be told: the boundary then fails closed.
    pub fn fetch_secrets(&self) -> Option<BTreeSet<String>> {
        let text = match std::fs::read_to_string(self.paths.catalog_sets_file()) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Some(BTreeSet::new()),
            Err(_) => return None,
        };
        let file = serde_yaml::from_str::<serde_yaml::Value>(&text).ok()?;
        let sets = match file.get("sets") {
            None => return Some(BTreeSet::new()),
            Some(sets) => sets.as_mapping()?,
        };
        let mut secrets = BTreeSet::new();
        for set in sets.values() {
            match set.get("secret") {
                None | Some(serde_yaml::Value::Null) => {}
                Some(serde_yaml::Value::String(secret)) => {
                    secrets.insert(secret.clone());
                }
                // A number or a mapping cannot be compared with a name.
                Some(_) => return None,
            }
        }
        Some(secrets)
    }

    fn read_automation(
        &self,
        source: &Source,
        name: &str,
        dir: &Path,
        fetch_secrets: &Option<BTreeSet<String>>,
    ) -> Result<Automation, CatalogProblem> {
        if !dir.is_dir() {
            return Err(self.problem(
                source,
                dir,
                "not a directory: an automation is a directory with automation.yaml and check.sh",
            ));
        }
        if let Some(reason) = name_like_problem(name, true) {
            return Err(self.problem(source, dir, format!("invalid automation name: {reason}")));
        }
        let file = dir.join(AUTOMATION_FILE);
        let (parsed, definition_digest): (AutomationFile, String) =
            match std::fs::read_to_string(&file) {
                Ok(text) => (
                    serde_yaml::from_str(&text)
                        .map_err(|error| self.problem(source, &file, error))?,
                    script_digest(text.as_bytes()),
                ),
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    return Err(self.problem(source, &file, "missing: every automation needs one"))
                }
                Err(error) => return Err(self.problem(source, &file, error)),
            };
        let params =
            validate_params(parsed.params).map_err(|reason| self.problem(source, &file, reason))?;
        let secrets = validate_secrets(parsed.secrets)
            .map_err(|reason| self.problem(source, &file, reason))?;
        if let Some(prefix) = &source.prefix {
            // KTD7: a set never reads the token that fetches a set. When the
            // fetch secrets cannot be told, no secret of a set is trusted.
            let refused = set_secret_problem(
                &format!("an automation of the set '{prefix}'"),
                secrets.iter().map(|secret| secret.name.as_str()),
                fetch_secrets.as_ref(),
            );
            if let Some(reason) = refused {
                return Err(self.problem(source, &file, reason));
            }
        }
        let mut scripts = BTreeSet::new();
        for phase in HookPhase::ALL {
            let script = dir.join(phase.script_file());
            match std::fs::metadata(&script) {
                Ok(meta) if !meta.is_file() => {
                    return Err(self.problem(source, &script, "not a regular file"))
                }
                Ok(meta) if meta.len() > MAX_SCRIPT_BYTES as u64 => {
                    return Err(self.problem(
                        source,
                        &script,
                        format!("the script has more than {MAX_SCRIPT_BYTES} bytes"),
                    ))
                }
                Ok(_) => {
                    scripts.insert(phase);
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    if phase == HookPhase::Check {
                        return Err(self.problem(
                            source,
                            &script,
                            "missing: every automation needs a check script",
                        ));
                    }
                }
                Err(error) => return Err(self.problem(source, &script, error)),
            }
        }
        Ok(Automation {
            name: source.qualified(name),
            description: parsed.description,
            params,
            secrets,
            scripts,
            definition_digest,
        })
    }

    fn read_queue(
        &self,
        source: &Source,
        stem: &str,
        file: &Path,
        known: &KnownAutomations<'_>,
    ) -> Result<Queue, String> {
        if let Some(reason) = queue_name_problem(stem) {
            return Err(format!("invalid queue name: {reason}"));
        }
        let text = std::fs::read_to_string(file).map_err(|error| error.to_string())?;
        let parsed: QueueFile = serde_yaml::from_str(&text).map_err(|error| error.to_string())?;
        if parsed.tasks.is_some() {
            return Err(REMOVED_TASKS.into());
        }
        if parsed.automations.is_empty() {
            return Err("'automations' must name at least one automation".into());
        }
        let mut automations = Vec::with_capacity(parsed.automations.len());
        let mut seen = BTreeSet::new();
        for written in &parsed.automations {
            let automation = known.resolve(source, written)?;
            if !seen.insert(automation.clone()) {
                return Err(format!("automation '{automation}' is listed twice"));
            }
            if known.invalid.contains(&automation) {
                return Err(format!(
                    "automation '{automation}' is invalid (see its own problem)"
                ));
            }
            if !known.valid.contains_key(&automation) {
                return Err(format!("automation '{automation}' is not in the catalogue"));
            }
            automations.push(automation);
        }
        let schedule =
            ScheduleConfig::from_parts(parsed.schedule.interval_secs, parsed.schedule.cron)
                .map_err(|error| error.to_string())?;
        let condition = validate_condition(parsed.condition)?;
        Ok(Queue {
            name: source.qualified(stem),
            automations,
            mode: parsed.mode,
            schedule,
            condition,
            definition_digest: script_digest(text.as_bytes()),
        })
    }

    /// The queue files of `source` by file stem: `.yaml` before `.yml`; any
    /// other file is not a queue and is ignored, as the environment
    /// catalogue does.
    fn queue_files(
        &self,
        source: &Source,
        problems: &mut Vec<CatalogProblem>,
    ) -> Vec<(String, PathBuf)> {
        let mut files: BTreeMap<String, PathBuf> = BTreeMap::new();
        let mut listed: Vec<(usize, String, PathBuf)> = self
            .list(source, &source.dir.join(QUEUES_DIR), problems)
            .into_iter()
            .filter_map(|(file_name, path)| {
                let (stem, extension) = file_name.rsplit_once('.')?;
                let rank = EXTENSIONS.iter().position(|ext| *ext == extension)?;
                Some((rank, stem.to_string(), path))
            })
            .collect();
        listed.sort();
        for (_, stem, path) in listed {
            match files.entry(stem) {
                std::collections::btree_map::Entry::Occupied(taken) => {
                    problems.push(self.problem(
                        source,
                        &path,
                        format!(
                            "another file already defines queue '{}'",
                            source.qualified(taken.key())
                        ),
                    ));
                }
                std::collections::btree_map::Entry::Vacant(free) => {
                    free.insert(path);
                }
            }
        }
        files.into_iter().collect()
    }

    /// The entries of `dir` by name, without hidden ones (a mounted
    /// ConfigMap holds `..data` links). An absent directory is empty.
    fn list(
        &self,
        source: &Source,
        dir: &Path,
        problems: &mut Vec<CatalogProblem>,
    ) -> Vec<(String, PathBuf)> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
            Err(error) => {
                problems.push(self.problem(source, dir, error));
                return Vec::new();
            }
        };
        let mut listed = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    problems.push(self.problem(source, dir, error));
                    continue;
                }
            };
            let path = entry.path();
            match entry.file_name().into_string() {
                Ok(name) if name.starts_with('.') => {}
                Ok(name) => listed.push((name, path)),
                Err(_) => problems.push(self.problem(source, &path, "the name is not UTF-8")),
            }
        }
        listed.sort();
        listed
    }

    /// A problem of `path`, a file read from `source`, shown relative to
    /// the catalogue root: a set file as `sets/<prefix>/…`, never as the
    /// generation folder it was read from.
    fn problem(&self, source: &Source, path: &Path, reason: impl ToString) -> CatalogProblem {
        let file = match path.strip_prefix(&source.dir) {
            Ok(relative) => source.shown.join(relative),
            Err(_) => path
                .strip_prefix(self.paths.root())
                .unwrap_or(path)
                .to_path_buf(),
        };
        CatalogProblem {
            file,
            reason: reason.to_string(),
        }
    }
}

/// Where one load reads a group of catalogue files from: the local
/// catalogue, or the copy of one shared catalog set.
struct Source {
    /// The set's prefix; `None` for the local catalogue.
    prefix: Option<String>,
    /// The folder the files are read from: the catalogue root, or the
    /// set's generation folder, resolved once per load.
    dir: PathBuf,
    /// That folder as problems show it, relative to the catalogue root:
    /// empty, or `sets/<prefix>`.
    shown: PathBuf,
}

impl Source {
    fn local(root: &Path) -> Self {
        Self {
            prefix: None,
            dir: root.to_path_buf(),
            shown: PathBuf::new(),
        }
    }

    /// The name of the item `name` of this source: qualified for a set.
    fn qualified(&self, name: &str) -> String {
        match &self.prefix {
            Some(prefix) => qualify(prefix, name),
            None => name.to_string(),
        }
    }
}

/// The automations one load found, by (qualified) name, for the queues.
struct KnownAutomations<'a> {
    valid: &'a BTreeMap<String, Automation>,
    invalid: &'a BTreeSet<String>,
}

impl KnownAutomations<'_> {
    /// Whether the load found an automation directory `name`, valid or not.
    fn is_listed(&self, name: &str) -> bool {
        self.valid.contains_key(name) || self.invalid.contains(name)
    }

    /// The automation a queue of `source` means by `written`, by the
    /// lookup rule of catalog sets ([`resolve_reference`], KTD12): in a
    /// set's queue, a plain name is the set's own automation when the set
    /// has it and the local one otherwise (AE5), and a qualified name is
    /// refused (the instance chooses the prefix). A local queue
    /// names a local automation by its plain name and a set automation by
    /// its qualified name.
    fn resolve(&self, source: &Source, written: &str) -> Result<String, String> {
        resolve_reference(
            SetItemKind::Automation.noun(),
            written,
            source
                .prefix
                .as_deref()
                .map_or(Lookup::LocalCatalog, Lookup::InSet),
            |set, plain| match set {
                Some(prefix) => self.is_listed(&qualify(prefix, plain)),
                None => self.is_listed(plain),
            },
            || self.set_prefixes(),
        )
    }

    /// The prefixes of the sets the load found an automation of.
    fn set_prefixes(&self) -> Vec<String> {
        let prefixes: BTreeSet<&str> = self
            .valid
            .keys()
            .chain(self.invalid.iter())
            .filter_map(|name| split_qualified(name).map(|(prefix, _)| prefix))
            .collect();
        prefixes.into_iter().map(str::to_string).collect()
    }
}

/// Param names follow the rule of a gate's `watch.params`: not blank, no
/// whitespace; and each is listed once.
fn validate_params(params: Vec<String>) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    for param in &params {
        if let Some(problem) = param_name_problem(param) {
            return Err(problem);
        }
        if !seen.insert(param.as_str()) {
            return Err(format!("param '{param}' is listed twice"));
        }
    }
    Ok(params)
}

fn validate_secrets(secrets: Vec<SecretFile>) -> Result<Vec<SecretRef>, String> {
    if secrets.len() > MAX_SECRET_REFS {
        return Err(format!("at most {MAX_SECRET_REFS} secrets"));
    }
    let mut envs = BTreeSet::new();
    let mut refs = Vec::with_capacity(secrets.len());
    for secret in secrets {
        if secret.value.is_some() {
            return Err(format!(
                "secret '{}' carries a value: a catalogue file names a secret, the worker \
                 reads its value from the secrets directory",
                secret.name
            ));
        }
        let secret = SecretRef {
            name: secret.name,
            env: secret.env,
        };
        secret.validate().map_err(|error| error.to_string())?;
        if !envs.insert(secret.env.clone()) {
            return Err(format!("secret env '{}' is used twice", secret.env));
        }
        refs.push(secret);
    }
    Ok(refs)
}

fn validate_condition(condition: Option<serde_json::Value>) -> Result<serde_json::Value, String> {
    let condition = condition.unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
    if !condition.is_object() {
        return Err("'condition' must be a map".into());
    }
    let len = serde_json::to_vec(&condition)
        .map(|bytes| bytes.len())
        .unwrap_or(usize::MAX);
    if len > MAX_CONDITION_BYTES {
        return Err(format!(
            "'condition' has more than {MAX_CONDITION_BYTES} bytes"
        ));
    }
    Ok(condition)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A catalogue root in the temp directory, removed on drop.
    struct Root(PathBuf);

    impl Root {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("narsor-automations-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).expect("catalogue root");
            Self(root)
        }

        fn write(&self, relative: &str, text: &str) -> &Self {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            std::fs::write(path, text).expect("write");
            self
        }

        /// An automation with a definition and the given scripts.
        fn automation(&self, name: &str, scripts: &[&str]) -> &Self {
            self.automation_in("", name, scripts)
        }

        /// An automation under `dir` (`""` or `sets/<prefix>/`).
        fn automation_in(&self, dir: &str, name: &str, scripts: &[&str]) -> &Self {
            self.write(
                &format!("{dir}automations/{name}/automation.yaml"),
                "description: test\nparams: [mr_url]\nsecrets:\n  - {name: gitlab-token, env: GITLAB_TOKEN}\n",
            );
            for script in scripts {
                self.write(
                    &format!("{dir}automations/{name}/{script}"),
                    "#!/bin/sh\nexit 0\n",
                );
            }
            self
        }

        fn queue(&self, name: &str, automation: &str) -> &Self {
            self.queue_in("", name, automation)
        }

        /// A queue under `dir` (`""` or `sets/<prefix>/`).
        fn queue_in(&self, dir: &str, name: &str, automation: &str) -> &Self {
            self.write(
                &format!("{dir}queues/{name}.yaml"),
                &format!(
                    "automations: [{automation}]\nmode: on_episodes\nschedule: {{cron: \"*/5 * * * *\"}}\n"
                ),
            )
        }

        /// The copy of the set `prefix`, as a sync leaves it: `sets/<prefix>`
        /// is a relative link to a generation folder.
        fn set(&self, prefix: &str) -> &Self {
            let generation = format!(".generations/{prefix}/g1");
            std::fs::create_dir_all(self.0.join("sets").join(&generation)).expect("generation");
            std::os::unix::fs::symlink(&generation, self.0.join("sets").join(prefix))
                .expect("set link");
            self
        }

        fn load(&self) -> AutomationCatalogLoad {
            AutomationCatalog::new(&self.0).load()
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn problem_files(load: &AutomationCatalogLoad) -> Vec<String> {
        load.problems
            .iter()
            .map(|problem| problem.file.display().to_string())
            .collect()
    }

    #[test]
    fn loads_a_queue_served_by_an_automation_with_all_three_scripts() {
        let root = Root::new();
        root.automation("gitlab-mr-label", &["in.sh", "check.sh", "out.sh"])
            .queue("mr-review", "gitlab-mr-label");

        let load = root.load();

        assert_eq!(load.problems, Vec::new());
        let queue = &load.queues["mr-review"];
        assert_eq!(queue.automations, vec!["gitlab-mr-label".to_string()]);
        assert_eq!(queue.mode, ObserverMode::OnEpisodes);
        assert_eq!(
            queue.schedule.cron().map(|cron| cron.to_string()),
            Some("*/5 * * * *".into())
        );
        let automation = &load.automations["gitlab-mr-label"];
        assert!(HookPhase::ALL.iter().all(|phase| automation.has(*phase)));
        assert_eq!(automation.params, vec!["mr_url".to_string()]);
        assert_eq!(automation.secrets[0].env, "GITLAB_TOKEN");
    }

    #[test]
    fn a_queue_naming_a_missing_automation_is_not_active_and_others_still_load() {
        let root = Root::new();
        root.automation("gitlab-mr-label", &["check.sh"])
            .queue("mr-review", "gitlab-mr-label")
            .queue("x", "missing-automation");

        let load = root.load();

        assert_eq!(load.queues.keys().collect::<Vec<_>>(), vec!["mr-review"]);
        assert_eq!(problem_files(&load), vec!["queues/x.yaml"]);
        assert!(load.problems[0].reason.contains("missing-automation"));
    }

    /// A case name, what it writes beside a valid queue, the problem file
    /// and a part of the reason.
    type BadFileCase = (&'static str, fn(&Root), &'static str, &'static str);

    #[test]
    fn each_bad_file_is_one_problem_and_the_rest_loads() {
        let cases: [BadFileCase; 6] = [
            (
                "automation without check.sh",
                |root| {
                    root.automation("broken", &["in.sh"]);
                },
                "automations/broken/check.sh",
                "check script",
            ),
            (
                "cron with a seconds field",
                |root| {
                    root.write(
                        "queues/bad.yaml",
                        "automations: [ok]\nmode: on_episodes\nschedule: {cron: \"0 */5 * * * *\"}\n",
                    );
                },
                "queues/bad.yaml",
                "seconds field",
            ),
            (
                "YAML parse error",
                |root| {
                    root.write("queues/bad.yaml", "automations: [ok\nmode: :\n");
                },
                "queues/bad.yaml",
                "",
            ),
            (
                "secret carrying a value",
                |root| {
                    root.write(
                        "automations/leaky/automation.yaml",
                        "description: x\nsecrets:\n  - {name: token, env: TOKEN, value: hunter2}\n",
                    )
                    .write("automations/leaky/check.sh", "exit 0\n");
                },
                "automations/leaky/automation.yaml",
                "carries a value",
            ),
            (
                "queue file with the removed 'tasks'",
                |root| {
                    root.write(
                        "queues/bad.yaml",
                        "automations: [ok]\nmode: always\nschedule: {interval_secs: 300}\ntasks: {workflow_id: nope}\n",
                    );
                },
                "queues/bad.yaml",
                "'tasks' is removed",
            ),
            (
                "unknown field",
                |root| {
                    root.write(
                        "queues/bad.yaml",
                        "automations: [ok]\nmode: always\nschedule: {interval_secs: 300}\npaused: true\n",
                    );
                },
                "queues/bad.yaml",
                "unknown field",
            ),
        ];
        for (case, write_bad, file, reason) in cases {
            let root = Root::new();
            root.automation("ok", &["check.sh"]).queue("good", "ok");
            write_bad(&root);

            let load = root.load();

            assert_eq!(problem_files(&load), vec![file], "{case}");
            assert!(
                load.problems[0].reason.contains(reason),
                "{case}: {}",
                load.problems[0]
            );
            assert!(load.queues.contains_key("good"), "{case}");
            assert!(!load.queues.contains_key("bad"), "{case}");
        }
    }

    #[test]
    fn an_absent_catalogue_has_no_queues_and_no_problems() {
        let root = Root::new();

        assert_eq!(root.load(), AutomationCatalogLoad::default());
    }

    #[test]
    fn a_script_is_read_as_it_is_now_and_a_missing_phase_is_refused() {
        let root = Root::new();
        root.automation("gitlab-mr-label", &["check.sh"]);
        let catalog = AutomationCatalog::new(&root.0);
        let first = catalog
            .script("gitlab-mr-label", HookPhase::Check)
            .expect("check");

        root.write(
            "automations/gitlab-mr-label/check.sh",
            "#!/bin/sh\nexit 1\n",
        );
        let second = catalog
            .script("gitlab-mr-label", HookPhase::Check)
            .expect("check");

        assert_eq!(second.text, "#!/bin/sh\nexit 1\n");
        assert_ne!(first.digest, second.digest);
        assert!(matches!(
            catalog.script("gitlab-mr-label", HookPhase::In),
            Err(AutomationCatalogError::MissingScript { .. })
        ));
    }

    #[test]
    fn a_set_queue_names_plain_automations_and_a_local_queue_names_set_ones_qualified() {
        let root = Root::new();
        root.set("team")
            .automation("ci-green", &["check.sh"])
            .automation("local-only", &["check.sh"])
            .automation_in("sets/team/", "ci-green", &["check.sh"])
            .automation_in("sets/team/", "deploy", &["check.sh"])
            .queue_in("sets/team/", "review", "ci-green")
            .queue_in("sets/team/", "fallback", "local-only")
            .queue_in("sets/team/", "prefixed", "team/deploy")
            .queue("gate", "team/ci-green")
            .queue("ship", "deploy");

        let load = root.load();

        assert_eq!(
            problem_files(&load),
            ["queues/ship.yaml", "sets/team/queues/prefixed.yaml"]
        );
        let reason = |file: &str| {
            let problem = load.problems.iter().find(|p| p.file == Path::new(file));
            problem.unwrap().reason.clone()
        };
        assert!(
            reason("queues/ship.yaml").contains("by its qualified name: team/deploy"),
            "{}",
            reason("queues/ship.yaml")
        );
        assert!(reason("sets/team/queues/prefixed.yaml").contains("chosen by the instance"));
        assert_eq!(load.queues["team/review"].automations, ["team/ci-green"]);
        assert_eq!(load.queues["team/review"].name, "team/review");
        assert_eq!(load.queues["team/fallback"].automations, ["local-only"]);
        assert_eq!(load.queues["gate"].automations, ["team/ci-green"]);
        assert_eq!(load.automations["team/ci-green"].name, "team/ci-green");
        assert!(load.automations.contains_key("ci-green"));
    }

    #[test]
    fn a_set_automation_with_secrets_does_not_run_while_the_fetch_secrets_are_unknown() {
        // The boundary fails closed: a registration file that cannot be read
        // may hide the fetch secret the automation declares.
        for registrations in ["sets: [", "sets:\n  team: {secret: 42}\n"] {
            let root = Root::new();
            root.set("team")
                .write("catalog-sets.yaml", registrations)
                .write(
                    "sets/team/automations/keyed/automation.yaml",
                    "description: x\nsecrets:\n  - {name: any, env: TOKEN}\n",
                )
                .write("sets/team/automations/keyed/check.sh", "exit 0\n")
                .write(
                    "sets/team/automations/plain/automation.yaml",
                    "description: x\n",
                )
                .write("sets/team/automations/plain/check.sh", "exit 0\n");

            let load = root.load();

            assert_eq!(
                problem_files(&load),
                ["sets/team/automations/keyed/automation.yaml"],
                "{registrations}"
            );
            assert!(
                load.automations.contains_key("team/plain"),
                "{registrations}"
            );
        }
    }

    #[test]
    fn a_bad_set_file_is_a_problem_of_its_item_named_by_the_set_path() {
        let root = Root::new();
        root.set("team")
            .write(
                "catalog-sets.yaml",
                "sets:\n  other: {url: u, file: f.yaml, secret: team-git, typo: x}\n",
            )
            .automation("ok", &["check.sh"])
            .queue("good", "ok")
            .write(
                "sets/team/automations/leaky/automation.yaml",
                "description: x\nsecrets:\n  - {name: team-git, env: TOKEN}\n",
            )
            .write("sets/team/automations/leaky/check.sh", "exit 0\n")
            .queue_in("sets/team/", "leaks", "leaky")
            .queue_in("sets/team/", "foreign", "other/x")
            .queue_in("sets/team/", "review", "ci-green")
            .write(
                "sets/team/queues/broken.yaml",
                "automations: [ok\nmode: :\n",
            );

        let load = root.load();

        assert_eq!(
            problem_files(&load),
            [
                "sets/team/automations/leaky/automation.yaml",
                "sets/team/queues/broken.yaml",
                "sets/team/queues/foreign.yaml",
                "sets/team/queues/leaks.yaml",
                "sets/team/queues/review.yaml",
            ]
        );
        let reason = |file: &str| {
            load.problems
                .iter()
                .find(|problem| problem.file == Path::new(file))
                .map(|problem| problem.reason.clone())
                .unwrap()
        };
        assert!(
            reason("sets/team/automations/leaky/automation.yaml")
                .contains("secret 'team-git' is the fetch secret of a catalog set registration"),
            "{}",
            reason("sets/team/automations/leaky/automation.yaml")
        );
        assert!(reason("sets/team/queues/foreign.yaml").contains("'other/x'"));
        // AE3: the set no longer has `ci-green`, and no local one exists.
        assert!(reason("sets/team/queues/review.yaml").contains("not in the catalogue"));
        assert_eq!(load.queues.keys().collect::<Vec<_>>(), ["good"]);
        assert!(load
            .gate_queue("team/broken")
            .unwrap_err()
            .contains("cannot be used"));
        assert_eq!(
            load.pair_problem("team/leaks", "team/leaky")
                .map(|p| &p.file),
            Some(&PathBuf::from(
                "sets/team/automations/leaky/automation.yaml"
            ))
        );
    }

    #[test]
    fn a_set_script_is_read_from_the_set_copy() {
        let root = Root::new();
        root.set("team")
            .automation_in("sets/team/", "ci-green", &["check.sh"])
            .write("sets/team/automations/ci-green/check.sh", "echo set\n");
        let catalog = AutomationCatalog::new(&root.0);

        let script = catalog
            .script("team/ci-green", HookPhase::Check)
            .expect("check");

        assert_eq!(script.text, "echo set\n");
        for missing in ["other/ci-green", "Team/ci-green", "team/ci-green/x"] {
            assert!(
                matches!(
                    catalog.script(missing, HookPhase::Check),
                    Err(AutomationCatalogError::MissingScript { .. })
                ),
                "{missing}"
            );
        }
    }
}
