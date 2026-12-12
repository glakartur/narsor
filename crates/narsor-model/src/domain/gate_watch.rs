//! What a `decision` gate with a `watch` block waits with: the projection
//! of the gate's declarations the server puts its wait episode on an
//! observer queue with. The runner reports only the step and the rendered
//! params.

use narsor_protocol::controller::{GateWatch, GateWatchChoice, GateWatchVariable};

use crate::domain::{
    ActionConfig, DecisionMaker, GateWatchConfig, State, VariableSource, VariableType,
};

impl State {
    /// The `watch` block of this state when it is a gate an observer queue
    /// watches: a decision the operator answers, with `watch`. `None` for
    /// every other state.
    pub fn watched_gate(&self) -> Option<&GateWatchConfig> {
        match &self.action {
            Some(ActionConfig::Decision(decision)) if decision.by == DecisionMaker::Human => {
                decision.watch.as_ref()
            }
            _ => None,
        }
    }
}

/// What the gate `state` with `watch` waits with: the queue and the params
/// of `watch` as given (rendered by the caller), and the choices and
/// variables an answer may use, the same as the operator's form offers:
/// every choice, and every variable the step may give.
pub fn gate_watch(state: &State, watch: &GateWatchConfig) -> GateWatch {
    GateWatch {
        step: state.id.clone(),
        queue: watch.queue.clone(),
        params: watch.params.clone(),
        choices: state
            .choices
            .iter()
            .map(|choice| GateWatchChoice {
                name: choice.label.clone(),
                description: choice.description.clone(),
                requires_variables: choice.requires_variables.clone(),
            })
            .collect(),
        variables: state
            .variables
            .iter()
            .filter(|variable| variable.source == VariableSource::Step)
            .map(|variable| GateWatchVariable {
                name: variable.name.clone(),
                variable_type: variable.variable_type.map(variable_type_name),
                description: variable.description.clone(),
                options: variable.options.clone(),
            })
            .collect(),
    }
}

/// The name of `variable_type` in the YAML contract.
fn variable_type_name(variable_type: VariableType) -> String {
    match variable_type {
        VariableType::String => "string",
        VariableType::Text => "text",
        VariableType::Select => "select",
        VariableType::Integer => "integer",
        VariableType::Boolean => "boolean",
    }
    .to_string()
}
