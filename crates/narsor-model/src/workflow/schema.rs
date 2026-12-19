//! YAML deserialization layer for workflow definitions.
//!
//! These structures mirror `docs/dev/workflow-schema.md` one to one: field names,
//! nesting and optionality are the external contract, and every struct uses
//! `#[serde(deny_unknown_fields)]` so that a typo in a key is reported instead
//! of being silently ignored.
//!
//! The structures here are deliberately dumb — no defaults are propagated and
//! no graph rules are checked. Compiling them into `crate::domain` types is the
//! job of [`crate::workflow::loader`], validating the result is the job of the
//! validator.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

pub use crate::config::duration::{parse_duration, DurationParseError};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::domain::{
    DecisionMaker, HarnessStepConfig, PromptText, SetDefinition, VariableScope, VariableSource,
    VariableType, EXIT_LABEL,
};

/// The whole workflow file (`docs/dev/workflow-schema.md` §2).
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "RawWorkflowFile")]
pub struct WorkflowFile {
    /// Unique workflow name; the loader also derives the definition id from it.
    pub name: String,

    /// Definition version.
    pub version: u32,

    /// Optional description of the workflow's purpose.
    pub description: Option<String>,

    /// Inputs required to start an execution.
    pub inputs: Vec<InputSchema>,

    /// Workflow-wide defaults.
    pub globals: Option<GlobalsSchema>,

    /// The state graph. Order is significant: without an explicit
    /// `initial: true` flag the first state is the entry point, so the mapping
    /// is kept as a vector of pairs instead of a `HashMap`.
    pub states: Vec<(String, StateSchema)>,

    /// States whose entry ends the execution, with the status each one
    /// produces (§3.5).
    pub terminal_states: TerminalStatesSchema,
}

/// The schema a file is written in (`schema` in YAML). Required; `v2` is the
/// only value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
enum SchemaVersion {
    #[serde(rename = "v2")]
    V2,
}

/// The file as it is written, before the rules that need more than one
/// state are applied.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkflowFile {
    /// Read only so that a missing or unknown `schema` is refused.
    #[allow(dead_code)]
    schema: SchemaVersion,
    name: String,
    version: u32,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    inputs: Vec<InputSchema>,
    #[serde(default)]
    globals: Option<GlobalsSchema>,
    #[serde(deserialize_with = "deserialize_ordered_states")]
    states: Vec<(String, serde_yaml::Value)>,
    #[serde(default)]
    terminal_states: TerminalStatesSchema,
}

impl TryFrom<RawWorkflowFile> for WorkflowFile {
    type Error = String;

    fn try_from(raw: RawWorkflowFile) -> Result<Self, Self::Error> {
        let states = raw
            .states
            .into_iter()
            .map(|(id, value)| parse_state(&id, value).map(|state| (id, state)))
            .collect::<Result<Vec<_>, String>>()?;
        check_terminal_states(&states, &raw.terminal_states)?;
        Ok(Self {
            name: raw.name,
            version: raw.version,
            description: raw.description,
            inputs: raw.inputs,
            globals: raw.globals,
            states,
            terminal_states: raw.terminal_states,
        })
    }
}

fn parse_state(id: &str, value: serde_yaml::Value) -> Result<StateSchema, String> {
    let state = serde_yaml::from_value::<WrittenStateSchema>(value)
        .map_err(|error| format!("states.{id}: {error}"))?
        .into_schema()
        .map_err(|error| format!("states.{id}: {error}"))?;
    if state
        .variables
        .iter()
        .any(|variable| variable.name == RESERVED_WORKSPACE_NAME)
    {
        return Err(format!(
            "states.{id}: variable '{RESERVED_WORKSPACE_NAME}' is reserved: \
             'context.{RESERVED_WORKSPACE_NAME}' holds the workspaces of the task"
        ));
    }
    Ok(state)
}

const RESERVED_WORKSPACE_NAME: &str = "workspace";

/// A terminal state ends the execution, so it has no way out.
fn check_terminal_states(
    states: &[(String, StateSchema)],
    terminal_states: &TerminalStatesSchema,
) -> Result<(), String> {
    for (id, state) in states {
        if terminal_states.contains(id) && (state.exit.is_some() || !state.choices.is_empty()) {
            return Err(format!(
                "terminal state '{id}' cannot have 'exit' or 'choices'"
            ));
        }
    }
    Ok(())
}

/// The `terminal_states` section (§3.5): a mapping from state id to the
/// status the execution ends with.
///
/// ```yaml
/// terminal_states:
///   completed: completed
///   failed: failed
/// ```
///
/// Order is preserved so that error reports follow the file.
#[derive(Debug, Clone, Default)]
pub struct TerminalStatesSchema {
    entries: Vec<(String, TerminalStatusSchema)>,
}

impl TerminalStatesSchema {
    /// Builds the section from already-parsed entries.
    pub fn new(entries: Vec<(String, TerminalStatusSchema)>) -> Self {
        Self { entries }
    }

    /// The declared state ids, in file order.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(id, _)| id.as_str())
    }

    /// Whether `id` is declared terminal.
    pub fn contains(&self, id: &str) -> bool {
        self.entries.iter().any(|(entry, _)| entry == id)
    }

    /// The status declared for `id`, if `id` is terminal.
    pub fn status_of(&self, id: &str) -> Option<TerminalStatusSchema> {
        self.entries
            .iter()
            .find(|(entry, _)| entry == id)
            .map(|(_, status)| *status)
    }
}

/// The status a terminal state produces, as written in the YAML contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalStatusSchema {
    Completed,
    Failed,
    Cancelled,
}

/// The values `terminal_states` accepts, for error messages.
pub const TERMINAL_STATUS_VALUES: &[&str] = &["completed", "failed", "cancelled"];

impl TerminalStatusSchema {
    /// Parses one declared status value.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for TerminalStatesSchema {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct TerminalStatesVisitor;

        impl<'de> Visitor<'de> for TerminalStatesVisitor {
            type Value = TerminalStatesSchema;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter
                    .write_str("a mapping from state id to one of: completed, failed, cancelled")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((id, value)) = map.next_entry::<String, String>()? {
                    let status = TerminalStatusSchema::parse(value.trim()).ok_or_else(|| {
                        de::Error::custom(format!(
                            "terminal state '{id}' declares unknown status '{value}'; permitted values are {}",
                            TERMINAL_STATUS_VALUES.join(", ")
                        ))
                    })?;
                    entries.push((id, status));
                }
                Ok(TerminalStatesSchema::new(entries))
            }
        }

        deserializer.deserialize_map(TerminalStatesVisitor)
    }
}

/// One entry of the `inputs` list (§3.1).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputSchema {
    pub name: String,

    /// `string`, `integer`, `boolean` or `repository`.
    #[serde(default, rename = "type")]
    pub param_type: ParamTypeSchema,

    #[serde(default)]
    pub required: bool,

    #[serde(default)]
    pub default: Option<serde_json::Value>,

    #[serde(default)]
    pub description: Option<String>,
}

/// Declared type of an input parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum ParamTypeSchema {
    #[default]
    String,
    Text,
    Integer,
    Boolean,
}

/// The `globals` section (§3.2).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlobalsSchema {
    /// Default timeout for a state.
    #[serde(default)]
    pub timeout: Option<DurationSecs>,

    /// Default retry policy for actions.
    #[serde(default)]
    pub retry_policy: Option<RetryPolicySchema>,

    /// Workspaces of the workflow, one repository each, in file order.
    #[serde(default, deserialize_with = "deserialize_ordered_workspaces")]
    pub workspaces: Option<Vec<RepositorySchema>>,

    /// The model tier of an agent step that names none: `small`, `medium`,
    /// `large` or `max`. The step's own `model` wins.
    #[serde(default)]
    pub default_model: Option<String>,

    /// The effort of an agent step that names none. The step's own `effort`
    /// wins.
    #[serde(default)]
    pub default_effort: Option<String>,

    /// The general ceiling: the most a step without its own ceiling may be
    /// raised to. A step's own `ceiling` field wins field by field.
    #[serde(default)]
    pub ceiling: Option<crate::domain::StepCeiling>,
}

/// Retry policy, both globally and per state (§3.2, §3.3).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryPolicySchema {
    /// Number of attempts, including the first one. Defaults to 1.
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,

    /// Delay between attempts.
    #[serde(default)]
    pub backoff: Option<DurationSecs>,
}

fn default_max_attempts() -> u32 {
    1
}

/// One entry of `globals.workspaces`.
///
/// At most one of `repository` and `path` names the source; with neither,
/// the owner chooses the repository when creating the task.
#[derive(Debug, Clone)]
pub struct RepositorySchema {
    /// The key of the entry: the label of the repository and the name of its
    /// folder in the task directory.
    pub name: String,

    /// Marks the primary repository; exactly one repository is primary.
    pub primary: bool,

    /// Branch a new task starts from (`base_branch`).
    pub base_branch: Option<String>,

    /// What the repository is for, in words for the new-task form.
    pub description: Option<String>,

    /// Where the repository comes from.
    pub source: RepositorySourceSchema,

    /// Paths captured into a checkpoint even though the repository ignores
    /// them.
    ///
    /// The one exception to "ignored files do not travel": a file a step
    /// generates, the repository ignores, and a later step needs — a
    /// generated lockfile being the usual one. Everything else is rebuilt by
    /// the worker that takes the execution over.
    ///
    /// A preserved path travels into the checkpoint bundle un-encrypted, so it
    /// must never name a file carrying secrets or credentials (e.g. `.env`) —
    /// R33 requires that nothing in the record or checkpoint carries
    /// credentials.
    pub preserve_paths: Vec<String>,
}

/// The source of a `globals.workspaces` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepositorySourceSchema {
    /// Repository id from the registry.
    Repository(String),
    /// Local folder, relative to the task directory.
    Path(String),
    /// Chosen by the owner when the task is created.
    Chosen,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRepositorySchema {
    #[serde(default)]
    primary: bool,
    #[serde(default)]
    base_branch: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    repository: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    preserve_paths: Vec<String>,
}

impl RawRepositorySchema {
    fn into_schema(self, name: String) -> Result<RepositorySchema, String> {
        let raw = self;
        let source = match (raw.repository, raw.path) {
            (Some(repository), None) => RepositorySourceSchema::Repository(repository),
            (None, Some(path)) => RepositorySourceSchema::Path(path),
            (None, None) => RepositorySourceSchema::Chosen,
            (Some(_), Some(_)) => {
                return Err(format!(
                    "workspace '{name}' takes 'repository' or 'path', not both"
                ))
            }
        };
        Ok(RepositorySchema {
            name,
            primary: raw.primary,
            base_branch: raw.base_branch,
            description: raw.description,
            source,
            preserve_paths: raw.preserve_paths,
        })
    }
}

/// The `workspaces` section of a step: which repositories the
/// step gets and where the agent starts.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepWorkspaceSchema {
    /// A repository name, or `.` for the directory holding all of them. The
    /// repository is writable unless `read` lists it.
    pub root: String,

    /// Further repositories the step may change.
    #[serde(default)]
    pub write: Vec<String>,

    /// Repositories the step may only read.
    #[serde(default)]
    pub read: Vec<String>,
}

/// A single state of the graph (§3.3), as the loader compiles it.
///
/// Each choice carries the state it leads to, and `exit` stays separate until
/// the loader turns it into the reserved choice.
#[derive(Debug, Clone)]
pub struct StateSchema {
    /// Maximum number of entries before operator intervention.
    pub max_entries: Option<u32>,
    pub description: Option<String>,

    /// Action executed on entry. Terminal states have none (§4).
    pub action: Option<ActionSchema>,

    /// Variables the step's action may set.
    pub variables: Vec<VariableSchema>,

    /// Artifacts the step's action may produce (agent and script steps
    /// only).
    pub artifacts: Vec<DefinitionSchema>,

    /// The choices of the step, each with the state it leads to, in file
    /// order.
    pub choices: Vec<ExitSchema>,

    /// The only way out of a linear step.
    pub exit: Option<ExitSchema>,

    /// Overrides `globals.timeout`.
    pub timeout: Option<DurationSecs>,

    /// Overrides `globals.retry_policy`.
    pub retry_policy: Option<RetryPolicySchema>,

    /// Marks the entry point explicitly, overriding file order (§5.1).
    pub initial: bool,

    /// The state sets its own `image`. Per-step images are not supported:
    /// the key is still read so that validation can name the step.
    pub declares_image: bool,

    /// Repositories the step gets. Without it the step gets all of them, the
    /// primary one writable.
    pub workspace: Option<StepWorkspaceSchema>,
}

/// A state as it is written.
///
/// `choices` is a mapping from label to exit object, `exit` the single exit
/// of a linear step; a step has one of them.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct WrittenStateSchema {
    #[serde(default)]
    max_entries: Option<u32>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    action: Option<ActionSchema>,
    #[serde(default)]
    variables: Vec<VariableSchema>,
    #[serde(default)]
    artifacts: Vec<DefinitionSchema>,
    #[serde(default, deserialize_with = "deserialize_ordered_choices")]
    choices: Vec<(String, ExitObjectSchema)>,
    #[serde(default)]
    exit: Option<ExitObjectSchema>,
    #[serde(default)]
    timeout: Option<DurationSecs>,
    #[serde(default)]
    retry_policy: Option<RetryPolicySchema>,
    #[serde(default)]
    initial: bool,
    #[serde(default)]
    image: Option<de::IgnoredAny>,
    #[serde(default, rename = "workspaces")]
    workspace: Option<StepWorkspaceSchema>,
}

impl WrittenStateSchema {
    /// Applies the rules of a single state and converts it.
    fn into_schema(self) -> Result<StateSchema, String> {
        if self.exit.is_some() && !self.choices.is_empty() {
            return Err("a step has 'exit' or 'choices', never both".to_string());
        }

        let mut choices = Vec::with_capacity(self.choices.len());
        for (label, object) in self.choices {
            if label == EXIT_LABEL {
                return Err(format!(
                    "'{EXIT_LABEL}' is reserved for the step's 'exit' and cannot be a choice label"
                ));
            }
            choices.push(object.into_exit(label)?);
        }
        let exit = self
            .exit
            .map(|object| object.into_exit(EXIT_LABEL.to_string()))
            .transpose()?;

        Ok(StateSchema {
            max_entries: self.max_entries,
            description: self.description,
            action: self.action,
            variables: self.variables,
            artifacts: self.artifacts,
            choices,
            exit,
            timeout: self.timeout,
            retry_policy: self.retry_policy,
            initial: self.initial,
            declares_image: self.image.is_some(),
            workspace: self.workspace,
        })
    }
}

/// A way out of a step: a choice and where it leads. The `exit` of a linear
/// step is labelled [`EXIT_LABEL`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitSchema {
    /// The choice.
    pub choice: ChoiceSchema,
    /// The state the step leads to.
    pub next: String,
}

/// An exit object as written under `choices.<label>` or `exit`: what the
/// choice requires, what it sets, and where it leads.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExitObjectSchema {
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    requires_variables: Vec<String>,
    #[serde(default)]
    requires_artifacts: Vec<String>,
    #[serde(default)]
    requires_human_approval: bool,
    #[serde(default)]
    resume_comment_field: Option<String>,
    #[serde(default)]
    set: BTreeMap<String, serde_json::Value>,
    next: String,
}

impl ExitObjectSchema {
    fn into_exit(self, label: String) -> Result<ExitSchema, String> {
        let set = parse_set(self.set).map_err(|error| format!("choice '{label}': {error}"))?;
        let choice = ChoiceSchema {
            label,
            description: self.description,
            requires_variables: self.requires_variables,
            requires_artifacts: self.requires_artifacts,
            requires_human_approval: self.requires_human_approval,
            resume_comment_field: self.resume_comment_field,
            set,
        };
        Ok(ExitSchema {
            choice,
            next: self.next,
        })
    }
}

/// Reads a `set` mapping: a name per shared variable, the reserved key
/// `local` holding a mapping of the step's own variables, and the reserved
/// key `workspace` holding, per workspace name, a mapping of the pull
/// request values to set. Every value is text, a number or a boolean.
fn parse_set(raw: BTreeMap<String, serde_json::Value>) -> Result<SetDefinition, String> {
    let mut set = SetDefinition::default();
    for (name, value) in raw {
        if name == "local" {
            let serde_json::Value::Object(locals) = value else {
                return Err("'set.local' must be a mapping of variable name to value".to_string());
            };
            for (local_name, local_value) in locals {
                check_set_value(&format!("set.local.{local_name}"), &local_value)?;
                set.local.insert(local_name, local_value);
            }
        } else if name == RESERVED_WORKSPACE_NAME {
            set.workspace = parse_set_workspace(value)?;
        } else {
            check_set_value(&format!("set.{name}"), &value)?;
            set.global.insert(name, value);
        }
    }
    Ok(set)
}

/// Reads `set.workspace`: a mapping from workspace name to a mapping of
/// value name to value. The validator checks the names.
fn parse_set_workspace(
    value: serde_json::Value,
) -> Result<BTreeMap<String, BTreeMap<String, serde_json::Value>>, String> {
    const SHAPE: &str = "'set.workspace' must be a mapping of workspace name to a mapping of \
                         value name to value";
    let serde_json::Value::Object(workspaces) = value else {
        return Err(SHAPE.to_string());
    };
    let mut parsed = BTreeMap::new();
    for (workspace, values) in workspaces {
        let serde_json::Value::Object(values) = values else {
            return Err(SHAPE.to_string());
        };
        let mut assigned = BTreeMap::new();
        for (key, value) in values {
            check_set_value(&format!("set.workspace.{workspace}.{key}"), &value)?;
            assigned.insert(key, value);
        }
        parsed.insert(workspace, assigned);
    }
    Ok(parsed)
}

fn check_set_value(field: &str, value: &serde_json::Value) -> Result<(), String> {
    match value {
        serde_json::Value::String(_)
        | serde_json::Value::Number(_)
        | serde_json::Value::Bool(_) => Ok(()),
        _ => Err(format!("'{field}' must be text, a number or true/false")),
    }
}

/// One entry of a state's `variables` list: a name, what it means, where the
/// value lives (`scope`), who supplies it (`source`), what type it has and
/// which values it accepts.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VariableSchema {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub scope: VariableScope,
    #[serde(default)]
    pub source: VariableSource,
    #[serde(default, rename = "type")]
    pub variable_type: Option<VariableType>,
    #[serde(default)]
    pub options: Vec<String>,
}

/// One entry of a state's `artifacts` list: a name and what it is.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefinitionSchema {
    pub name: String,
    pub description: String,
}

/// One choice of a state (§3.3): its label, what it means, what it
/// requires and what taking it sets. Compiles to a
/// [`crate::domain::ChoiceDefinition`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceSchema {
    pub label: String,
    pub description: Option<String>,
    pub requires_variables: Vec<String>,
    pub requires_artifacts: Vec<String>,
    pub requires_human_approval: bool,
    pub resume_comment_field: Option<String>,
    /// What taking the choice sets.
    pub set: SetDefinition,
}

/// Action configuration (§3.3.A–D).
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActionSchema {
    Agent(AgentActionSchema),
    Script(ScriptActionSchema),
    /// Removed (R5): never deserializes, so a `type: wait` step fails to
    /// load with a message that says what replaces it.
    Wait(RemovedWaitAction),
    Decision(DecisionActionSchema),
    Profile(ProfileActionSchema),
}

/// `type: decision`: a fork someone other than the step decides.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionActionSchema {
    /// `conductor` or `human`.
    pub by: DecisionMaker,

    /// What the decider is asked; templated like an agent prompt.
    pub message: PromptText,

    /// The observer queue the gate puts its wait episode on (`by: human`
    /// only).
    #[serde(default)]
    pub watch: Option<GateWatchSchema>,
}

/// The `watch` block of a `decision` step (§3.3.D).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateWatchSchema {
    /// A plain queue name; the validator refuses a template.
    pub queue: String,

    /// A flat map of names to text, each value a template rendered when the
    /// gate starts. A number or a boolean is read as its text.
    #[serde(default, deserialize_with = "flat_params")]
    pub params: BTreeMap<String, String>,
}

/// Reads `watch.params`: a flat map whose values are text, a number or a
/// boolean (read as text). A mapping, a list or a null value is refused.
fn flat_params<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    let values = Option::<BTreeMap<String, serde_yaml::Value>>::deserialize(deserializer)?;
    values
        .unwrap_or_default()
        .into_iter()
        .map(|(name, value)| {
            let text = match value {
                serde_yaml::Value::String(text) => text,
                serde_yaml::Value::Number(number) => number.to_string(),
                serde_yaml::Value::Bool(flag) => flag.to_string(),
                other => {
                    let kind = match other {
                        serde_yaml::Value::Null => "an empty value",
                        serde_yaml::Value::Sequence(_) => "a list",
                        serde_yaml::Value::Mapping(_) => "a mapping",
                        _ => "a tagged value",
                    };
                    return Err(de::Error::custom(format!(
                        "watch.params.{name} must be text, not {kind}: 'params' is a flat map \
                         of names to text"
                    )));
                }
            };
            Ok((name, text))
        })
        .collect()
}

/// The removed `wait` step type (R5). Has no value: deserializing it always
/// fails with the message that names what replaces it.
#[derive(Debug, Clone)]
pub enum RemovedWaitAction {}

/// What a workflow with a `type: wait` step is told.
pub const REMOVED_WAIT_MESSAGE: &str =
    "the 'wait' step type was removed: put a 'watch' block with a queue on a 'decision' step \
     with 'by: human' instead (docs/dev/workflow-schema.md §3.3.D); 'event_type', 'filter' and \
     'context.event' were removed with it";

impl<'de> Deserialize<'de> for RemovedWaitAction {
    fn deserialize<D>(_deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Err(de::Error::custom(REMOVED_WAIT_MESSAGE))
    }
}

/// `type: agent` (§3.3.A).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentActionSchema {
    /// Optional: an action that names no harness uses the configured default,
    /// and failing that the built-in one (D-F).
    ///
    /// `deny_unknown_fields` still catches a misspelled `harnes:`; what
    /// changes is only the status of the field being absent.
    #[serde(default)]
    pub harness: Option<String>,

    #[serde(default)]
    pub model: Option<String>,

    /// Default effort: `low`, `medium`, `high` or `max`.
    #[serde(default)]
    pub effort: Option<String>,

    /// The most a `profile` step or an escalation may raise the step to.
    #[serde(default)]
    pub ceiling: Option<crate::domain::StepCeiling>,

    pub message: PromptText,

    #[serde(default)]
    pub parameters: HashMap<String, serde_json::Value>,

    /// Extra folders mounted read-only, relative to the workspace.
    #[serde(default)]
    pub read_only_paths: Vec<String>,

    /// Whether the engine adds earlier attempts to the prompt when the step
    /// is entered again. On unless turned off.
    #[serde(default = "default_history")]
    pub history: bool,
}

fn default_history() -> bool {
    true
}

impl AgentActionSchema {
    /// The harness session settings the step declares, before `globals` fill
    /// what it leaves out. Only an agent step can be pinned: it marks a step
    /// that sets both its own model and effort.
    pub fn harness_step(&self) -> HarnessStepConfig {
        HarnessStepConfig {
            own_model_and_effort: self.model.is_some() && self.effort.is_some(),
            ..declared_harness_step(
                &self.harness,
                &self.model,
                &self.effort,
                &self.ceiling,
                &self.parameters,
                &self.read_only_paths,
            )
        }
    }
}

/// The harness fields an `agent` and a `profile` step share. The YAML
/// contract has no per-action workspace (§6 lists it as a future extension)
/// and no permission grants, so both stay unset, as does the access each
/// step decides on its own.
fn declared_harness_step(
    harness: &Option<String>,
    model: &Option<String>,
    effort: &Option<String>,
    ceiling: &Option<crate::domain::StepCeiling>,
    parameters: &HashMap<String, serde_json::Value>,
    read_only_paths: &[String],
) -> HarnessStepConfig {
    HarnessStepConfig {
        harness: harness.clone(),
        model: model.clone(),
        effort: effort.clone(),
        ceiling: ceiling.clone(),
        parameters: parameters.clone(),
        read_only_paths: read_only_paths.to_vec(),
        ..HarnessStepConfig::default()
    }
}

/// `type: profile`: an agent that proposes a model and an effort for the
/// workflow's `agent` steps. It shares the harness fields of `type: agent`
/// but has no `history`: what the step may touch comes from its `workspaces`
/// section, read-only without one.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileActionSchema {
    /// Optional, as on an agent action.
    #[serde(default)]
    pub harness: Option<String>,

    #[serde(default)]
    pub model: Option<String>,

    /// Default effort: `low`, `medium`, `high` or `max`.
    #[serde(default)]
    pub effort: Option<String>,

    /// The most an escalation may raise the step to.
    #[serde(default)]
    pub ceiling: Option<crate::domain::StepCeiling>,

    /// Where the agent finds what the work is about; the engine adds the
    /// steps to profile and the allowed values.
    pub message: PromptText,

    #[serde(default)]
    pub parameters: HashMap<String, serde_json::Value>,

    /// Extra folders mounted read-only, relative to the workspace.
    #[serde(default)]
    pub read_only_paths: Vec<String>,
}

impl ProfileActionSchema {
    /// The harness session settings the step declares, before `globals`
    /// fill what it leaves out. Access is decided by the loader, which sees
    /// the step's `workspaces` section.
    pub fn harness_step(&self) -> HarnessStepConfig {
        declared_harness_step(
            &self.harness,
            &self.model,
            &self.effort,
            &self.ceiling,
            &self.parameters,
            &self.read_only_paths,
        )
    }
}

/// `type: script` (§3.3.B).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptActionSchema {
    pub command: String,

    /// Arguments, each one a separate list entry.
    #[serde(default)]
    pub args: Vec<String>,

    #[serde(default)]
    pub env: HashMap<String, String>,

    /// Mapping from process exit code to output label.
    #[serde(default)]
    pub exit_codes: HashMap<i32, String>,

    #[serde(default)]
    pub working_dir: Option<String>,

    #[serde(default)]
    pub timeout: Option<DurationSecs>,
}

// ---------------------------------------------------------------------------
// Durations
// ---------------------------------------------------------------------------

/// A duration from the YAML contract, normalized to whole seconds.
///
/// Accepts a bare integer (seconds) or a string built from `<number><unit>`
/// groups, where the unit is `s`, `m`, `h` or `d` — for example `10s`, `30m`,
/// `2h` or `1h30m`. The domain model only ever stores seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DurationSecs(pub u64);

impl DurationSecs {
    /// Returns the duration in whole seconds.
    pub fn as_secs(self) -> u64 {
        self.0
    }
}

impl<'de> Deserialize<'de> for DurationSecs {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct DurationVisitor;

        impl<'de> Visitor<'de> for DurationVisitor {
            type Value = DurationSecs;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter
                    .write_str("a duration such as \"10s\", \"30m\", \"2h\" or a number of seconds")
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(DurationSecs(value))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                if value < 0 {
                    return Err(E::custom(format!("duration must not be negative: {value}")));
                }
                Ok(DurationSecs(value as u64))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                parse_duration(value)
                    .map(DurationSecs)
                    .map_err(|err| E::custom(err.to_string()))
            }
        }

        deserializer.deserialize_any(DurationVisitor)
    }
}

// ---------------------------------------------------------------------------
// Order-preserving state mapping
// ---------------------------------------------------------------------------

/// Deserializes `globals.workspaces`, a mapping of name to repository, keeping
/// the order of the file.
fn deserialize_ordered_workspaces<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<RepositorySchema>>, D::Error>
where
    D: Deserializer<'de>,
{
    struct WorkspacesVisitor;

    impl<'de> Visitor<'de> for WorkspacesVisitor {
        type Value = Option<Vec<RepositorySchema>>;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a mapping of workspace name to repository definition")
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut workspaces = Vec::with_capacity(map.size_hint().unwrap_or(0));
            while let Some((name, raw)) = map.next_entry::<String, RawRepositorySchema>()? {
                if workspaces
                    .iter()
                    .any(|entry: &RepositorySchema| entry.name == name)
                {
                    return Err(serde::de::Error::custom(format!(
                        "duplicate workspace '{name}'"
                    )));
                }
                workspaces.push(raw.into_schema(name).map_err(serde::de::Error::custom)?);
            }
            Ok(Some(workspaces))
        }
    }

    deserializer.deserialize_map(WorkspacesVisitor)
}

/// Deserializes the `states` mapping while preserving the order of the file.
///
/// `HashMap` would lose that order, and the order decides which state is the
/// entry point when no state is flagged `initial: true`. Each state is kept
/// as raw YAML here, so that an error in it can name the state.
fn deserialize_ordered_states<'de, D>(
    deserializer: D,
) -> Result<Vec<(String, serde_yaml::Value)>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_ordered_map(deserializer, "a mapping of state id to state definition")
}

/// Deserializes the `choices` mapping of a state, keeping the order
/// of the file: the order is how choices are listed to the agent and the
/// operator.
fn deserialize_ordered_choices<'de, D>(
    deserializer: D,
) -> Result<Vec<(String, ExitObjectSchema)>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_ordered_map(deserializer, "a mapping of choice label to exit object")
}

fn deserialize_ordered_map<'de, D, V>(
    deserializer: D,
    expecting: &'static str,
) -> Result<Vec<(String, V)>, D::Error>
where
    D: Deserializer<'de>,
    V: Deserialize<'de>,
{
    struct OrderedMapVisitor<V> {
        expecting: &'static str,
        value: std::marker::PhantomData<V>,
    }

    impl<'de, V: Deserialize<'de>> Visitor<'de> for OrderedMapVisitor<V> {
        type Value = Vec<(String, V)>;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str(self.expecting)
        }

        fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
        where
            A: MapAccess<'de>,
        {
            let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(0));
            while let Some((key, value)) = map.next_entry::<String, V>()? {
                if entries.iter().any(|(existing, _)| existing == &key) {
                    return Err(de::Error::custom(format!("duplicate entry '{key}'")));
                }
                entries.push((key, value));
            }
            Ok(entries)
        }
    }

    deserializer.deserialize_map(OrderedMapVisitor {
        expecting,
        value: std::marker::PhantomData,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_seconds_minutes_and_hours() {
        assert_eq!(parse_duration("10s").unwrap(), 10);
        assert_eq!(parse_duration("30m").unwrap(), 1800);
        assert_eq!(parse_duration("2h").unwrap(), 7200);
        assert_eq!(parse_duration("1d").unwrap(), 86_400);
    }

    #[test]
    fn parses_bare_integer_as_seconds() {
        assert_eq!(parse_duration("45").unwrap(), 45);
    }

    #[test]
    fn parses_compound_duration() {
        assert_eq!(parse_duration("1h30m").unwrap(), 5400);
    }

    #[test]
    fn ignores_surrounding_whitespace() {
        assert_eq!(parse_duration("  2h  ").unwrap(), 7200);
    }

    #[test]
    fn rejects_unknown_unit() {
        let err = parse_duration("2 hours").unwrap_err();
        assert!(matches!(err, DurationParseError::UnknownUnit { .. }));
        assert!(err.to_string().contains("hours"));
    }

    #[test]
    fn rejects_missing_number() {
        let err = parse_duration("h").unwrap_err();
        assert!(matches!(err, DurationParseError::Invalid { .. }));
    }

    #[test]
    fn rejects_empty_input() {
        assert!(matches!(
            parse_duration("   ").unwrap_err(),
            DurationParseError::Empty(_)
        ));
    }

    #[test]
    fn deserializes_duration_from_string_and_integer() {
        let from_string: DurationSecs = serde_yaml::from_str("\"30m\"").unwrap();
        assert_eq!(from_string.as_secs(), 1800);

        let from_int: DurationSecs = serde_yaml::from_str("120").unwrap();
        assert_eq!(from_int.as_secs(), 120);
    }

    #[test]
    fn deserialization_of_bad_duration_is_an_error_not_a_panic() {
        let result: Result<DurationSecs, _> = serde_yaml::from_str("\"2 hours\"");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("hours"), "unexpected message: {err}");
    }

    #[test]
    fn preserves_state_order() {
        let yaml = r#"
schema: v2
name: ordered
version: 1
states:
  first:
    description: a
  second:
    description: b
  third:
    description: c
"#;
        let file: WorkflowFile = serde_yaml::from_str(yaml).unwrap();
        let ids: Vec<&str> = file.states.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, vec!["first", "second", "third"]);
    }
}
