//! Edits of a task that the conductor makes for the owner: the model and
//! effort of a step, and global variables.
//!
//! Rules for both:
//!
//! * Every check that can refuse runs before the first write.
//! * Writers of one execution go through one lock ([`edit_lock`]) around
//!   their read, merge and write. A `profile` step's own write
//!   ([`Engine::store_step_profile`]) takes the same lock.
//! * A step profile is a file that every attempt reads when it starts, so it
//!   is safe to write at any time. A variable is not: the running step must
//!   not see it, and only the pass that holds the claim writes `state.json`.
//!   With a pass running, a variable edit waits in `pending-edits.json`; the
//!   pass merges it at its next step boundary
//!   ([`Engine::settle_pending_edits`]), and a start-up merges one that a
//!   stopped runner left, before the first pass.

use std::sync::MutexGuard;

use narsor_store::{
    PendingEdits, StepProfileEntry, MAX_PENDING_EDITS_BYTES, PROFILED_BY_CONDUCTOR,
};

use super::*;
use crate::domain::{VariableDefinition, VariableScope};
use crate::engine::actions::profile::{checked_entry, profile_candidates, ProposedSetting};
use crate::engine::step_profile::{effort_rank, tier_rank, EFFORT_SCALE, MODEL_TIERS};
use crate::workflow::validator::rejected_value;

/// The largest value of one variable the owner may set, serialized.
pub const MAX_EDIT_VALUE_BYTES: usize = 64 * 1024;

/// What an edit did.
#[derive(Debug, Clone, PartialEq)]
pub enum EditOutcome<C> {
    /// The edit is in effect.
    Applied {
        /// What changed, with the old and the new values.
        changes: Vec<C>,
    },
    /// The edit waits for the end of the running step.
    Queued {
        /// What will change, with the old and the new values.
        changes: Vec<C>,
    },
    /// Nothing was written.
    Refused {
        /// Why, for the person who asked.
        reason: String,
    },
}

/// A step-profile change: the setting the step starts on, before and after.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepProfileChange {
    /// The step.
    pub step_id: String,
    /// What the step started on before: its stored entry, else its default.
    pub from: Setting,
    /// What the step starts on now, after the clamp.
    pub to: Setting,
    /// What was asked for.
    pub requested: Setting,
    /// Whether a requested value was above the ceiling (or, for a step
    /// without one, above the default) and was lowered to it.
    pub clamped: bool,
}

/// A variable change.
#[derive(Debug, Clone, PartialEq)]
pub struct VariableChange {
    /// The variable, by its declared name.
    pub variable: String,
    /// The value before; `None` when the context had none.
    pub from: Option<Value>,
    /// The value after.
    pub to: Value,
}

/// The per-execution lock of the read, merge and write of the step profile
/// and of the file of queued variable edits.
pub(crate) fn edit_lock(execution_id: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    locks
        .entry(execution_id.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Holds `lock` until dropped, also after a panic elsewhere.
pub(crate) fn held(lock: &Mutex<()>) -> MutexGuard<'_, ()> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why the owner may not set `name` to `value`, if so: the variable must be
/// a global one that some state declares, and the value must fit every such
/// declaration.
fn rejected_edit(definition: &WorkflowDefinition, name: &str, value: &Value) -> Option<String> {
    let declarations: Vec<&VariableDefinition> = definition
        .states
        .values()
        .flat_map(|state| state.variables.iter())
        .filter(|variable| variable.name == name)
        .collect();
    let globals: Vec<&&VariableDefinition> = declarations
        .iter()
        .filter(|variable| !variable.is_local() && variable.scope == VariableScope::Global)
        .collect();
    if globals.is_empty() {
        return Some(if declarations.is_empty() {
            format!("variable '{name}' is not declared by the workflow")
        } else {
            format!("variable '{name}' is local to its step and cannot be set")
        });
    }
    if value.to_string().len() > MAX_EDIT_VALUE_BYTES {
        return Some(format!(
            "variable '{name}': the value is larger than {} KiB",
            MAX_EDIT_VALUE_BYTES / 1024
        ));
    }
    if matches!(value, Value::String(text) if text.contains("{{")) {
        return Some(format!(
            "variable '{name}': a template is not a value; give the value itself"
        ));
    }
    globals
        .into_iter()
        .find_map(|variable| rejected_value(variable, value))
        .map(|reason| format!("variable '{name}': {reason}"))
}

/// Why a request names no usable model or effort, if so.
fn rejected_setting(requested: &Setting) -> Option<String> {
    if requested.model.is_none() && requested.effort.is_none() {
        return Some("name a model, an effort or both".to_string());
    }
    if let Some(model) = requested
        .model
        .as_deref()
        .filter(|model| tier_rank(model).is_none())
    {
        return Some(format!(
            "'{}' is not a model tier; use one of {}",
            shown(model),
            MODEL_TIERS.join(", ")
        ));
    }
    requested
        .effort
        .as_deref()
        .filter(|effort| effort_rank(effort).is_none())
        .map(|effort| {
            format!(
                "'{}' is not an effort; use one of {}",
                shown(effort),
                EFFORT_SCALE.join(", ")
            )
        })
}

/// Untrusted text for a message: short, on one line.
fn shown(text: &str) -> String {
    narsor_protocol::display::without_unsafe_chars(text)
        .chars()
        .take(40)
        .collect()
}

impl Engine {
    /// Sets the model and effort of `step_id` to `requested`, clamped to the
    /// step's ceiling (its default, for a step without one).
    ///
    /// The entry is stored with `profiled_by: conductor`. The attempt that
    /// runs keeps its model; the next attempt of the step reads the entry.
    /// A request that equals the step's default removes the conductor's
    /// entry. The change is an event.
    pub fn set_step_profile(
        &self,
        definition: &WorkflowDefinition,
        execution_id: &str,
        step_id: &str,
        requested: &Setting,
    ) -> Result<EditOutcome<StepProfileChange>, EngineError> {
        let refused = |reason: String| Ok(EditOutcome::Refused { reason });
        let candidates = profile_candidates(definition);
        let Some(candidate) = candidates
            .iter()
            .find(|candidate| candidate.step_id == step_id)
        else {
            return refused(if definition.states.contains_key(step_id) {
                format!(
                    "step '{}' cannot be profiled: only an agent step that does not name both \
                     its own model and effort (without a ceiling) can",
                    shown(step_id)
                )
            } else {
                format!("the workflow has no step '{}'", shown(step_id))
            });
        };
        if let Some(reason) = rejected_setting(requested) {
            return refused(reason);
        }

        let proposed = ProposedSetting {
            step: step_id.to_string(),
            model: requested.model.clone(),
            effort: requested.effort.clone(),
            rationale: "Set by the conductor at the owner's request.".to_string(),
            confident: true,
        };
        let checked = checked_entry(candidate, &proposed, PROFILED_BY_CONDUCTOR, Utc::now());

        let lock = edit_lock(execution_id);
        let _held = held(&lock);
        let stored = self
            .store
            .read_step_profile(execution_id)
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "unreadable step profile; the edit replaces it");
                Default::default()
            });
        let effective = |entry: Option<&StepProfileEntry>| {
            let profiled = entry.map(StepProfileEntry::setting);
            step_profile::resolve(ProfileInput {
                default: &candidate.default,
                ceiling: candidate.ceiling.as_ref(),
                profiled: profiled.as_ref(),
                failures: 0,
                threshold: 0,
            })
            .setting
        };
        let before = stored.lookup(step_id);
        let from = effective(before);
        let to = effective(checked.stored.as_ref());

        let mut entries: Vec<StepProfileEntry> = stored
            .entries
            .iter()
            .filter(|entry| entry.step_id != step_id)
            .cloned()
            .collect();
        entries.extend(checked.stored.clone());
        if before.is_some() || checked.stored.is_some() {
            self.store.write_step_profile(execution_id, &entries)?;
            self.emit(
                execution_id,
                EventData::StepProfileChanged {
                    step_id: step_id.to_string(),
                    from_model: from.model.clone(),
                    from_effort: from.effort.clone(),
                    to_model: to.model.clone(),
                    to_effort: to.effort.clone(),
                    requested_model: requested.model.clone(),
                    requested_effort: requested.effort.clone(),
                    clamped: checked.clamped,
                },
            )?;
        }
        Ok(EditOutcome::Applied {
            changes: vec![StepProfileChange {
                step_id: step_id.to_string(),
                from,
                to,
                requested: requested.clone(),
                clamped: checked.clamped,
            }],
        })
    }

    /// Sets global variables, all or none: `values` are checked together
    /// against the declarations of the workflow, and one refusal writes
    /// nothing.
    ///
    /// With no pass running, the values reach the context at once, in one
    /// save, under a run claim. With a pass running, they are queued in a
    /// file of the internal part, and the pass merges them at its next step
    /// boundary; the running step does not see them.
    pub fn set_variables(
        &self,
        definition: &WorkflowDefinition,
        execution_id: &str,
        values: &Map<String, Value>,
    ) -> Result<EditOutcome<VariableChange>, EngineError> {
        if values.is_empty() {
            return Ok(EditOutcome::Refused {
                reason: "no variable is named".to_string(),
            });
        }
        let problems: Vec<String> = values
            .iter()
            .filter_map(|(name, value)| rejected_edit(definition, name, value))
            .collect();
        if !problems.is_empty() {
            return Ok(EditOutcome::Refused {
                reason: problems.join("; "),
            });
        }

        let lock = edit_lock(execution_id);
        let _held = held(&lock);
        let execution = self.store.load_execution(execution_id)?;
        if execution.status.is_terminal() {
            return Ok(EditOutcome::Refused {
                reason: "the task is finished; its variables cannot change".to_string(),
            });
        }
        let queued = self
            .store
            .read_pending_edits(execution_id)
            .map_err(|error| EngineError::InvalidTransition {
                message: format!("the queued variable edits cannot be read: {error}"),
            })?;
        let changes = |current: &dyn Fn(&str) -> Option<Value>| -> Vec<VariableChange> {
            values
                .iter()
                .map(|(name, value)| VariableChange {
                    variable: name.clone(),
                    from: current(name),
                    to: value.clone(),
                })
                .collect()
        };

        match self.begin_run(execution_id) {
            Err(EngineError::AlreadyRunning { .. }) => {
                let current = |name: &str| {
                    queued
                        .as_ref()
                        .and_then(|edits| edits.variables.get(name).cloned())
                        .or_else(|| execution.context.variables.get(name).cloned())
                };
                let changes = changes(&current);
                let mut waiting = queued.unwrap_or_else(|| PendingEdits::new(Map::new()));
                waiting.variables.extend(values.clone());
                let size = serde_json::to_vec(&waiting).map_or(usize::MAX, |bytes| bytes.len());
                if size as u64 > MAX_PENDING_EDITS_BYTES {
                    return Ok(EditOutcome::Refused {
                        reason: format!(
                            "the queued variable edits would be larger than {} KiB; wait until the running step ends",
                            MAX_PENDING_EDITS_BYTES / 1024
                        ),
                    });
                }
                self.store.write_pending_edits(execution_id, &waiting)?;
                Ok(EditOutcome::Queued { changes })
            }
            Err(other) => Err(other),
            Ok(_claim) => {
                let mut execution = self.store.load_execution(execution_id)?;
                let current = |name: &str| execution.context.variables.get(name).cloned();
                let changes = changes(&current);
                let mut all = queued
                    .map(|edits| self.valid_edits(definition, edits))
                    .unwrap_or_default();
                all.extend(values.clone());
                self.write_variables(&mut execution, all)?;
                self.store.save_execution(&execution)?;
                self.store.remove_pending_edits(execution_id)?;
                Ok(EditOutcome::Applied { changes })
            }
        }
    }

    /// The edits of `queued` that the workflow still accepts. A value that
    /// no longer passes (the definition changed under the task) is dropped
    /// with a warning.
    fn valid_edits(
        &self,
        definition: &WorkflowDefinition,
        queued: PendingEdits,
    ) -> Map<String, Value> {
        queued
            .variables
            .into_iter()
            .filter(
                |(name, value)| match rejected_edit(definition, name, value) {
                    Some(reason) => {
                        tracing::warn!(%reason, "a queued variable edit is dropped");
                        false
                    }
                    None => true,
                },
            )
            .collect()
    }

    /// Writes `values` into the context of `execution`, one event for each
    /// value that differs. The caller saves.
    fn write_variables(
        &self,
        execution: &mut WorkflowExecution,
        values: Map<String, Value>,
    ) -> Result<(), EngineError> {
        for (name, value) in values {
            let from = execution.context.variables.get(&name).cloned();
            if from.as_ref() == Some(&value) {
                continue;
            }
            self.emit(
                &execution.id,
                EventData::VariableChangedByConductor {
                    variable: name.clone(),
                    from,
                    to: value.clone(),
                },
            )?;
            execution.context.variables.insert(name, value);
        }
        Ok(())
    }

    /// Merges the variable edits queued while a pass ran into `execution`:
    /// one event for each value, then one save, then the file is removed.
    /// Called by the pass that holds the claim, at a step boundary and
    /// before its first state, so that the next state reads the new
    /// context. A file that cannot be read stays, with a warning.
    pub(crate) fn settle_pending_edits(
        &self,
        definition: &WorkflowDefinition,
        execution: &mut WorkflowExecution,
    ) -> Result<(), EngineError> {
        let lock = edit_lock(&execution.id);
        let _held = held(&lock);
        let queued = match self.store.read_pending_edits(&execution.id) {
            Ok(Some(queued)) => queued,
            Ok(None) => return Ok(()),
            Err(error) => {
                tracing::warn!(%error, "the queued variable edits cannot be read; they stay");
                return Ok(());
            }
        };
        let values = self.valid_edits(definition, queued);
        self.write_variables(execution, values)?;
        self.store.save_execution(execution)?;
        self.store.remove_pending_edits(&execution.id)?;
        Ok(())
    }
}
