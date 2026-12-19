//! Compilation of a YAML workflow file into the domain model.
//!
//! The loader reads the file, deserializes it into [`crate::workflow::schema`]
//! structures and then compiles those into a [`WorkflowDefinition`]:
//!
//! * `globals.timeout` and `globals.retry_policy` are propagated as per-state
//!   defaults; a value declared on the state itself always wins,
//! * `terminal_states` is turned into the `terminal` flag on each named state,
//!   together with the `terminal_status` the entry declares (§3.5),
//! * `initial_state` is the state flagged `initial: true`, or — with no such
//!   flag — the first state in file order,
//! * repositories belong to an execution, not to a state: `globals.workspaces`
//!   becomes the definition's repository list,
//! * the `next` of each choice becomes a transition, and a linear step's
//!   `exit` becomes its only choice, labelled [`EXIT_LABEL`].
//!
//! No graph rules are checked here: an entry of `terminal_states` that names a
//! state which does not exist is carried through without complaint, and
//! reporting it is the validator's job.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::domain::{
    ActionConfig, AgentActionConfig, ArtifactDefinition, ChoiceDefinition, DecisionActionConfig,
    GateWatchConfig, GlobalsConfig, InputParameter, ParamType, ProfileActionConfig,
    RepositoryDefinition, RepositorySource, RetryPolicy, ScriptActionConfig, State, StepWorkspace,
    TerminalStatus, VariableDefinition, WorkflowDefinition, WorkspaceAccess, EXIT_LABEL,
};

use super::schema::{
    ActionSchema, ChoiceSchema, ExitSchema, GlobalsSchema, InputSchema, ParamTypeSchema,
    RepositorySchema, RepositorySourceSchema, RetryPolicySchema, StateSchema, StepWorkspaceSchema,
    TerminalStatusSchema, VariableSchema, WorkflowFile,
};
use super::source;

/// Errors that can occur while loading a workflow definition from YAML.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("failed to read workflow file '{path}'")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse workflow file '{path}': {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_yaml::Error,
    },

    #[error("failed to parse workflow definition: {0}")]
    ParseInline(#[source] serde_yaml::Error),

    #[error("workflow '{0}' declares no states")]
    NoStates(String),

    /// A queue or repository name the definition cannot use, by the lookup
    /// rule of catalog sets: another set's item named in a set, or a plain
    /// name more than one set has.
    #[error("{0}")]
    Reference(String),
}

/// Loads and compiles a workflow definition from a YAML file.
pub fn load_from_file<P: AsRef<Path>>(path: P) -> Result<WorkflowDefinition, LoadError> {
    let path = path.as_ref();
    let contents = std::fs::read_to_string(path).map_err(|source| LoadError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    let file = source::parse(&contents).map_err(|source| LoadError::Parse {
        path: path.to_path_buf(),
        source,
    })?;

    compile(file)
}

/// Loads and compiles a workflow definition from a YAML string.
pub fn load_from_str(yaml: &str) -> Result<WorkflowDefinition, LoadError> {
    let file = source::parse(yaml).map_err(LoadError::ParseInline)?;
    compile(file)
}

/// Compiles an already deserialized workflow file into the domain model.
pub fn compile(file: WorkflowFile) -> Result<WorkflowDefinition, LoadError> {
    if file.states.is_empty() {
        return Err(LoadError::NoStates(file.name));
    }

    let globals = file.globals.unwrap_or_default();
    let default_timeout_secs = globals.timeout.map(|d| d.as_secs());
    let default_retry_policy = globals.retry_policy.as_ref().map(compile_retry_policy);
    let repositories: Vec<RepositoryDefinition> = globals
        .workspaces
        .iter()
        .flatten()
        .map(compile_repository)
        .collect();

    let initial_state = file
        .states
        .iter()
        .find(|(_, state)| state.initial)
        .map(|(id, _)| id.clone())
        .unwrap_or_else(|| file.states[0].0.clone());

    let mut states = HashMap::with_capacity(file.states.len());
    for (id, state) in file.states {
        let terminal = file.terminal_states.contains(&id);
        let terminal_status = file
            .terminal_states
            .status_of(&id)
            .map(compile_terminal_status);
        let compiled = compile_state(
            id.clone(),
            state,
            terminal,
            terminal_status,
            default_timeout_secs,
            default_retry_policy.as_ref(),
        );
        states.insert(id, compiled);
    }

    let mut definition = WorkflowDefinition {
        // The YAML contract has no id; the name is declared unique, so it is
        // the only stable identifier available at load time.
        id: file.name.clone(),
        name: file.name,
        version: file.version,
        description: file.description,
        inputs: file.inputs.into_iter().map(compile_input).collect(),
        globals: compile_globals(&globals),
        repositories,
        states,
        initial_state,
    };
    definition.inherit_global_defaults();
    Ok(definition)
}

fn compile_globals(globals: &GlobalsSchema) -> GlobalsConfig {
    GlobalsConfig {
        timeout_secs: globals.timeout.map(|d| d.as_secs()),
        retry_policy: globals.retry_policy.as_ref().map(compile_retry_policy),
        default_model: globals.default_model.clone(),
        default_effort: globals.default_effort.clone(),
        ceiling: globals.ceiling.clone(),
    }
}

fn compile_repository(repository: &RepositorySchema) -> RepositoryDefinition {
    RepositoryDefinition {
        name: repository.name.clone(),
        primary: repository.primary,
        base_branch: repository.base_branch.clone(),
        description: repository.description.clone(),
        source: match &repository.source {
            RepositorySourceSchema::Repository(repository) => RepositorySource::Git {
                repository: repository.clone(),
            },
            RepositorySourceSchema::Path(path) => RepositorySource::Local { path: path.clone() },
            RepositorySourceSchema::Chosen => RepositorySource::Chosen,
        },
        preserve_paths: repository.preserve_paths.clone(),
    }
}

fn compile_retry_policy(policy: &RetryPolicySchema) -> RetryPolicy {
    RetryPolicy {
        max_attempts: policy.max_attempts,
        backoff_secs: policy.backoff.map(|d| d.as_secs()).unwrap_or(0),
        ..RetryPolicy::default()
    }
}

fn compile_input(input: InputSchema) -> InputParameter {
    InputParameter {
        name: input.name,
        param_type: match input.param_type {
            ParamTypeSchema::String => ParamType::String,
            ParamTypeSchema::Text => ParamType::Text,
            ParamTypeSchema::Integer => ParamType::Integer,
            ParamTypeSchema::Boolean => ParamType::Boolean,
        },
        required: input.required,
        default: input.default,
        description: input.description,
    }
}

/// Maps a declared status from the YAML layer onto the domain enum.
fn compile_terminal_status(status: TerminalStatusSchema) -> TerminalStatus {
    match status {
        TerminalStatusSchema::Completed => TerminalStatus::Completed,
        TerminalStatusSchema::Failed => TerminalStatus::Failed,
        TerminalStatusSchema::Cancelled => TerminalStatus::Cancelled,
    }
}

fn compile_state(
    id: String,
    state: StateSchema,
    terminal: bool,
    terminal_status: Option<TerminalStatus>,
    default_timeout_secs: Option<u64>,
    default_retry_policy: Option<&RetryPolicy>,
) -> State {
    let timeout_secs = state.timeout.map(|d| d.as_secs()).or(default_timeout_secs);

    let retry_policy = state
        .retry_policy
        .as_ref()
        .map(compile_retry_policy)
        .or_else(|| default_retry_policy.cloned());

    let workspace = state.workspace.as_ref().map(compile_step_workspace);

    // A `profile` step without a `workspaces` section reads only.
    let without_section = workspace.is_none();

    let (choices, transitions) = compile_exits(state.choices, state.exit);

    State {
        id,
        max_entries: state.max_entries,
        description: state.description,
        action: state
            .action
            .map(|action| compile_action(action, without_section)),
        variables: state.variables.into_iter().map(compile_variable).collect(),
        artifacts: state
            .artifacts
            .into_iter()
            .map(|artifact| ArtifactDefinition {
                name: artifact.name,
                description: artifact.description,
            })
            .collect(),
        choices,
        transitions,
        timeout_secs,
        retry_policy,
        terminal,
        terminal_status,
        workspace,
        declares_image: state.declares_image,
    }
}

fn compile_step_workspace(section: &StepWorkspaceSchema) -> StepWorkspace {
    StepWorkspace {
        root: section.root.clone(),
        write: section.write.clone(),
        read: section.read.clone(),
    }
}

fn compile_variable(variable: VariableSchema) -> VariableDefinition {
    VariableDefinition {
        name: variable.name,
        description: variable.description,
        scope: variable.scope,
        source: variable.source,
        variable_type: variable.variable_type,
        options: variable.options,
    }
}

/// The choices and transitions of a state: each choice's `next` becomes its
/// transition. A linear step's `exit` becomes its only choice, under
/// [`EXIT_LABEL`], with its `next` as the one transition.
fn compile_exits(
    choices: Vec<ExitSchema>,
    exit: Option<ExitSchema>,
) -> (Vec<ChoiceDefinition>, HashMap<String, String>) {
    let mut transitions = HashMap::with_capacity(choices.len() + 1);
    let mut compiled = Vec::with_capacity(choices.len() + 1);
    for choice in choices {
        transitions.insert(choice.choice.label.clone(), choice.next);
        compiled.push(compile_choice(choice.choice));
    }
    if let Some(exit) = exit {
        transitions.insert(EXIT_LABEL.to_string(), exit.next);
        compiled.push(ChoiceDefinition {
            exit: true,
            ..compile_choice(exit.choice)
        });
    }
    (compiled, transitions)
}

fn compile_choice(choice: ChoiceSchema) -> ChoiceDefinition {
    ChoiceDefinition {
        label: choice.label,
        requires_variables: choice.requires_variables,
        requires_artifacts: choice.requires_artifacts,
        // A blank description says nothing; treating it as absent keeps an
        // empty dash out of every place labels are listed.
        description: non_blank(choice.description),
        requires_human_approval: choice.requires_human_approval,
        resume_comment_field: non_blank(choice.resume_comment_field),
        exit: false,
        set: choice.set,
    }
}

fn non_blank(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn compile_action(action: ActionSchema, without_section: bool) -> ActionConfig {
    match action {
        ActionSchema::Agent(agent) => ActionConfig::Agent(AgentActionConfig {
            harness_step: agent.harness_step(),
            prompt: agent.message,
            history: agent.history,
        }),
        ActionSchema::Script(script) => ActionConfig::Script(ScriptActionConfig {
            command: script.command,
            args: script.args,
            working_dir: script.working_dir,
            env: script.env,
            exit_codes: script.exit_codes,
            timeout_secs: script.timeout.map(|d| d.as_secs()),
        }),
        ActionSchema::Profile(profile) => {
            let mut harness_step = profile.harness_step();
            // Profiling only reads (least privilege): without a `workspaces`
            // section the step runs read-only; with one, the section decides
            // when the action runs, as for an agent.
            if without_section {
                harness_step.workspace_access = Some(WorkspaceAccess::ReadOnly);
            }
            ActionConfig::Profile(ProfileActionConfig {
                harness_step,
                prompt: profile.message,
            })
        }
        ActionSchema::Decision(decision) => ActionConfig::Decision(DecisionActionConfig {
            by: decision.by,
            message: decision.message,
            watch: decision.watch.map(|watch| GateWatchConfig {
                queue: watch.queue,
                params: watch.params,
            }),
        }),
        ActionSchema::Wait(removed) => match removed {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{RepositorySource, WorkspaceAccess};

    const UNIFIED_STATES: &str = r#"
states:
  work:
    action: { type: script, command: ./a.sh }
    choices:
      success: { next: done }
  done:
    description: end
terminal_states: { done: completed }
"#;

    fn load_unified(header: &str) -> Result<WorkflowDefinition, LoadError> {
        load_from_str(&format!("{header}{UNIFIED_STATES}"))
    }

    const V2_REPOSITORIES: &str = r#"
schema: v2
name: multi
version: 3
globals:
  workspaces:
    code: { primary: true, base_branch: main, description: the code, preserve_paths: [Cargo.lock] }
    docs: { base_branch: trunk, path: ../docs }
"#;

    #[test]
    fn an_input_of_type_repository_is_an_error() {
        let error = load_unified(
            "schema: v2\nname: x\nversion: 1\ninputs:\n  - { name: repo, type: repository }\n",
        )
        .unwrap_err();
        assert!(error.to_string().contains("repository"), "{error}");
    }

    #[test]
    fn a_v2_file_loads_repositories_and_step_workspaces() {
        let yaml = format!(
            "{V2_REPOSITORIES}{}",
            r#"
states:
  work:
    workspaces: { root: ".", write: [docs], read: [code] }
    action: { type: agent, message: write the docs }
    choices:
      success: { next: done }
  done:
    description: end
terminal_states: { done: completed }
"#
        );
        let definition = load_from_str(&yaml).unwrap();

        assert_eq!(definition.version, 3);
        assert_eq!(definition.repositories.len(), 2);
        assert_eq!(definition.primary_repository().unwrap().name, "code");
        assert_eq!(definition.repositories[0].source, RepositorySource::Chosen);
        assert_eq!(
            definition.repositories[0].description.as_deref(),
            Some("the code")
        );
        assert_eq!(
            definition
                .chosen_repositories()
                .map(|r| r.name.as_str())
                .collect::<Vec<_>>(),
            ["code"]
        );
        assert_eq!(
            definition.repositories[1].base_branch.as_deref(),
            Some("trunk")
        );
        assert_eq!(
            definition.states["work"].workspace,
            Some(StepWorkspace {
                root: ".".to_string(),
                write: vec!["docs".to_string()],
                read: vec!["code".to_string()],
            })
        );
        assert_eq!(
            definition.states["work"].workspace_access(),
            Some(WorkspaceAccess::ReadWrite)
        );
    }

    #[test]
    fn an_unknown_schema_or_field_is_an_error() {
        assert!(load_unified("schema: v3\nname: x\nversion: 1\n").is_err());
        assert!(load_unified("schema: v2\nname: x\nversion: 1\nsurprise: true\n").is_err());
        let error = load_unified(
            "schema: v2\nname: x\nversion: 1\nglobals:\n  workspaces:\n    a: { primary: true, repository: r, extra: 1 }\n",
        )
        .unwrap_err();
        assert!(error.to_string().contains("extra"), "{error}");
    }

    #[test]
    fn a_workspace_name_used_twice_is_an_error() {
        let error = load_unified(
            "schema: v2\nname: x\nversion: 1\nglobals:\n  workspaces:\n    a: { primary: true, path: p }\n    a: { path: q }\n",
        )
        .unwrap_err();
        assert!(error.to_string().contains("duplicate"), "{error}");
    }

    #[test]
    fn a_repository_names_at_most_one_source() {
        let error = load_unified(
            "schema: v2\nname: x\nversion: 1\nglobals:\n  workspaces:\n    a: { primary: true, repository: r, path: p }\n",
        )
        .unwrap_err();
        assert!(error.to_string().contains("not both"), "{error}");
    }

    #[test]
    fn a_workspace_without_a_source_is_chosen_when_the_task_is_created() {
        let definition = load_unified(
            "schema: v2\nname: x\nversion: 1\nglobals:\n  workspaces:\n    a: { primary: true, base_branch: jojo }\n",
        )
        .unwrap();

        let [repository] = definition.repositories.as_slice() else {
            panic!("expected one repository");
        };
        assert_eq!(repository.source, RepositorySource::Chosen);
        assert_eq!(repository.base_branch.as_deref(), Some("jojo"));
        assert!(definition.primary_workspace_spec().is_none());
    }

    #[test]
    fn a_plan_flag_on_an_agent_step_is_an_unknown_field() {
        let error = load_from_str(
            r#"
schema: v2
name: planned
version: 1
states:
  plan:
    action: { type: agent, message: x, plan: true }
    exit: { next: done }
  done:
    description: end
terminal_states:
  done: completed
"#,
        )
        .expect_err("`plan` is no longer a field of an agent step");

        let message = error.to_string();
        assert!(message.contains("unknown field `plan`"), "{message}");
    }

    #[test]
    fn the_step_profile_reaches_the_definition() {
        let definition = load_from_str(
            r#"
schema: v2
name: profiled
version: 1
states:
  plan:
    action: { type: agent, message: x, model: medium, effort: low, ceiling: { model: large, effort: high } }
    choices:
      success: { next: work }
  work:
    action: { type: agent, message: y }
    choices:
      success: { next: done }
  done:
    description: end
terminal_states: { done: completed }
"#,
        )
        .expect("the workflow loads");

        let Some(ActionConfig::Agent(plan)) = &definition.states["plan"].action else {
            panic!("an agent step");
        };
        assert_eq!(plan.harness_step.model.as_deref(), Some("medium"));
        assert_eq!(plan.harness_step.effort.as_deref(), Some("low"));
        assert_eq!(
            plan.harness_step.ceiling.as_ref().unwrap().model.as_deref(),
            Some("large")
        );
        let Some(ActionConfig::Agent(work)) = &definition.states["work"].action else {
            panic!("an agent step");
        };
        assert!(work.harness_step.model.is_none() && work.harness_step.ceiling.is_none());
    }

    #[test]
    fn a_step_inherits_the_global_defaults_and_its_own_fields_win() {
        let definition = load_from_str(
            r#"
schema: v2
name: inherited
version: 1
globals:
  default_model: medium
  default_effort: medium
  ceiling: { model: large, effort: high }
states:
  plain:
    action: { type: agent, message: x }
    choices:
      success: { next: own }
  own:
    action: { type: agent, message: y, model: small, ceiling: { effort: max } }
    choices:
      success: { next: done }
  done:
    description: end
terminal_states: { done: completed }
"#,
        )
        .expect("the workflow loads");

        let agent = |id: &str| match &definition.states[id].action {
            Some(ActionConfig::Agent(agent)) => agent.harness_step.clone(),
            _ => panic!("an agent step"),
        };
        let plain = agent("plain");
        assert_eq!(plain.model.as_deref(), Some("medium"));
        assert_eq!(plain.effort.as_deref(), Some("medium"));
        let ceiling = plain.ceiling.expect("the general ceiling is inherited");
        assert_eq!(ceiling.model.as_deref(), Some("large"));
        assert_eq!(ceiling.effort.as_deref(), Some("high"));

        let own = agent("own");
        assert_eq!(own.model.as_deref(), Some("small"));
        assert_eq!(own.effort.as_deref(), Some("medium"));
        let ceiling = own.ceiling.expect("a ceiling");
        assert_eq!(ceiling.model.as_deref(), Some("large"));
        assert_eq!(ceiling.effort.as_deref(), Some("max"));
    }
}
