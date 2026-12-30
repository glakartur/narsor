//! Owner commands on a task's desired runner state.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::controller::{RunnerState, TaskSummary};

/// Actor recorded for a runner state command receipt.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CommandActor {
    #[default]
    Owner,
    Policy,
}

/// Opaque owner reference stored in task command records.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(transparent)]
pub struct OwnerRef(pub String);

impl OwnerRef {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

/// Receipt for an accepted owner command.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommandReceipt {
    pub idempotency_key: String,
    pub command: OwnerCommand,
    pub expected_generation: Option<u64>,
    pub accepted_at: DateTime<Utc>,
    pub generation_after: u64,
    #[serde(alias = "lifecycle_after")]
    pub runner_state_after: RunnerState,
    pub revision: u64,
    #[serde(default)]
    pub actor: CommandActor,
}

/// Response of an owner command.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OwnerCommandResponse {
    pub receipt: CommandReceipt,
    pub replayed: bool,
    pub task: TaskSummary,
    /// The command was a resume that found the backend full: the task waits
    /// in the queue (at its front) for a slot instead of starting now.
    /// Derived from the receipt, so a replay says the same. Absent from an
    /// older control plane, which refused such a resume instead.
    #[serde(default)]
    pub queued_for_slot: bool,
}

/// Where an owner asks the control plane to place a queued task.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "to", content = "task_id")]
pub enum MoveTaskTarget {
    /// Directly before the named task.
    Before(String),
    /// Directly after the named task.
    After(String),
    /// First of the backend's tasks.
    Top,
    /// Last of the backend's tasks.
    Bottom,
}

/// `POST /control/v1/tasks/:task_id/move`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MoveTaskRequest {
    /// Where the queued task goes. Repeating a move that already holds is
    /// a no-op, which makes a retry safe without a key.
    pub target: MoveTaskTarget,
    /// Refuse unless the task is still at this desired generation.
    #[serde(default)]
    pub expected_generation: Option<u64>,
}

/// `POST /control/v1/tasks/:task_id/refresh-environment`.
///
/// The body names no requester: the server records the owner it
/// authenticated, and ignores any other field a client sends.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RefreshEnvironmentRequest {
    /// Refuse unless the task is still at this desired generation.
    #[serde(default)]
    pub expected_generation: Option<u64>,
}

/// Response of an environment refresh: what happened, and the task after it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RefreshEnvironmentResponse {
    pub outcome: EnvironmentRefreshResult,
    pub task: TaskSummary,
}

/// What an environment refresh did to the task.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum EnvironmentRefreshResult {
    /// The refresh is recorded: the controller assembles the task's
    /// environment again at its next start, and the task's events then say
    /// whether it changed ([`super::TaskEventKind::EnvironmentRefreshed`],
    /// [`super::TaskEventKind::EnvironmentUnchanged`]).
    Requested {
        /// The task's desired generation after the request.
        generation: u64,
    },
    /// An outcome a newer control plane sent that this client does not know.
    #[serde(other)]
    Unrecognized,
}

/// An owner's requested change to a task's desired runner state.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum OwnerCommand {
    /// Retry an interrupted or unknown task.
    Start,
    /// Bring a running task to a safe point and release its compute.
    Pause,
    /// Free the slot of a running task that only waits for the owner: the
    /// pause of [`OwnerCommand::Pause`], sent before the wait policy would.
    /// Refused unless the task waits in a state that frees its slot.
    ReleaseSlot,
    /// Continue a paused, interrupted or unknown task on the same storage.
    Resume,
    /// Delete workload and storage; archive wins over every other state.
    Archive,
}

/// `POST /control/v1/tasks/:task_id/commands`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwnerCommandRequest {
    /// The command.
    pub command: OwnerCommand,
    /// Client-chosen key; a retry reuses it.
    pub idempotency_key: String,
    /// Refuse unless the task is still at this generation.
    #[serde(default)]
    pub expected_generation: Option<u64>,
    /// Archive by force (`narsor-cli task archive --force`): skip the
    /// owner's offer check and the gate's `out` scripts. Valid only with
    /// `archive`. Absent when false, so an older server ignores it and
    /// refuses the archive as it does without it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An unforced request keeps the old shape, so an older server reads it,
    /// and a request of an older client reads as unforced.
    #[test]
    fn an_archive_request_without_force_is_the_old_shape() {
        let request = OwnerCommandRequest {
            command: OwnerCommand::Archive,
            idempotency_key: "k".into(),
            expected_generation: None,
            force: false,
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({"command": "archive", "idempotency_key": "k", "expected_generation": null})
        );
        let old: OwnerCommandRequest =
            serde_json::from_str(r#"{"command":"archive","idempotency_key":"k"}"#).unwrap();
        assert_eq!(old, request);
        let forced = OwnerCommandRequest {
            force: true,
            ..request
        };
        assert_eq!(serde_json::to_value(&forced).unwrap()["force"], true);
    }
}
