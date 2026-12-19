//! Loading of YAML workflow definitions into the domain model (U1).
//!
//! The reference fixture is `tests/fixtures/implement_feature.yaml`, copied
//! verbatim from `docs/dev/workflow-schema.md` §4.

use narsor_engine::domain::{
    ActionConfig, DecisionActionConfig, DecisionMaker, ExecutionStatus, HumanInputType, ParamType,
    SchemaVersion, State, StepWorkspace, TerminalStatus, ValidationError, VariableScope,
    VariableSource, VariableType, WorkflowDefinition, WorkspaceAccess, WorkspaceSpec, EXIT_LABEL,
};
use narsor_engine::engine::terminal_status;
use narsor_engine::workflow::{
    load_from_file, load_from_str, load_from_str_with_diagnostics, LoadDiagnostic,
};

fn fixture_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn load_reference() -> WorkflowDefinition {
    load_from_file(fixture_path("implement_feature.yaml"))
        .expect("the §4 example must load without modification")
}

/// The §4 example as it was written before the unified shape: a `v1` file in
/// the legacy shape. Only the compatibility tests read it.
fn load_legacy_reference() -> WorkflowDefinition {
    load_from_file(fixture_path("legacy/implement_feature.yaml"))
        .expect("the legacy §4 example must load")
}

fn state<'a>(definition: &'a WorkflowDefinition, id: &str) -> &'a State {
    definition
        .states
        .get(id)
        .unwrap_or_else(|| panic!("state '{id}' is missing"))
}

#[test]
fn reference_example_loads_with_all_states() {
    let definition = load_reference();

    assert_eq!(definition.name, "implement-feature");
    assert_eq!(definition.id, "implement-feature");
    assert_eq!(definition.version, 1);
    // §4 declares nine states: analyze, human_clarification, implement, test,
    // fix_code, human_review_tests, create_pr, completed, failed.
    assert_eq!(definition.states.len(), 9);
    assert_eq!(definition.initial_state, "analyze");

    assert!(state(&definition, "completed").terminal);
    assert!(state(&definition, "failed").terminal);
    assert!(!state(&definition, "analyze").terminal);
}

#[test]
fn terminal_states_have_no_action() {
    let definition = load_reference();

    assert!(state(&definition, "completed").action.is_none());
    assert!(state(&definition, "failed").action.is_none());
    assert_eq!(
        state(&definition, "completed").description.as_deref(),
        Some("Sukces.")
    );
}

#[test]
fn output_approval_and_resume_metadata_loads() {
    let yaml = r#"
schema: v2
name: approval-demo
version: 1
states:
  agent:
    action: { type: agent, message: do it }
    choices:
      reviewed: { requires_human_approval: true, next: gate }
  gate:
    action: { type: decision, by: human, message: review }
    variables:
      - { name: note, type: text }
    choices:
      revise: { resume_comment_field: note, next: agent }
      done: { next: finished }
  finished: { description: done }
terminal_states: { finished: completed }
"#;
    let definition = load_from_str(yaml).expect("metadata is valid");
    let output = &state(&definition, "agent").choices[0];
    assert!(output.requires_human_approval);
    assert_eq!(
        state(&definition, "gate").choices[0]
            .resume_comment_field
            .as_deref(),
        Some("note")
    );
}

#[test]
fn a_step_contract_with_variables_artifacts_and_choices_loads() {
    let yaml = r#"
schema: v2
name: entry-contract
version: 1
states:
  agent:
    max_entries: 3
    action: { type: agent, message: return data }
    variables:
      - { name: summary, description: One-line summary }
      - { name: memory, description: Notes for the next attempt, scope: local }
    artifacts:
      - { name: plan_doc, description: The plan document }
    choices:
      ready:
        requires_variables: [summary, memory]
        requires_artifacts: [plan_doc]
        next: done
      blocked: { next: done }
  done: { description: done }
terminal_states: { done: completed }
"#;
    let definition = load_from_str(yaml).expect("the step contract is valid");
    let agent = state(&definition, "agent");
    assert_eq!(agent.max_entries, Some(3));

    let variables: Vec<(&str, &str)> = agent
        .variables
        .iter()
        .map(|variable| {
            (
                variable.name.as_str(),
                variable.description.as_deref().expect("described"),
            )
        })
        .collect();
    assert_eq!(
        variables,
        [
            ("summary", "One-line summary"),
            ("memory", "Notes for the next attempt")
        ]
    );
    assert_eq!(agent.artifacts[0].name, "plan_doc");
    assert_eq!(agent.artifacts[0].description, "The plan document");

    let ready = &agent.choices[0];
    assert_eq!(ready.requires_variables, ["summary", "memory"]);
    assert_eq!(ready.requires_artifacts, ["plan_doc"]);
    assert_eq!(agent.choices[1].label, "blocked");
    assert!(agent.choices[1].requires_artifacts.is_empty());
}

#[test]
fn the_retired_outputs_key_is_an_unknown_field() {
    let yaml = r#"
schema: v2
name: old-format
version: 1
states:
  work:
    action: { type: agent, message: do it }
    outputs: [done]
  finished: { description: done }
terminal_states: { finished: completed }
"#;
    let message = load_from_str(yaml)
        .expect_err("the old key must be rejected")
        .to_string();
    assert!(
        message.contains("unknown field `outputs`"),
        "names the retired key: {message}"
    );
}

#[test]
fn a_described_required_variable_is_no_longer_accepted() {
    let yaml = r#"
schema: v2
name: old-requirement
version: 1
states:
  work:
    action: { type: agent, message: do it }
    variables: [{ name: report, description: Full report }]
    choices:
      done:
        requires_variables: [{ name: report, description: Full report }]
        next: finished
  finished: { description: done }
terminal_states: { finished: completed }
"#;
    assert!(
        load_from_str(yaml).is_err(),
        "a requirement names a step variable; its description lives on the step"
    );
}

#[test]
fn an_agent_action_keeps_history_unless_it_turns_it_off() {
    let yaml = r#"
schema: v2
name: history-switch
version: 1
states:
  default_history:
    action: { type: agent, message: one }
    choices:
      done: { next: no_history }
  no_history:
    action: { type: agent, message: two, history: false }
    choices:
      done: { next: finished }
  finished: { description: done }
terminal_states: { finished: completed }
"#;
    let definition = load_from_str(yaml).expect("history is a valid agent field");
    let history = |id: &str| match &state(&definition, id).action {
        Some(ActionConfig::Agent(agent)) => agent.history,
        other => panic!("'{id}' is an agent step, got {other:?}"),
    };
    assert!(history("default_history"));
    assert!(!history("no_history"));
}

#[test]
fn inputs_keep_their_declared_types() {
    let definition = load_reference();

    let feature = &definition.inputs[0];
    assert_eq!(feature.name, "description");
    assert_eq!(feature.param_type, ParamType::String);
    assert!(feature.required);
    assert_eq!(definition.inputs.len(), 1);
}

#[test]
fn a_text_input_keeps_its_type_default_and_required_flag() {
    let yaml = r#"
schema: v2
name: prompts
version: 1
inputs:
  - { name: prompt, type: text, required: true }
  - { name: notes, type: text, default: "none" }
  - { name: ticket_id, type: string }
states:
  start:
    action: { type: agent, message: do it }
    choices:
      done: { next: end }
terminal_states:
  end: completed
"#;
    let definition = load_from_str(yaml).expect("a text input is valid");
    assert_eq!(definition.inputs[0].param_type, ParamType::Text);
    assert!(definition.inputs[0].required);
    assert_eq!(definition.inputs[1].param_type, ParamType::Text);
    assert_eq!(
        definition.inputs[1].default,
        Some(serde_json::json!("none"))
    );
    assert_eq!(definition.inputs[2].param_type, ParamType::String);

    let error = load_from_str(&yaml.replace("type: text, required", "type: textarea, required"))
        .expect_err("an unknown input type must be rejected");
    assert!(error.to_string().contains("textarea"), "{error}");
}

#[test]
fn global_workspace_becomes_a_definition_level_spec() {
    let definition = load_reference();

    match definition
        .primary_workspace_spec()
        .expect("globals.workspaces must be kept")
    {
        WorkspaceSpec::Git {
            repository,
            git_ref,
            preserve_paths,
        } => {
            assert_eq!(repository, "target-repo");
            assert_eq!(git_ref.as_deref(), Some("main"));
            assert!(preserve_paths.is_empty());
        }
        other => panic!("expected a git workspace, got {other:?}"),
    }
}

#[test]
fn local_workspace_preserve_paths_reaches_the_domain_model() {
    let yaml = r#"
schema: v2
name: preserve-paths-demo
version: 1
globals:
  workspaces:
    workspace: { primary: true, path: ., preserve_paths: [.env] }
states:
  only:
    action:
      type: script
      command: ./a.sh
    choices:
      success: { next: done }
  done:
    description: end
terminal_states: { done: completed }
"#;

    let definition = load_from_str(yaml).unwrap();

    match definition
        .primary_workspace_spec()
        .expect("globals.workspaces must be kept")
    {
        WorkspaceSpec::Local {
            path,
            preserve_paths,
        } => {
            assert_eq!(path, ".");
            assert_eq!(preserve_paths, vec![".env".to_string()]);
        }
        other => panic!("expected a local workspace, got {other:?}"),
    }
}

#[test]
fn local_workspace_without_preserve_paths_has_an_empty_list() {
    let yaml = r#"
schema: v2
name: preserve-paths-default
version: 1
globals:
  workspaces:
    workspace: { primary: true, path: . }
states:
  only:
    action:
      type: script
      command: ./a.sh
    choices:
      success: { next: done }
  done:
    description: end
terminal_states: { done: completed }
"#;

    let definition = load_from_str(yaml).unwrap();

    match definition
        .primary_workspace_spec()
        .expect("globals.workspaces must be kept")
    {
        WorkspaceSpec::Local { preserve_paths, .. } => {
            assert!(preserve_paths.is_empty());
        }
        other => panic!("expected a local workspace, got {other:?}"),
    }
}

#[test]
fn git_workspace_preserve_paths_reaches_the_domain_model() {
    let yaml = r#"
schema: v2
name: preserve-paths-git-demo
version: 1
globals:
  workspaces:
    some-repo:
      primary: true
      repository: some-repo
      base_branch: main
      preserve_paths: [.env]
states:
  only:
    action:
      type: script
      command: ./a.sh
    choices:
      success: { next: done }
  done:
    description: end
terminal_states: { done: completed }
"#;

    let definition = load_from_str(yaml).unwrap();

    match definition
        .primary_workspace_spec()
        .expect("globals.workspaces must be kept")
    {
        WorkspaceSpec::Git {
            repository,
            preserve_paths,
            ..
        } => {
            assert_eq!(repository, "some-repo");
            assert_eq!(preserve_paths, vec![".env".to_string()]);
        }
        other => panic!("expected a git workspace, got {other:?}"),
    }
}

#[test]
fn git_workspace_without_preserve_paths_has_an_empty_list() {
    let yaml = r#"
schema: v2
name: preserve-paths-git-default
version: 1
globals:
  workspaces:
    some-repo: { primary: true, repository: some-repo, base_branch: main }
states:
  only:
    action:
      type: script
      command: ./a.sh
    choices:
      success: { next: done }
  done:
    description: end
terminal_states: { done: completed }
"#;

    let definition = load_from_str(yaml).unwrap();

    match definition
        .primary_workspace_spec()
        .expect("globals.workspaces must be kept")
    {
        WorkspaceSpec::Git { preserve_paths, .. } => {
            assert!(preserve_paths.is_empty());
        }
        other => panic!("expected a git workspace, got {other:?}"),
    }
}

#[test]
fn global_retry_policy_is_propagated_and_can_be_overridden() {
    let yaml = r#"
schema: v2
name: retry-demo
version: 1
globals:
  retry_policy:
    max_attempts: 2
    backoff: 10s
states:
  inherits:
    action:
      type: script
      command: ./a.sh
    choices:
      success: { next: overrides }
  overrides:
    action:
      type: script
      command: ./b.sh
    retry_policy:
      max_attempts: 3
    choices:
      success: { next: done }
  done:
    description: end
terminal_states: { done: completed }
"#;

    let definition = load_from_str(yaml).unwrap();

    let inherited = state(&definition, "inherits")
        .retry_policy
        .as_ref()
        .expect("the global policy must reach a state without its own policy");
    assert_eq!(inherited.max_attempts, 2);
    assert_eq!(inherited.backoff_secs, 10);

    let overridden = state(&definition, "overrides")
        .retry_policy
        .as_ref()
        .expect("the state keeps its own policy");
    assert_eq!(overridden.max_attempts, 3);
    assert_eq!(overridden.backoff_secs, 0);

    assert_eq!(definition.globals.retry_policy.unwrap().max_attempts, 2);
}

#[test]
fn global_timeout_compiles_to_seconds_and_reaches_every_state() {
    let definition = load_reference();

    assert_eq!(definition.globals.timeout_secs, Some(7200));
    assert_eq!(state(&definition, "analyze").timeout_secs, Some(7200));
    assert_eq!(state(&definition, "test").timeout_secs, Some(7200));
}

#[test]
fn exit_codes_round_trip_into_the_domain() {
    let definition = load_reference();

    let action = state(&definition, "test")
        .action
        .as_ref()
        .expect("the test state has an action");
    let script = match action {
        ActionConfig::Script(script) => script,
        other => panic!("expected a script action, got {other:?}"),
    };

    assert_eq!(script.command, "./run_tests.sh");
    assert_eq!(script.exit_codes.len(), 3);
    assert_eq!(script.exit_codes[&0], "success");
    assert_eq!(script.exit_codes[&1], "failure");
    assert_eq!(script.exit_codes[&2], "partial_failure");
}

#[test]
fn script_args_stay_separate_arguments() {
    let definition = load_reference();

    let action = state(&definition, "create_pr").action.as_ref().unwrap();
    let script = match action {
        ActionConfig::Script(script) => script,
        other => panic!("expected a script action, got {other:?}"),
    };

    assert_eq!(
        script.args,
        vec![
            "--title".to_string(),
            "Feature: {{ inputs.description }}".to_string(),
        ]
    );
}

#[test]
fn human_action_inputs_are_loaded() {
    let definition = load_legacy_reference();

    let action = state(&definition, "human_clarification")
        .action
        .as_ref()
        .unwrap();
    let human = match action {
        ActionConfig::Human(human) => human,
        other => panic!("expected a human action, got {other:?}"),
    };

    assert_eq!(
        human.instruction,
        "Agent ma wątpliwości. Proszę doprecyzować wymagania."
    );
    assert_eq!(human.inputs.len(), 1);
    let field = &human.inputs[0];
    assert_eq!(field.name, "clarification_text");
    assert_eq!(field.field_type, HumanInputType::Text);
    assert!(field.required);

    // A human action without a form still loads (human_review_tests in §4).
    let action = state(&definition, "human_review_tests")
        .action
        .as_ref()
        .unwrap();
    match action {
        ActionConfig::Human(human) => assert!(human.inputs.is_empty()),
        other => panic!("expected a human action, got {other:?}"),
    }
}

#[test]
fn human_select_field_keeps_its_options() {
    let yaml = r#"
name: review
version: 1
states:
  review:
    action:
      type: human
      message: "Proszę o review zmian."
      inputs:
        - name: approval_status
          type: select
          options: [approved, changes_requested, rejected]
          required: true
        - name: comments
          type: text
          required: false
    choices: [approved, changes_requested, rejected]
    transitions:
      approved: done
      changes_requested: done
      rejected: done
  done:
    description: end
terminal_states: [done]
"#;

    let definition = load_from_str(yaml).unwrap();
    let human = match state(&definition, "review").action.as_ref().unwrap() {
        ActionConfig::Human(human) => human,
        other => panic!("expected a human action, got {other:?}"),
    };

    assert_eq!(human.inputs.len(), 2);
    assert_eq!(human.inputs[0].field_type, HumanInputType::Select);
    assert_eq!(
        human.inputs[0].options,
        vec!["approved", "changes_requested", "rejected"]
    );
    assert!(!human.inputs[1].required);
}

#[test]
fn explicit_initial_flag_beats_file_order() {
    let yaml = r#"
schema: v2
name: flagged-initial
version: 1
states:
  first_in_file:
    action:
      type: script
      command: ./a.sh
    choices:
      success: { next: done }
  real_start:
    initial: true
    action:
      type: script
      command: ./b.sh
    choices:
      success: { next: first_in_file }
  done:
    description: end
terminal_states: { done: completed }
"#;

    let definition = load_from_str(yaml).unwrap();
    assert_eq!(definition.initial_state, "real_start");
}

#[test]
fn workflow_without_globals_has_no_per_state_defaults() {
    let yaml = r#"
schema: v2
name: bare
version: 1
states:
  only:
    action:
      type: script
      command: ./a.sh
    choices:
      success: { next: done }
  done:
    description: end
terminal_states: { done: completed }
"#;

    let definition = load_from_str(yaml).unwrap();

    assert!(definition.inputs.is_empty());
    assert!(definition.repositories.is_empty());
    assert!(definition.globals.timeout_secs.is_none());
    assert!(definition.globals.retry_policy.is_none());
    assert!(state(&definition, "only").timeout_secs.is_none());
    assert!(state(&definition, "only").retry_policy.is_none());
}

/// A unified workflow whose `review` step is a decision with `action`
/// as given (indented as the body of `action:`).
fn gate_with(action: &str) -> String {
    format!(
        "schema: v2\nname: watched\nversion: 1\nstates:\n  review:\n    action:\n{action}\n    \
         choices:\n      approve: {{ next: done }}\n  done:\n    description: end\n\
         terminal_states:\n  done: completed\n"
    )
}

fn decision_of(definition: &WorkflowDefinition) -> &DecisionActionConfig {
    match state(definition, "review").action.as_ref().unwrap() {
        ActionConfig::Decision(decision) => decision,
        other => panic!("expected a decision, got {other:?}"),
    }
}

#[test]
fn a_human_gate_with_a_queue_and_two_params_loads() {
    let yaml = gate_with(
        "      type: decision\n      by: human\n      message: Review it.\n      watch:\n        \
         queue: mr-review\n        params:\n          \
         mr_url: \"{{ context.workspace.code.pr_url }}\"\n          label: \"w CR\"",
    );

    let definition = load_from_str(&yaml).unwrap();
    let watch = decision_of(&definition)
        .watch
        .as_ref()
        .expect("the gate has a watch");

    assert_eq!(watch.queue, "mr-review");
    // Kept as templates: rendered when the gate starts.
    assert_eq!(
        watch.params,
        [
            ("label", "w CR"),
            ("mr_url", "{{ context.workspace.code.pr_url }}"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
    );
}

#[test]
fn a_watch_without_params_loads_with_none() {
    let yaml = gate_with(
        "      type: decision\n      by: human\n      message: m\n      watch: { queue: mr-review }",
    );

    let definition = load_from_str(&yaml).unwrap();

    let watch = decision_of(&definition).watch.as_ref().unwrap();
    assert_eq!(watch.queue, "mr-review");
    assert!(watch.params.is_empty());
}

#[test]
fn a_decision_without_a_watch_has_none() {
    let yaml = gate_with("      type: decision\n      by: human\n      message: m");

    let definition = load_from_str(&yaml).unwrap();

    assert_eq!(decision_of(&definition).watch, None);
}

#[test]
fn a_number_or_a_boolean_param_is_read_as_its_text() {
    let yaml = gate_with(
        "      type: decision\n      by: human\n      message: m\n      watch:\n        \
         queue: q\n        params: { iid: 17, draft: false }",
    );

    let definition = load_from_str(&yaml).unwrap();

    let params = &decision_of(&definition).watch.as_ref().unwrap().params;
    assert_eq!(params["iid"], "17");
    assert_eq!(params["draft"], "false");
}

#[test]
fn params_that_are_not_flat_fail_to_load() {
    for (value, kind) in [
        ("{ host: x }", "a mapping"),
        ("[a, b]", "a list"),
        ("~", "an empty value"),
    ] {
        let yaml = gate_with(&format!(
            "      type: decision\n      by: human\n      message: m\n      watch:\n        \
             queue: q\n        params: {{ mr: {value} }}"
        ));

        let error = load_from_str(&yaml).expect_err("params are a flat map of text");

        assert!(
            error.to_string().contains("watch.params.mr must be text")
                && error.to_string().contains(kind),
            "{value}: {error}"
        );
    }
}

#[test]
fn a_watch_without_a_queue_fails_to_load() {
    let yaml = gate_with(
        "      type: decision\n      by: human\n      message: m\n      watch:\n        \
         params: { mr: x }",
    );

    let error = load_from_str(&yaml).expect_err("queue is required");

    assert!(
        error.to_string().contains("missing field `queue`"),
        "{error}"
    );
}

#[test]
fn the_removed_watch_fields_of_a_wait_step_fail_to_load() {
    for field in ["object: x", "event_types: [review.approved]", "observer: o"] {
        let yaml = gate_with(&format!(
            "      type: decision\n      by: human\n      message: m\n      watch:\n        \
             queue: q\n        {field}"
        ));

        let error = load_from_str(&yaml).expect_err("only queue and params remain");

        assert!(
            error.to_string().contains("unknown field"),
            "{field}: {error}"
        );
    }
}

#[test]
fn a_wait_step_fails_to_load_with_a_message_that_names_the_replacement() {
    let yaml = r#"
schema: v2
name: waiting
version: 1
states:
  await_review:
    action:
      type: wait
      event_type: review.approved
      filter:
        mr: "17"
    choices:
      received: { next: done }
  done:
    description: end
terminal_states:
  done: completed
"#;

    let error = load_from_str(yaml).expect_err("the wait step type was removed");
    let message = error.to_string();

    assert!(
        message.contains("'wait' step type was removed")
            && message.contains("'watch' block")
            && message.contains("by: human"),
        "{message}"
    );
}

#[test]
fn agent_action_keeps_read_only_paths_and_parameters() {
    let yaml = r#"
schema: v2
name: agent-demo
version: 1
states:
  scan:
    action:
      type: agent
      harness: claude-code
      model: medium
      message: |
        Analizuj kod.
      parameters:
        max_tokens: 4096
        temperature: 0.7
      read_only_paths:
        - ../other-repo/src
    choices:
      success: { next: done }
  done:
    description: end
terminal_states: { done: completed }
"#;

    let definition = load_from_str(yaml).unwrap();
    let agent = match state(&definition, "scan").action.as_ref().unwrap() {
        ActionConfig::Agent(agent) => agent,
        other => panic!("expected an agent action, got {other:?}"),
    };

    assert_eq!(agent.harness_step.harness.as_deref(), Some("claude-code"));
    assert_eq!(agent.harness_step.model.as_deref(), Some("medium"));
    assert_eq!(
        agent.harness_step.read_only_paths,
        vec!["../other-repo/src"]
    );
    assert_eq!(
        agent.harness_step.parameters["max_tokens"],
        serde_json::json!(4096)
    );
}

#[test]
fn human_decision_message_is_not_lost() {
    use narsor_engine::domain::DecisionConfig;

    let yaml = r#"
name: decision-demo
version: 1
states:
  pick:
    action:
      type: script
      command: ./a.sh
    decision:
      type: human
      message: "Wybierz kolejny krok na podstawie wyników testów."
    choices: [success]
    transitions:
      success: done
  done:
    description: end
terminal_states: [done]
"#;

    let definition = load_from_str(yaml).unwrap();
    match state(&definition, "pick").decision.as_ref().unwrap() {
        DecisionConfig::Human(human) => assert_eq!(
            human.message.as_deref(),
            Some("Wybierz kolejny krok na podstawie wyników testów.")
        ),
        other => panic!("expected a human decision, got {other:?}"),
    }
}

#[test]
fn rules_and_agent_decisions_load() {
    use narsor_engine::domain::DecisionConfig;

    let yaml = r#"
name: decisions
version: 1
states:
  plain:
    action:
      type: script
      command: ./a.sh
    decision:
      type: rules
    choices: [success]
    transitions:
      success: judged
  judged:
    action:
      type: script
      command: ./b.sh
    decision:
      type: agent
      harness: claude-code
      prompt: |
        Czy zmiany są bezpieczne?
    choices: [safe_to_merge]
    transitions:
      safe_to_merge: done
  done:
    description: end
terminal_states: [done]
"#;

    let definition = load_from_str(yaml).unwrap();
    assert!(matches!(
        state(&definition, "plain").decision,
        Some(DecisionConfig::Rules)
    ));
    match state(&definition, "judged").decision.as_ref().unwrap() {
        DecisionConfig::Agent(agent) => {
            assert_eq!(agent.harness.as_deref(), Some("claude-code"));
            assert!(agent.prompt.as_ref().unwrap().contains("bezpieczne"));
        }
        other => panic!("expected an agent decision, got {other:?}"),
    }
}

#[test]
fn unknown_key_is_reported_with_its_name() {
    let yaml = r#"
schema: v2
name: typo
version: 1
states:
  broken:
    action:
      type: script
      commnad: ./a.sh
    choices:
      success: { next: done }
  done:
    description: end
terminal_states: { done: completed }
"#;

    let error = load_from_str(yaml).expect_err("a misspelled key must be rejected");
    let message = error.to_string();
    assert!(
        message.contains("commnad"),
        "error should name the offending key, got: {message}"
    );
}

#[test]
fn unsupported_action_type_is_reported() {
    let yaml = r#"
schema: v2
name: docker
version: 1
states:
  broken:
    action:
      type: docker
      image: alpine
    choices:
      success: { next: done }
  done:
    description: end
terminal_states: { done: completed }
"#;

    let error = load_from_str(yaml).expect_err("an unknown action type must be rejected");
    let message = error.to_string();
    assert!(
        message.contains("docker"),
        "error should name the unknown type, got: {message}"
    );
}

#[test]
fn unparseable_duration_is_an_error_not_a_panic() {
    let yaml = r#"
schema: v2
name: bad-duration
version: 1
globals:
  timeout: "2 hours"
states:
  only:
    description: end
terminal_states: { only: completed }
"#;

    let error = load_from_str(yaml).expect_err("an invalid duration must be rejected");
    let message = error.to_string();
    assert!(
        message.contains("hours"),
        "error should quote the bad duration, got: {message}"
    );
}

#[test]
fn terminal_state_naming_a_missing_state_still_loads() {
    // U1 only has to carry the information through; rejecting it is U2's job.
    let yaml = r#"
schema: v2
name: dangling-terminal
version: 1
states:
  only:
    description: end
terminal_states: { only: completed, cancelled: completed }
"#;

    let definition = load_from_str(yaml).expect("loading must not fail here");
    assert!(state(&definition, "only").terminal);
    assert!(!definition.states.contains_key("cancelled"));
}

// ---------------------------------------------------------------------------
// `terminal_states`: the explicit status marker of §3.5
// ---------------------------------------------------------------------------

#[test]
fn the_reference_example_declares_its_failure_terminal_explicitly() {
    let definition = load_reference();

    assert_eq!(
        state(&definition, "completed").terminal_status,
        Some(TerminalStatus::Completed)
    );
    assert_eq!(
        state(&definition, "failed").terminal_status,
        Some(TerminalStatus::Failed)
    );
}

#[test]
fn the_mapping_form_gives_each_terminal_its_declared_status() {
    let yaml = r#"
schema: v2
name: mapped-terminals
version: 1
states:
  start:
    action:
      type: script
      command: /bin/true
    choices:
      ok: { next: completed }
  completed:
    description: done
  failed:
    description: not done
  gave_up:
    description: abandoned
terminal_states:
  completed: completed
  failed: failed
  gave_up: cancelled
"#;

    let definition = load_from_str(yaml).expect("the mapping form must load");

    for id in ["completed", "failed", "gave_up"] {
        assert!(state(&definition, id).terminal, "{id} must be terminal");
    }
    assert_eq!(
        state(&definition, "completed").terminal_status,
        Some(TerminalStatus::Completed)
    );
    assert_eq!(
        state(&definition, "failed").terminal_status,
        Some(TerminalStatus::Failed)
    );
    assert_eq!(
        state(&definition, "gave_up").terminal_status,
        Some(TerminalStatus::Cancelled)
    );
    assert!(state(&definition, "start").terminal_status.is_none());
}

#[test]
fn the_list_form_still_loads_and_every_entry_means_completed() {
    // Backwards compatibility: an existing file keeps working, and a state
    // called `failed` in the list form completes the execution — the list
    // carries no failure information and nothing guesses from the name.
    let yaml = r#"
name: listed-terminals
version: 1
states:
  start:
    action:
      type: script
      command: /bin/true
    choices: [ok]
    transitions:
      ok: completed
  completed:
    description: done
  failed:
    description: not done
terminal_states:
  - completed
  - failed
"#;

    let definition = load_from_str(yaml).expect("the list form must keep working");

    for id in ["completed", "failed"] {
        let terminal = state(&definition, id);
        assert!(terminal.terminal, "{id} must be terminal");
        assert!(
            terminal.terminal_status.is_none(),
            "the list form declares no status for {id}"
        );
        assert_eq!(
            terminal_status(terminal),
            ExecutionStatus::Completed,
            "every list entry ends the execution as completed"
        );
    }
}

#[test]
fn an_unknown_terminal_status_names_the_state_the_value_and_the_permitted_set() {
    let yaml = r#"
schema: v2
name: bad-terminal-status
version: 1
states:
  only:
    description: end
terminal_states:
  only: kaput
"#;

    let error = load_from_str(yaml).expect_err("an unknown status must be rejected");
    let message = error.to_string();
    assert!(message.contains("only"), "names the state: {message}");
    assert!(message.contains("kaput"), "names the bad value: {message}");
    for permitted in ["completed", "failed", "cancelled"] {
        assert!(
            message.contains(permitted),
            "names '{permitted}' among the permitted values: {message}"
        );
    }
}

#[test]
fn the_mapping_form_carries_a_missing_state_through_to_the_validator() {
    // Same contract as the list form: the loader does not reject it, the
    // validator's `UnknownTerminalState` rule does (U2).
    let yaml = r#"
schema: v2
name: dangling-mapped-terminal
version: 1
states:
  only:
    description: end
terminal_states:
  only: completed
  cancelled: cancelled
"#;

    let definition = load_from_str(yaml).expect("loading must not fail here");
    assert!(state(&definition, "only").terminal);
    assert!(!definition.states.contains_key("cancelled"));
}

/// An execution stored before `harness` became optional still reads.
///
/// `AgentActionConfig` is serialized into `state.json`, so making the field
/// optional changed the shape of records already on disk. The field was never
/// empty in those, so `Option` with `serde(default)` reads them unchanged —
/// and a record written since, without the field, reads as "use the default".
#[test]
fn an_agent_action_stored_before_the_harness_became_optional_still_reads() {
    use narsor_engine::domain::AgentActionConfig;

    let old = serde_json::json!({
        "harness": "claude-code",
        "prompt": "Do the thing.",
    });
    let config: AgentActionConfig =
        serde_json::from_value(old).expect("a record written before the change must still read");
    assert_eq!(config.harness_step.harness.as_deref(), Some("claude-code"));

    let new = serde_json::json!({ "prompt": "Do the thing." });
    let config: AgentActionConfig =
        serde_json::from_value(new).expect("a record written since must read too");
    assert_eq!(config.harness_step.harness, None);
    assert_eq!(config.harness_step.workspace_access, None);
}

#[test]
fn v1_workspace_access_becomes_a_step_workspace_section() {
    let yaml = r#"
name: access
version: 1
globals:
  workspace:
    type: git
    repository: some-repo
    ref: main
states:
  write:
    action:
      type: agent
      prompt: write a report
    choices: [done]
    transitions: { done: read }
  edit:
    action:
      type: agent
      workspace_access: read-write
      prompt: edit
    choices: [done]
    transitions: { done: read }
  read:
    action:
      type: agent
      workspace_access: read-only
      prompt: inspect a report
    choices: [done]
    transitions: { done: completed }
  completed:
    description: end
terminal_states: { completed: completed }
"#;

    let definition = load_from_str(yaml).expect("workspace access values should load");
    let section = |state_id| state(&definition, state_id).workspace.clone();
    assert_eq!(section("write"), None);
    assert_eq!(
        section("read"),
        Some(StepWorkspace {
            root: "some-repo".to_string(),
            write: vec![],
            read: vec!["some-repo".to_string()],
        })
    );
    assert_eq!(
        state(&definition, "edit").workspace_access(),
        Some(WorkspaceAccess::ReadWrite)
    );
    assert_eq!(state(&definition, "write").workspace_access(), None);
    assert_eq!(
        state(&definition, "read").workspace_access(),
        Some(WorkspaceAccess::ReadOnly)
    );
}

#[test]
fn a_two_repository_v2_fixture_loads_and_validates() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/multirepo/code_and_docs.yaml");
    let definition = load_from_file(&path).expect("the v2 fixture must load");

    definition
        .validate()
        .unwrap_or_else(|errors| panic!("the v2 fixture must validate: {errors:?}"));
    let names: Vec<_> = definition
        .repositories
        .iter()
        .map(|repository| (repository.name.as_str(), repository.primary))
        .collect();
    assert_eq!(names, [("code", true), ("docs", false)]);
    assert_eq!(state(&definition, "implement").workspace, None);
    assert_eq!(
        state(&definition, "document").workspace,
        Some(StepWorkspace {
            root: "docs".to_string(),
            write: vec![],
            read: vec!["code".to_string()],
        })
    );
    assert_eq!(
        state(&definition, "review")
            .workspace
            .as_ref()
            .unwrap()
            .root,
        "."
    );
}

// ---------------------------------------------------------------------------
// Output labels with descriptions (§3.3)
// ---------------------------------------------------------------------------

/// A two-state workflow whose `review` state declares `choices` as given.
fn with_choices(choices: &str) -> String {
    format!(
        r#"
schema: v2
name: described-outputs
version: 1
states:
  review:
    action:
      type: script
      command: ./review.sh
    choices:
{choices}
  done:
    description: end
terminal_states: {{ done: completed }}
"#
    )
}

#[test]
fn outputs_mix_bare_labels_and_described_ones() {
    let yaml = with_choices(
        "      approved: { next: done }\n      rejected:\n        description: The change needs another pass.\n        next: done",
    );

    let definition = load_from_str(&yaml).expect("the mixed form should load");
    let outputs = &state(&definition, "review").choices;

    let labels: Vec<&str> = outputs.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(
        labels,
        ["approved", "rejected"],
        "declaration order is kept"
    );
    assert_eq!(outputs[0].description, None);
    assert_eq!(
        outputs[1].description.as_deref(),
        Some("The change needs another pass.")
    );
}

#[test]
fn a_described_output_without_a_description_is_a_bare_label() {
    let yaml = with_choices(
        "      approved: { next: done }\n      rejected: { description: '  ', next: done }",
    );

    let definition = load_from_str(&yaml).expect("the object form without a description loads");
    let outputs = &state(&definition, "review").choices;

    assert_eq!(outputs[0].description, None);
    assert_eq!(outputs[1].description, None, "a blank description is none");
}

#[test]
fn an_output_object_with_an_unknown_key_is_rejected_with_the_state() {
    let yaml = with_choices(
        "      approved: { next: done }\n      rejected: { descripton: typo in the key, next: done }",
    );

    let message = load_from_str(&yaml)
        .expect_err("a misspelled key in an output must be rejected")
        .to_string();
    assert!(message.contains("descripton"), "names the key: {message}");
    assert!(
        message.contains("states.review"),
        "names the state: {message}"
    );
}

#[test]
fn an_output_object_without_a_label_is_rejected_with_the_state() {
    let yaml = r#"
name: described-outputs
version: 1
states:
  review:
    action:
      type: script
      command: ./review.sh
    choices:
      - approved
      - description: a label is missing here
    transitions:
      approved: done
      rejected: done
  done:
    description: end
terminal_states: [done]
"#;

    let message = load_from_str(&yaml)
        .expect_err("an output object needs a label")
        .to_string();
    assert!(
        message.contains("label"),
        "names the missing field: {message}"
    );
    assert!(
        message.contains("states.review"),
        "names the state: {message}"
    );
}

// ---------------------------------------------------------------------------
// Image overrides (U6, R15)
// ---------------------------------------------------------------------------

const PINNED: &str =
    "ghcr.io/acme/dev@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// The file still loads with a step `image` of any shape, so that
/// validation can name the step: per-step images are not supported.
#[test]
fn a_step_image_loads_but_fails_validation_naming_the_step() {
    for step_image in [
        format!("\"{PINNED}\""),
        "\n      reference: ghcr.io/acme/builder:2026.10\n      digest_policy: resolve".into(),
    ] {
        let yaml = format!(
            r#"
name: images
version: 1
globals:
  image: "{PINNED}"
states:
  build:
    image: {step_image}
    action:
      type: script
      command: make
    choices: [success]
    transitions:
      success: done
  done:
    description: finished
terminal_states: [done]
"#
        );
        let definition = load_from_str(&yaml).expect("loads");

        assert_eq!(
            definition.globals.image,
            Some(narsor_engine::domain::ImageSpec::pinned(PINNED))
        );
        let errors = definition.validate().expect_err("a step image is refused");
        assert!(
            matches!(errors.as_slice(), [ValidationError::StepImage(state)] if state == "build"),
            "{errors:?}"
        );
    }
}

#[test]
fn an_image_mapping_with_a_digest_policy_does_not_load() {
    let yaml = r#"
name: images
version: 1
globals:
  image:
    reference: ubuntu:24.04
    digest_policy: resolve
states:
  done:
    description: finished
terminal_states: [done]
"#;
    assert!(load_from_str(yaml).is_err());
}

const SHOWN_STATES: &str = "states:\n  work:\n    action:\n      type: script\n      command: \
     \"true\"\n    choices: [ok]\n    transitions:\n      ok: done\n  done:\n    \
     description: end\nterminal_states: [done]\n";

#[test]
fn a_display_section_is_ignored_and_reported() {
    let yaml = format!(
        "name: shown\nversion: 1\ndisplay:\n  title: T\n  links:\n    - label: A\n      \
         url: \"https://a.example\"\n{SHOWN_STATES}"
    );

    let loaded = load_from_str_with_diagnostics(&yaml).expect("the file still loads");

    assert_eq!(loaded.definition.name, "shown");
    let [diagnostic] = loaded.diagnostics.as_slice() else {
        panic!("one diagnostic: {:?}", loaded.diagnostics);
    };
    let text = diagnostic.to_string();
    assert!(
        text.contains("'shown'") && text.contains("ignored"),
        "{text}"
    );
    assert!(
        text.contains("unified") && text.contains("exit.set.workspace"),
        "a file in the legacy shape is told to move to the unified shape: {text}"
    );
}

#[test]
fn the_ignored_display_of_a_unified_file_points_at_the_exit_set() {
    let yaml = format!(
        "schema: v2\nname: shown\nversion: 1\ndisplay:\n  links:\n    - label: A\n      \
         url: \"https://a.example\"\nstates:\n  work:\n    action: {{ type: script, command: \
         \"true\" }}\n    exit: {{ next: done }}\n  done:\n    description: end\n\
         terminal_states:\n  done: completed\n"
    );

    let loaded = load_from_str_with_diagnostics(&yaml).expect("loads");

    let text = loaded.diagnostics[0].to_string();
    assert!(text.contains("exit.set.workspace"), "{text}");
    assert!(!text.contains("unified"), "{text}");
}

#[test]
fn an_ignored_display_without_links_has_no_hint_about_the_pull_request() {
    let yaml = format!("name: shown\nversion: 1\ndisplay:\n  title: T\n{SHOWN_STATES}");

    let loaded = load_from_str_with_diagnostics(&yaml).expect("loads");

    let text = loaded.diagnostics[0].to_string();
    assert!(
        text.contains("ignored") && !text.contains("pr_url"),
        "{text}"
    );
}

#[test]
fn a_display_of_any_shape_is_ignored() {
    for display in ["display: {}", "display: text", "display:\n  subtitle: x"] {
        let yaml = format!("name: shown\nversion: 1\n{display}\n{SHOWN_STATES}");
        assert!(load_from_str(&yaml).is_ok(), "{display:?} must load");
    }
}

#[test]
fn a_definition_serialises_without_a_display_key() {
    let definition = load_reference();

    let json = serde_json::to_value(&definition).unwrap();

    assert!(json.get("display").is_none());
}

#[test]
fn a_sealed_definition_that_still_has_display_reads_back() {
    let mut json = serde_json::to_value(load_reference()).unwrap();
    json["display"] = serde_json::json!({"title": "T", "links": []});

    let definition: narsor_engine::domain::WorkflowDefinition =
        serde_json::from_value(json).expect("an old snapshot reads");

    assert_eq!(definition.name, load_reference().name);
}

const UNIFIED_FIXTURES: [&str; 8] = [
    "v2/engine_profile_step.yaml",
    "v2/engine_profile_loop.yaml",
    "v2/prompt_parts.yaml",
    "v2/exit.yaml",
    "v2/set.yaml",
    "v2/scope.yaml",
    "v2/decision_human.yaml",
    "v2/decision_conductor.yaml",
];

fn load_fixture(name: &str) -> WorkflowDefinition {
    load_from_file(fixture_path(name)).unwrap_or_else(|error| panic!("{name} must load: {error}"))
}

fn load_error(yaml: &str) -> String {
    load_from_str(yaml)
        .expect_err("the file must not load")
        .to_string()
}

/// Wraps `states` into a unified-shape file whose only terminal state is `done`.
fn unified(states: &str) -> String {
    format!(
        "schema: v2\nname: unified\nversion: 1\nstates:\n{states}\n  done:\n    description: end\n\
         terminal_states:\n  done: completed\n"
    )
}

fn labels(state: &State) -> Vec<&str> {
    state
        .choices
        .iter()
        .map(|choice| choice.label.as_str())
        .collect()
}

#[test]
fn every_unified_fixture_loads_validates_and_is_not_deprecated() {
    for name in UNIFIED_FIXTURES {
        let yaml = std::fs::read_to_string(fixture_path(name)).unwrap();
        let loaded = load_from_str_with_diagnostics(&yaml)
            .unwrap_or_else(|error| panic!("{name} must load: {error}"));
        assert_eq!(loaded.definition.source_schema, SchemaVersion::V2, "{name}");
        assert!(
            loaded.diagnostics.is_empty(),
            "{name}: {:?}",
            loaded.diagnostics
        );
        if let Err(errors) = loaded.definition.validate() {
            panic!("{name} must validate, got: {errors:?}");
        }
    }
}

#[test]
fn choices_as_a_mapping_compile_to_choices_and_transitions_in_file_order() {
    let definition = load_fixture("v2/exit.yaml");
    let test = state(&definition, "test");

    assert_eq!(labels(test), ["passed", "failed", "timeout"]);
    assert_eq!(test.transitions["passed"], "done");
    assert_eq!(test.transitions["failed"], "implement");
    assert_eq!(test.transitions["timeout"], "gave_up");
    assert_eq!(test.transitions.len(), 3);
    assert_eq!(
        test.choices[0].description.as_deref(),
        Some("Tests are green.")
    );
}

#[test]
fn an_exit_compiles_to_one_reserved_choice_and_one_transition() {
    let definition = load_fixture("v2/exit.yaml");
    let implement = state(&definition, "implement");

    assert_eq!(labels(implement), [EXIT_LABEL]);
    assert!(implement.choices[0].is_exit());
    assert_eq!(implement.choices[0].requires_variables, ["summary"]);
    assert_eq!(
        implement.choices[0].description.as_deref(),
        Some("The change is written.")
    );
    assert_eq!(implement.transitions.len(), 1);
    assert_eq!(implement.transitions[EXIT_LABEL], "test");
}

#[test]
fn terminal_states_of_a_unified_file_carry_their_status() {
    let definition = load_fixture("v2/exit.yaml");

    assert_eq!(
        state(&definition, "gave_up").terminal_status,
        Some(TerminalStatus::Failed)
    );
    assert!(state(&definition, "implement")
        .choices
        .iter()
        .all(|choice| !choice.label.is_empty()));
}

#[test]
fn set_compiles_onto_the_choice_that_declares_it() {
    let definition = load_fixture("v2/set.yaml");

    let exit = &state(&definition, "implement").choices[0];
    assert_eq!(exit.set.global["autopilot"], "best-effort");
    assert_eq!(exit.set.local["notes"], "");

    let review = state(&definition, "review");
    assert_eq!(review.choices[0].set.global["autopilot"], "off");
    assert!(review.choices[1].set.is_empty());
}

#[test]
fn variables_carry_scope_source_type_and_options() {
    let definition = load_fixture("v2/set.yaml");
    let variables = &state(&definition, "implement").variables;

    let summary = &variables[0];
    assert_eq!(summary.scope, VariableScope::Global);
    assert_eq!(summary.source, VariableSource::Step);
    assert_eq!(summary.variable_type, None);

    let autopilot = &variables[1];
    assert_eq!(autopilot.source, VariableSource::Workflow);
    assert_eq!(autopilot.description, None);
    assert_eq!(autopilot.options, ["off", "on", "best-effort"]);

    let notes = &variables[2];
    assert_eq!(notes.scope, VariableScope::Local);
    assert_eq!(notes.variable_type, Some(VariableType::Text));
    assert!(notes.is_local());
    assert!(!summary.is_local());
}

#[test]
fn a_decision_step_names_who_decides() {
    let definition = load_fixture("v2/decision_conductor.yaml");
    let by = |id: &str| match &state(&definition, id).action {
        Some(ActionConfig::Decision(decision)) => decision.by,
        other => panic!("'{id}' must be a decision, got {other:?}"),
    };

    assert_eq!(by("triage"), DecisionMaker::Conductor);
    assert_eq!(by("approval"), DecisionMaker::Human);
    assert_eq!(
        labels(state(&definition, "triage")),
        ["fix", "flaky", "escalate"]
    );
}

#[test]
fn a_step_cannot_have_both_exit_and_choices() {
    let yaml = unified(
        "  work:\n    action: { type: script, command: ./a.sh }\n    exit: { next: done }\n    \
         choices:\n      ok: { next: done }",
    );
    assert!(load_error(&yaml).contains("'exit' or 'choices'"));
}

#[test]
fn a_terminal_state_cannot_have_an_exit_or_choices() {
    for body in ["exit: { next: done }", "choices: { ok: { next: done } }"] {
        let yaml = format!(
            "schema: v2\nname: x\nversion: 1\nstates:\n  work:\n    action: {{ type: script, \
             command: ./a.sh }}\n    exit: {{ next: done }}\n  done:\n    {body}\n\
             terminal_states: {{ done: completed }}\n"
        );
        assert!(
            load_error(&yaml).contains("terminal state 'done'"),
            "{body}"
        );
    }
}

#[test]
fn the_label_reserved_for_exit_cannot_be_a_choice() {
    let yaml = unified(
        "  work:\n    action: { type: script, command: ./a.sh }\n    choices:\n      exit: { next: done }",
    );
    let error = load_error(&yaml);
    assert!(
        error.contains("reserved") && error.contains(EXIT_LABEL),
        "{error}"
    );
}

#[test]
fn a_choice_needs_a_target_and_knows_only_its_own_fields() {
    let without_next = unified(
        "  work:\n    action: { type: script, command: ./a.sh }\n    choices:\n      ok: { description: x }",
    );
    assert!(load_error(&without_next).contains("next"));

    let stray_label = unified(
        "  work:\n    action: { type: script, command: ./a.sh }\n    choices:\n      ok: { label: ok, next: done }",
    );
    assert!(load_error(&stray_label).contains("label"));
}

#[test]
fn a_set_value_is_a_scalar_and_local_is_a_mapping() {
    let state = |set: &str| {
        unified(&format!(
            "  work:\n    action: {{ type: script, command: ./a.sh }}\n    exit: {{ set: {set}, next: done }}"
        ))
    };
    assert!(load_error(&state("{ a: [1] }")).contains("set.a"));
    assert!(load_error(&state("{ local: 1 }")).contains("set.local"));
    assert!(load_error(&state("{ local: { b: { c: 1 } } }")).contains("set.local.b"));
    assert!(load_from_str(&state("{ a: 1, b: true, c: text, local: { d: 2 } }")).is_ok());
}

#[test]
fn set_workspace_is_a_mapping_of_workspace_name_to_values() {
    let state = |set: &str| {
        unified(&format!(
            "  work:\n    action: {{ type: script, command: ./a.sh }}\n    exit: {{ set: {set}, next: done }}"
        ))
    };
    assert!(load_error(&state("{ workspace: 1 }")).contains("set.workspace"));
    assert!(load_error(&state("{ workspace: { code: 1 } }")).contains("set.workspace"));
    assert!(load_error(&state("{ workspace: { code: { pr: [1] } } }"))
        .contains("set.workspace.code.pr"));

    let definition = load_from_str(&state(
        "{ workspace: { code: { pr_url: \"{{ context.u }}\" } } }",
    ))
    .expect("loads");
    let exit = &definition.states["work"].choices[0];
    assert_eq!(exit.set.workspace["code"]["pr_url"], "{{ context.u }}");
}

#[test]
fn set_workspace_is_not_available_outside_the_unified_shape() {
    let legacy_v2 = "schema: v2\nname: x\nversion: 1\nstates:\n  work:\n    action: { type: script, \
                     command: ./a.sh }\n    choices: [ok]\n    set: { workspace: { code: { pr: 1 } } }\n    \
                     transitions: { ok: done }\n  done: {}\nterminal_states: [done]\n";
    let v1 = "name: x\nversion: 1\nstates:\n  work:\n    action: { type: script, command: ./a.sh }\n    \
              exit: { set: { workspace: { code: { pr: 1 } } }, next: done }\n  done: {}\n\
              terminal_states: [done]\n";
    assert!(load_from_str(legacy_v2).is_err());
    assert!(load_from_str(v1).is_err());
}

#[test]
fn a_step_variable_named_workspace_does_not_load() {
    let unified_yaml = unified(
        "  work:\n    action: { type: agent, message: p }\n    variables:\n      - { name: workspace }\n    \
         exit: { next: done }",
    );
    let error = load_error(&unified_yaml);
    assert!(
        error.contains("workspace") && error.contains("reserved"),
        "{error}"
    );

    let legacy =
        "name: x\nversion: 1\nstates:\n  work:\n    action: { type: agent, prompt: p }\n    \
                  variables:\n      - { name: workspace, description: d }\n    choices: [ok]\n    \
                  transitions: { ok: done }\n  done: {}\nterminal_states: [done]\n";
    assert!(load_error(legacy).contains("reserved"));

    let other = unified(
        "  work:\n    action: { type: agent, message: p }\n    variables:\n      - { name: workspaces }\n    \
         exit: { next: done }",
    );
    assert!(load_from_str(&other).is_ok());
}

#[test]
fn a_variable_of_a_unified_step_is_never_named_with_the_local_prefix() {
    let yaml = unified(
        "  work:\n    action: { type: agent, message: p }\n    variables:\n      - { name: local.x }\n    \
         exit: { next: done }",
    );
    assert!(load_error(&yaml).contains("scope: local"));
}

#[test]
fn the_unified_shape_has_no_human_gate_decision_block_or_transitions() {
    let human = unified(
        "  work:\n    action: { type: human, message: m }\n    choices:\n      ok: { next: done }",
    );
    assert!(load_error(&human).contains("'by: human'"));

    // These keys mark the legacy shape, so with them the file is read as such
    // and the unified-only parts fail there.
    let transitions = unified(
        "  work:\n    action: { type: script, command: ./a.sh }\n    exit: { next: done }\n    \
         transitions: { ok: done }",
    );
    let error = load_error(&transitions);
    assert!(
        error.contains("legacy state shape") && error.contains("transitions"),
        "{error}"
    );
}

#[test]
fn a_decision_action_needs_the_unified_shape() {
    let yaml = "name: x\nversion: 1\nstates:\n  ask:\n    action: { type: decision, by: human, \
                message: m }\n    choices: [ok]\n    transitions: { ok: end }\n  end: {}\n\
                terminal_states: [end]\n";
    assert!(load_error(yaml).contains("decision"));
}

#[test]
fn a_v2_file_in_the_legacy_shape_loads_and_is_reported_as_deprecated() {
    let yaml = std::fs::read_to_string(fixture_path("legacy/code_and_docs.yaml")).unwrap();
    let loaded = load_from_str_with_diagnostics(&yaml).expect("the legacy v2 shape must load");

    assert_eq!(loaded.definition.source_schema, SchemaVersion::V2);
    assert_eq!(
        loaded.diagnostics,
        [LoadDiagnostic::DeprecatedStateShape {
            workflow: "code-and-docs".to_string()
        }]
    );
    let implement = state(&loaded.definition, "implement");
    assert_eq!(labels(implement), ["done"]);
    assert_eq!(implement.transitions["done"], "document");
}

#[test]
fn a_legacy_v2_file_without_any_transitions_is_still_legacy_through_its_list_forms() {
    // Only terminal states, listed the old way: no state carries a legacy key,
    // the list form of `terminal_states` is what gives the shape away.
    let yaml = "schema: v2\nname: x\nversion: 1\nstates:\n  done:\n    description: d\n\
                terminal_states: [done]\n";
    let loaded = load_from_str_with_diagnostics(yaml).expect("loads");
    assert_eq!(loaded.diagnostics.len(), 1);
}

#[test]
fn v1_files_and_unified_files_raise_no_diagnostics() {
    let v1 = std::fs::read_to_string(fixture_path("legacy/implement_feature.yaml")).unwrap();
    assert!(load_from_str_with_diagnostics(&v1)
        .unwrap()
        .diagnostics
        .is_empty());

    let unified = std::fs::read_to_string(fixture_path("v2/exit.yaml")).unwrap();
    assert!(load_from_str_with_diagnostics(&unified)
        .unwrap()
        .diagnostics
        .is_empty());
}

#[test]
fn a_definition_serialized_before_the_unified_shape_still_deserializes() {
    // What a pinned definition looked like: no scope, source, type, options,
    // `set` or decision action anywhere.
    let stored = serde_json::json!({
        "id": "wf", "name": "wf", "version": 1, "initial_state": "work",
        "states": {
            "work": {
                "id": "work",
                "action": {"type": "agent", "prompt": "p", "history": true},
                "variables": [{"name": "summary", "description": "What was done"}],
                "choices": [{"label": "done", "requires_variables": ["summary"]}],
                "transitions": {"done": "end"}
            },
            "end": {"id": "end", "terminal": true}
        }
    });
    let definition: WorkflowDefinition = serde_json::from_value(stored).expect("old record loads");

    let work = state(&definition, "work");
    assert_eq!(work.variables[0].scope, VariableScope::Global);
    assert_eq!(work.variables[0].source, VariableSource::Step);
    assert!(work.variables[0].options.is_empty());
    assert!(work.choices[0].set.is_empty());
}

#[test]
fn a_definition_round_trips_through_json_with_its_new_fields() {
    let definition = load_fixture("v2/set.yaml");
    let json = serde_json::to_value(&definition).unwrap();
    let back: WorkflowDefinition = serde_json::from_value(json).unwrap();

    let implement = state(&back, "implement");
    assert_eq!(
        implement.choices[0].set,
        state(&definition, "implement").choices[0].set
    );
    assert_eq!(
        implement.variables,
        state(&definition, "implement").variables
    );
    assert_eq!(implement.variables[2].scope, VariableScope::Local);

    let conductor = load_fixture("v2/decision_conductor.yaml");
    let json = serde_json::to_value(&conductor).unwrap();
    let back: WorkflowDefinition = serde_json::from_value(json).unwrap();
    assert!(matches!(
        &state(&back, "triage").action,
        Some(ActionConfig::Decision(decision)) if decision.by == DecisionMaker::Conductor
    ));
}

#[test]
fn a_legacy_definition_serializes_without_the_new_fields() {
    let json = serde_json::to_value(load_legacy_reference()).unwrap();
    let mut variables_seen = 0;

    for state in json["states"].as_object().unwrap().values() {
        for variable in state["variables"].as_array().into_iter().flatten() {
            variables_seen += 1;
            let keys: Vec<&str> = variable
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert!(
                keys.iter().all(|key| ["name", "description"].contains(key)),
                "{keys:?}"
            );
        }
        for choice in state["choices"].as_array().into_iter().flatten() {
            assert!(choice.get("set").is_none(), "{choice}");
        }
    }
    assert!(
        variables_seen > 0,
        "the reference example defines variables"
    );
}

// ---------------------------------------------------------------------------
// Agent actions saved before the harness step settings had a type of their own
// ---------------------------------------------------------------------------

/// The two agent actions in `tests/fixtures/persisted/`, written by the code
/// from before `HarnessStepConfig` existed: one with every field set, one with
/// none of the optional ones. The full one still carries `plan: true`, a field
/// that is gone since the conductor no longer profiles the steps: it is read
/// and ignored, and no longer written.
const PERSISTED_AGENT_ACTIONS: &str = "persisted/agent_actions_before_harness_step";

fn persisted_text(extension: &str) -> String {
    std::fs::read_to_string(fixture_path(&format!(
        "{PERSISTED_AGENT_ACTIONS}.{extension}"
    )))
    .expect("the persisted fixture exists")
}

/// The actions the fixture holds, as they were built when it was written.
fn expected_persisted_actions() -> Vec<narsor_engine::domain::AgentActionConfig> {
    use narsor_engine::domain::{
        AgentActionConfig, HarnessStepConfig, PromptPart, PromptText, StepCeiling, WorkspaceRef,
    };
    let full = AgentActionConfig {
        harness_step: HarnessStepConfig {
            harness: Some("claude-code".into()),
            // Never persisted: it reads back empty.
            permission_grants: Vec::new(),
            skip_output_contract: false,
            model: Some("medium".into()),
            effort: Some("high".into()),
            ceiling: Some(StepCeiling {
                model: Some("large".into()),
                effort: Some("max".into()),
            }),
            workspace_access: Some(WorkspaceAccess::ReadOnly),
            workspace: Some(WorkspaceRef::Current),
            parameters: [(
                "temperature".to_string(),
                serde_json::json!({ "value": 0.2, "tags": ["a", "b"], "n": 3 }),
            )]
            .into(),
            read_only_paths: vec!["docs".into(), "specs/api".into()],
            // Saved before the marker existed: not pinned.
            own_model_and_effort: false,
        },
        prompt: PromptText::from_parts(vec![
            PromptPart::always("Implement {{ task }}."),
            PromptPart::when("Mind {{ note }}.", vec!["note".into()]),
        ]),
        history: false,
    };
    let minimal = AgentActionConfig {
        harness_step: HarnessStepConfig::default(),
        prompt: PromptText::plain("Do the thing."),
        history: true,
    };
    vec![full, minimal]
}

fn agent_configs(actions: Vec<ActionConfig>) -> Vec<narsor_engine::domain::AgentActionConfig> {
    actions
        .into_iter()
        .map(|action| match action {
            ActionConfig::Agent(config) => config,
            other => panic!("an agent action, got {other:?}"),
        })
        .collect()
}

#[test]
fn agent_actions_saved_before_the_harness_step_type_read_back_unchanged() {
    let expected = format!("{:?}", expected_persisted_actions());

    let from_json: Vec<ActionConfig> =
        serde_json::from_str(&persisted_text("json")).expect("the saved JSON reads back");
    let from_yaml: Vec<ActionConfig> =
        serde_yaml::from_str(&persisted_text("yaml")).expect("the saved YAML reads back");

    assert_eq!(format!("{:?}", agent_configs(from_json)), expected);
    assert_eq!(format!("{:?}", agent_configs(from_yaml)), expected);
}

#[test]
fn agent_actions_are_saved_in_the_shape_they_had_before_the_harness_step_type() {
    let actions: Vec<ActionConfig> = expected_persisted_actions()
        .into_iter()
        .map(ActionConfig::Agent)
        .collect();

    // The removed `plan` field is the one difference: it is no longer written.
    let json = serde_json::to_value(&actions).expect("the actions serialize to JSON");
    let mut saved_json: serde_json::Value =
        serde_json::from_str(&persisted_text("json")).expect("the fixture is JSON");
    assert_eq!(
        saved_json[0].as_object_mut().unwrap().remove("plan"),
        Some(serde_json::json!(true))
    );
    assert_eq!(json, saved_json);

    let yaml = serde_yaml::to_value(&actions).expect("the actions serialize to YAML");
    let mut saved_yaml: serde_yaml::Value =
        serde_yaml::from_str(&persisted_text("yaml")).expect("the fixture is YAML");
    assert_eq!(
        saved_yaml[0].as_mapping_mut().unwrap().remove("plan"),
        Some(serde_yaml::Value::Bool(true))
    );
    assert_eq!(yaml, saved_yaml);

    let reread: Vec<ActionConfig> =
        serde_yaml::from_str(&serde_yaml::to_string(&actions).unwrap()).expect("reads back");
    assert_eq!(
        format!("{:?}", agent_configs(reread)),
        format!("{:?}", expected_persisted_actions())
    );
}

#[test]
fn a_saved_execution_definition_with_the_removed_plan_flag_still_reads() {
    // The definition an execution carries (the launch spec's JSON snapshot),
    // as a build that still had `plan: true` saved it.
    let mut saved = serde_json::to_value(load_fixture("v2/engine_step_profile.yaml"))
        .expect("the definition serializes");
    saved["states"]["plan"]["action"]["plan"] = serde_json::json!(true);

    let from_json: WorkflowDefinition =
        serde_json::from_value(saved.clone()).expect("the saved JSON reads back");
    let from_yaml: WorkflowDefinition =
        serde_yaml::from_str(&serde_yaml::to_string(&saved).unwrap())
            .expect("the saved YAML reads back");

    for definition in [from_json, from_yaml] {
        assert!(matches!(
            state(&definition, "plan").action,
            Some(ActionConfig::Agent(_))
        ));
        let again = serde_json::to_value(&definition).unwrap();
        assert!(again["states"]["plan"]["action"].get("plan").is_none());
    }
}

// --- `type: profile` (U4) -------------------------------------------------

fn harness_step<'a>(
    definition: &'a WorkflowDefinition,
    id: &str,
) -> &'a narsor_engine::domain::HarnessStepConfig {
    state(definition, id)
        .action
        .as_ref()
        .and_then(ActionConfig::harness_step)
        .unwrap_or_else(|| panic!("'{id}' must run a harness"))
}

#[test]
fn a_profile_step_with_an_exit_loads_read_only() {
    let definition = load_fixture("v2/engine_profile_step.yaml");
    let profile = state(&definition, "profile");

    let Some(ActionConfig::Profile(config)) = &profile.action else {
        panic!("'profile' must be a profile step, got {:?}", profile.action);
    };
    assert_eq!(labels(profile), [EXIT_LABEL]);
    assert_eq!(
        config.harness_step.workspace_access,
        Some(WorkspaceAccess::ReadOnly)
    );
    assert_eq!(config.harness_step.model.as_deref(), Some("small"));
    assert!(config.prompt.to_string().contains("{{ steps.plan.reply }}"));
    // A profile step is never on the list it writes.
    assert!(!profile.action.as_ref().unwrap().is_profile_candidate());
}

#[test]
fn a_profile_step_with_a_workspaces_section_takes_its_access_from_it() {
    let yaml = r#"
schema: v2
name: sectioned
version: 1
globals:
  workspaces:
    code: { primary: true, repository: code-repo }
states:
  profile:
    action: { type: profile, message: judge }
    workspaces: { root: code }
    exit: { next: done }
  done:
    description: end
terminal_states:
  done: completed
"#;
    let definition = load_from_str(yaml).expect("the workflow loads");
    let profile = state(&definition, "profile");
    // Left to the section, which the engine reads when the action runs.
    assert_eq!(harness_step(&definition, "profile").workspace_access, None);
    assert_eq!(profile.workspace_access(), Some(WorkspaceAccess::ReadWrite));
}

#[test]
fn a_step_with_its_own_model_and_effort_and_no_ceiling_is_pinned() {
    // AE1.
    let definition = load_fixture("v2/engine_profile_step.yaml");
    let build = harness_step(&definition, "build");
    assert!(build.own_model_and_effort);
    assert!(build.is_pinned());
    assert!(!state(&definition, "build")
        .action
        .as_ref()
        .unwrap()
        .is_profile_candidate());
}

#[test]
fn a_step_with_a_ceiling_is_not_pinned() {
    // AE2.
    let definition = load_fixture("v2/engine_profile_step.yaml");
    let work = harness_step(&definition, "work");
    assert!(work.own_model_and_effort);
    assert!(!work.is_pinned());
    assert!(state(&definition, "work")
        .action
        .as_ref()
        .unwrap()
        .is_profile_candidate());
}

#[test]
fn a_model_and_effort_from_the_globals_do_not_pin_a_step() {
    let definition = load_fixture("v2/engine_profile_step.yaml");
    let review = harness_step(&definition, "review");
    assert_eq!(review.model.as_deref(), Some("medium"));
    assert_eq!(review.effort.as_deref(), Some("medium"));
    assert!(!review.own_model_and_effort);
    assert!(!review.is_pinned());
}

#[test]
fn a_step_with_only_one_own_value_is_not_pinned() {
    let yaml = unified(
        "  build:\n    action: { type: agent, message: b, model: small }\n    exit: { next: done }",
    );
    let definition = load_from_str(&yaml).expect("the workflow loads");
    assert!(!harness_step(&definition, "build").is_pinned());
}

#[test]
fn the_general_ceiling_unpins_a_step_with_its_own_values() {
    let yaml = r#"
schema: v2
name: capped
version: 1
globals:
  default_model: medium
  default_effort: medium
  ceiling: { model: large, effort: high }
states:
  build:
    action: { type: agent, message: b, model: small, effort: low }
    exit: { next: done }
  done:
    description: end
terminal_states:
  done: completed
"#;
    let definition = load_from_str(yaml).expect("the workflow loads");
    let build = harness_step(&definition, "build");
    assert!(build.own_model_and_effort);
    assert!(build.ceiling.is_some(), "the general ceiling is inherited");
    assert!(!build.is_pinned());
}

#[test]
fn the_own_values_marker_survives_a_saved_definition() {
    let definition = load_fixture("v2/engine_profile_step.yaml");
    let saved = serde_json::to_string(&definition).expect("the definition serializes");
    let reread: WorkflowDefinition = serde_json::from_str(&saved).expect("it reads back");
    assert!(harness_step(&reread, "build").is_pinned());
    assert!(!harness_step(&reread, "review").is_pinned());
    assert!(matches!(
        state(&reread, "profile").action,
        Some(ActionConfig::Profile(_))
    ));
}

#[test]
fn a_definition_saved_before_the_marker_reads_as_not_pinned() {
    let definition = load_fixture("v2/engine_profile_step.yaml");
    let mut saved = serde_json::to_value(&definition).expect("the definition serializes");
    let build = &mut saved["states"]["build"]["action"];
    assert_eq!(build["own_model_and_effort"], serde_json::json!(true));
    build
        .as_object_mut()
        .unwrap()
        .remove("own_model_and_effort");

    let reread: WorkflowDefinition = serde_json::from_value(saved).expect("it reads back");
    let build = harness_step(&reread, "build");
    assert_eq!(build.model.as_deref(), Some("small"));
    assert!(!build.own_model_and_effort);
    assert!(!build.is_pinned());
}

#[test]
fn an_unknown_field_in_a_profile_action_is_rejected() {
    let error = load_error(&unified(
        "  profile:\n    action: { type: profile, message: judge, history: false }\n    exit: { next: done }",
    ));
    assert!(error.contains("history"), "{error}");
}

#[test]
fn a_profile_step_needs_the_unified_shape() {
    let error = load_error(
        "schema: v2\nname: legacy\nversion: 1\nstates:\n  profile:\n    action: { type: profile, prompt: judge }\n    choices: [success]\n    transitions: { success: done }\n  done:\n    description: end\nterminal_states: [done]\n",
    );
    assert!(
        error.contains("'profile'") && error.contains("unified state shape"),
        "{error}"
    );
}

#[test]
fn a_profile_step_with_choices_is_rejected_when_validated() {
    let yaml = unified(
        "  profile:\n    action: { type: profile, message: judge }\n    choices:\n      easy: { next: done }\n      hard: { next: done }",
    );
    let errors = load_from_str(&yaml)
        .expect("the workflow loads")
        .validate()
        .expect_err("a profile step has a single exit");
    let messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
    assert!(
        messages
            .iter()
            .any(|m| m.contains("State 'profile' is a profile step and needs a single 'exit'")),
        "{messages:?}"
    );
}

#[test]
fn a_profile_step_with_variables_or_artifacts_is_rejected_when_validated() {
    for definitions in [
        "    variables:\n      - { name: size, type: text }",
        "    artifacts:\n      - { name: report, description: a report }",
    ] {
        let yaml = unified(&format!(
            "  profile:\n    action: {{ type: profile, message: judge }}\n{definitions}\n    exit: {{ next: done }}"
        ));
        let errors = load_from_str(&yaml)
            .expect("the workflow loads")
            .validate()
            .expect_err("a profile step defines nothing");
        assert!(
            errors.iter().any(|e| e
                .to_string()
                .contains("is a profile step and cannot define variables or artifacts")),
            "{errors:?}"
        );
    }
}

/// A legacy state with the given action block, ending in a terminal state.
fn legacy_step(action: &str) -> String {
    format!(
        "name: alias\nversion: 1\nstates:\n  work:\n    action: {action}\n    choices: [done]\n    \
         transitions: {{ done: finished }}\n  finished: {{ description: done }}\n\
         terminal_states: [finished]\n"
    )
}

/// A unified step with the given action block.
fn unified_step(action: &str) -> String {
    format!(
        "schema: v2\nname: alias\nversion: 1\nstates:\n  work:\n    action: {action}\n    \
         choices:\n      done: {{ next: finished }}\n  finished:\n    description: done\n\
         terminal_states:\n  finished: completed\n"
    )
}

#[test]
fn prompt_is_an_alias_of_message_on_every_step_text() {
    let rows = [
        legacy_step("{ type: agent, KEY: look }"),
        legacy_step("{ type: human, KEY: look }"),
        unified_step("{ type: agent, KEY: look }"),
        unified_step("{ type: profile, KEY: look }"),
        unified_step("{ type: decision, by: human, KEY: look }"),
        unified_step(
            "{ type: decision, by: human, KEY: [ { text: look, when: \"{{ vars.x }}\" } ] }",
        ),
    ];
    for row in rows {
        let load = |key: &str| load_from_str(&row.replace("KEY", key));
        let a = load("message").unwrap_or_else(|e| panic!("message must load: {e}\n{row}"));
        let b = load("prompt").unwrap_or_else(|e| panic!("prompt must load: {e}\n{row}"));
        assert_eq!(
            serde_json::to_value(&a).unwrap(),
            serde_json::to_value(&b).unwrap(),
            "{row}"
        );
    }
}

#[test]
fn a_step_with_message_and_prompt_is_rejected_with_the_alias_hint() {
    let rows = [
        legacy_step("{ type: agent, message: a, prompt: b }"),
        unified_step("{ type: decision, by: human, message: a, prompt: b }"),
    ];
    for row in rows {
        let error = load_from_str(&row).unwrap_err().to_string();
        assert!(error.contains("states.work"), "{error}");
        assert!(error.contains("'message' and 'prompt'"), "{error}");
        assert!(error.contains("keep only 'message'"), "{error}");
    }
}

#[test]
fn an_agent_step_without_step_text_names_message_as_missing() {
    let error = load_from_str(&unified_step("{ type: agent }"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("states.work"), "{error}");
    assert!(error.contains("missing field `message`"), "{error}");
}
