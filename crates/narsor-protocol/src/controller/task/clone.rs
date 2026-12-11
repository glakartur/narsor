//! The draft of a new task cloned from an existing one.

use serde::{Deserialize, Serialize};

use super::LaunchRequest;

/// `GET /control/v1/tasks/{task_id}/clone-draft`: what a new task made from
/// an existing one starts with, read against the current catalogue. A client
/// fills its new-task form with `launch` and creates the task with the
/// ordinary create request; nothing is created by reading a draft.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CloneDraft {
    /// The task the draft was made from.
    pub source_task_id: String,
    /// The version of the workflow the source task ran; `launch` names the
    /// catalogue's current one, which can differ.
    #[serde(default)]
    pub source_workflow_version: Option<u32>,
    /// The launch of the new task: the current workflow version, the inputs
    /// it still declares and the workspaces the owner chooses.
    pub launch: LaunchRequest,
    /// What the draft left out or could not map, in words for the owner.
    #[serde(default)]
    pub notices: Vec<String>,
}
