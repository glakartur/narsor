//! The runner's in-memory state, as a file and as a value (R7, R11, R17).
//!
//! [`RunnerState`] is one projection of what the [`Session`] knows: whether
//! a pass drives the execution, whether a pause waits for its next step
//! boundary, the harness and the model of the attempt now running, the
//! usage-limit wait and why the runner cannot work. The snapshot builder
//! reads the fields it shares with it from here, so the snapshot and the
//! file never say different things.
//!
//! The file sits in the readable execution directory
//! ([`narsor_store::RUNNER_STATE_FILE`]). It holds the latest value only:
//! the [`Session`] drive loop is its one writer, and it writes only when
//! the content differs from what it wrote last (see
//! `latest-value-reports-coalesce-per-key`).

use serde::{Deserialize, Serialize};

use super::snapshot::reported_usage_wait;
use super::Session;
use crate::persistence::write_json_atomic;
use narsor_protocol::controller::{
    HarnessUnavailable, RunnerDirective, RunnerProblem, UsageLimitWait,
};

/// The version of the file's layout. A reader accepts unknown fields, so
/// only a change of meaning needs a new number.
pub(crate) const RUNNER_STATE_VERSION: u32 = 1;

/// The model and effort an attempt's harness session was asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AttemptModel {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// What the runner knows about itself right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RunnerState {
    pub version: u32,
    /// The runner has not finished deciding how to continue.
    #[serde(default)]
    pub starting: bool,
    /// Why the runner cannot work, when it cannot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<RunnerProblem>,
    /// A pass (the runner's own or the conductor's) drives the execution.
    #[serde(default)]
    pub pass_active: bool,
    /// A pause waits for the pass to reach its next step boundary.
    #[serde(default)]
    pub pause_requested: bool,
    /// What the control plane last told the runner to do.
    pub directive: RunnerDirective,
    /// The harness agent actions without their own start on.
    #[serde(default)]
    pub harness: String,
    /// The default harness the task cannot switch to, while it cannot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_unavailable: Option<HarnessUnavailable>,
    /// The attempt's harness session, from its start to the end of the
    /// attempt; `None` while no agent runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<AttemptModel>,
    /// The step parked on the harness's usage limit, while it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_wait: Option<UsageLimitWait>,
}

impl Default for RunnerState {
    fn default() -> Self {
        Self {
            version: RUNNER_STATE_VERSION,
            starting: false,
            problem: None,
            pass_active: false,
            pause_requested: false,
            directive: RunnerDirective::Continue,
            harness: String::new(),
            harness_unavailable: None,
            attempt: None,
            usage_wait: None,
        }
    }
}

impl Session {
    /// The state as the session holds it now.
    pub(super) fn runner_state(&self, problem: Option<RunnerProblem>) -> RunnerState {
        let loaded = self.execution_id.as_deref().and_then(|id| {
            self.engine
                .store()
                .load_execution(id)
                .inspect_err(|error| {
                    tracing::warn!(%error, "the execution cannot be read for the runner state");
                })
                .ok()
        });
        self.runner_state_of(problem, loaded.as_ref())
    }

    /// [`Self::runner_state`] for a caller that has read the execution
    /// already.
    pub(super) fn runner_state_of(
        &self,
        problem: Option<RunnerProblem>,
        loaded: Option<&crate::domain::WorkflowExecution>,
    ) -> RunnerState {
        let execution = self.execution_id.as_deref();
        let usage_wait = loaded.and_then(reported_usage_wait);
        RunnerState {
            version: RUNNER_STATE_VERSION,
            starting: self.starting,
            problem,
            pass_active: self.pass_active(),
            pause_requested: execution.is_some_and(|id| self.engine.pause_requested(id)),
            directive: self.directive,
            harness: self.harness.get(),
            harness_unavailable: self.harness_unavailable.clone(),
            attempt: self.attempt.clone(),
            usage_wait,
        }
    }

    /// Writes `state` to the execution directory unless the file already
    /// says it. Called by the drive loop and the start-up only: the one
    /// writer. A failed write is logged; the file is a view, and the work
    /// does not wait for it.
    pub(super) fn write_runner_state(&mut self, state: &RunnerState) {
        let Some(execution_id) = self.execution_id.as_deref() else {
            return;
        };
        if self.state_written.as_ref() == Some(state) {
            return;
        }
        let path = self.engine.store().paths().runner_state_file(execution_id);
        match write_json_atomic(&path, state) {
            Ok(()) => self.state_written = Some(state.clone()),
            Err(error) => {
                tracing::warn!(%error, "the runner state file cannot be written");
            }
        }
    }

    /// Refreshes the file from the session and returns the state.
    pub(super) fn sync_runner_state(&mut self, problem: Option<RunnerProblem>) -> RunnerState {
        let state = self.runner_state(problem);
        self.write_runner_state(&state);
        state
    }

    /// Follows one engine event: the model of an attempt's harness session
    /// from its start, until the session or the attempt ends.
    pub(super) fn follow_attempt(&mut self, data: &crate::domain::EventData) {
        use crate::domain::EventData;
        match data {
            EventData::AgentSessionStarted { model, effort, .. } => {
                self.attempt = Some(AttemptModel {
                    model: model.clone(),
                    effort: effort.clone(),
                });
            }
            EventData::AgentSessionCompleted { .. }
            | EventData::AgentSessionFailed { .. }
            | EventData::ActionCompleted { .. }
            | EventData::ActionFailed { .. }
            | EventData::ActionOutputRejected { .. }
            | EventData::ActionWaitingForUsageLimit { .. } => self.attempt = None,
            _ => {}
        }
    }
}
