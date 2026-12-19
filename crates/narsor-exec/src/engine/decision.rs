//! Choosing the transition a finished action selects.
//!
//! The label the action returned *is* the decision, and its `reason` the
//! reasoning. There is no expression engine — D6 makes the mapping static on
//! purpose. A fork someone other than the step decides is a `decision` step,
//! which runs as its own action.
//!
//! # Where label validation lives
//!
//! Also here, and nowhere else. Executors deliberately report whatever label
//! they observed ([`crate::engine::actions`]), because only the state knows
//! which labels are permitted. [`check_label`] is the single gate: it is what
//! turns a label of `weird` into a failure naming the permitted set, and it is
//! where D20 (an agent that has to be told to pick again) will hook in.

use crate::domain::{
    ActionResult, ChoiceDefinition, DecisionProviderType, OutputLabel, State, StateId,
};

/// A decision that was reached.
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionOutcome {
    /// The label selected, still to be checked with [`check_label`].
    pub label: OutputLabel,

    /// Who selected it.
    pub provider: DecisionProviderType,

    /// Why, when the provider can say.
    pub reasoning: Option<String>,
}

impl DecisionOutcome {
    /// The provider name as the event log and `docs/dev/workflow-schema.md` spell it.
    pub fn provider_name(&self) -> &'static str {
        provider_name(&self.provider)
    }
}

/// The schema spelling of a provider type.
pub fn provider_name(provider: &DecisionProviderType) -> &'static str {
    match provider {
        DecisionProviderType::Rules => "rules",
        DecisionProviderType::Agent => "agent",
        DecisionProviderType::Human => "human",
        DecisionProviderType::Conductor => "conductor",
    }
}

/// Everything that can stop a decision from being usable.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DecisionError {
    /// The action returned a label the state does not declare.
    #[error(
        "action of state '{state}' returned output label '{label}', which the state \
         does not declare; permitted labels are: {}",
        permitted.join(", ")
    )]
    LabelNotDeclared {
        /// The state whose action ran.
        state: StateId,
        /// The label that came back.
        label: OutputLabel,
        /// The labels the state declares in `choices`.
        permitted: Vec<OutputLabel>,
    },

    /// The label is declared but the state has no transition for it.
    ///
    /// Static validation (§5.1) rules this out before an execution starts; it
    /// is still checked here because the engine must never guess where to go.
    #[error("state '{state}' declares output '{label}' but has no transition for it")]
    NoTransition {
        /// The state whose action ran.
        state: StateId,
        /// The label with nowhere to go.
        label: OutputLabel,
    },
}

/// The labels a state declares, in declaration order.
pub fn permitted_labels(state: &State) -> Vec<OutputLabel> {
    state
        .choices
        .iter()
        .map(|output| output.label.clone())
        .collect()
}

/// The outputs a state declares, descriptions included, in declaration order.
///
/// The same set as [`permitted_labels`], for the places that offer the labels
/// to someone choosing between them and should say what each one means.
pub fn permitted_outputs(state: &State) -> Vec<ChoiceDefinition> {
    state.choices.clone()
}

/// The decision a finished action makes: the label it returned, with its
/// reason as the reasoning.
pub fn decide(result: &ActionResult) -> DecisionOutcome {
    DecisionOutcome {
        label: result.output_label.clone(),
        provider: DecisionProviderType::Rules,
        reasoning: Some(result.reason.trim())
            .filter(|reason| !reason.is_empty())
            .map(ToString::to_string),
    }
}

/// Checks a label against the state and returns the state it transitions to.
pub fn check_label<'a>(state: &'a State, label: &str) -> Result<&'a StateId, DecisionError> {
    let permitted = permitted_labels(state);

    if !permitted.iter().any(|declared| declared == label) {
        return Err(DecisionError::LabelNotDeclared {
            state: state.id.clone(),
            label: label.to_string(),
            permitted,
        });
    }

    state
        .transitions
        .get(label)
        .ok_or_else(|| DecisionError::NoTransition {
            state: state.id.clone(),
            label: label.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ChoiceDefinition;
    use std::collections::HashMap;

    fn state() -> State {
        let mut transitions = HashMap::new();
        transitions.insert("success".to_string(), "next".to_string());

        State {
            id: "check".to_string(),
            max_entries: None,
            description: None,
            action: None,
            variables: Vec::new(),
            artifacts: Vec::new(),
            choices: vec![
                ChoiceDefinition {
                    label: "success".to_string(),
                    requires_variables: Vec::new(),
                    requires_artifacts: Vec::new(),
                    description: None,
                    requires_human_approval: false,
                    resume_comment_field: None,
                    exit: false,
                    set: Default::default(),
                },
                ChoiceDefinition {
                    label: "orphan".to_string(),
                    requires_variables: Vec::new(),
                    requires_artifacts: Vec::new(),
                    description: None,
                    requires_human_approval: false,
                    resume_comment_field: None,
                    exit: false,
                    set: Default::default(),
                },
            ],
            transitions,
            timeout_secs: None,
            retry_policy: None,
            terminal: false,
            terminal_status: None,
            workspace: None,
            declares_image: false,
        }
    }

    fn result(label: &str) -> ActionResult {
        ActionResult::new(label)
    }

    #[test]
    fn rules_take_the_label_the_action_returned() {
        assert_eq!(
            decide(&result("success")),
            DecisionOutcome {
                label: "success".to_string(),
                provider: DecisionProviderType::Rules,
                reasoning: None,
            }
        );
    }

    #[test]
    fn an_undeclared_label_names_the_permitted_ones() {
        let state = state();
        let error = check_label(&state, "weird").expect_err("label is not declared");
        let message = error.to_string();
        assert!(message.contains("'weird'"), "{message}");
        assert!(message.contains("success, orphan"), "{message}");
    }

    #[test]
    fn a_declared_label_without_a_transition_is_refused() {
        let state = state();
        assert_eq!(
            check_label(&state, "orphan").expect_err("no transition"),
            DecisionError::NoTransition {
                state: "check".to_string(),
                label: "orphan".to_string(),
            }
        );
    }

    #[test]
    fn a_declared_label_resolves_to_its_target_state() {
        let state = state();
        assert_eq!(check_label(&state, "success").expect("target"), "next");
    }
}
