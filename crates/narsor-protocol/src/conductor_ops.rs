//! The operations the conductor calls on its task, as the runner and the
//! MCP helper exchange them.
//!
//! The helper (`narsor-runner conductor-tools`) takes no decision: it
//! forwards each tool call of the conductor as one [`OperationRequest`],
//! and the runner answers with one [`OperationReply`]. The runner checks
//! every request against the state of the task. Transport: one JSON object
//! per line on the runner's Unix socket, one request and one reply per
//! connection.
//!
//! The set of operations is closed ([`OperationName`]): there is no
//! operation that moves the task, answers a gate or changes it in any other
//! way than the ones listed here.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Environment variable of the MCP helper: the path of the runner's
/// operation socket. The MCP configuration of a chat turn sets it.
pub const CONDUCTOR_SOCKET_ENV: &str = "NARSOR_CONDUCTOR_SOCKET";

/// Environment variable of the MCP helper: the token of the chat turn. The
/// MCP configuration sets it for the helper only, never for the conductor.
pub const CONDUCTOR_TOKEN_ENV: &str = "NARSOR_CONDUCTOR_TOKEN";

/// The subcommand of `narsor-runner` that runs the MCP helper.
pub const CONDUCTOR_TOOLS_SUBCOMMAND: &str = "conductor-tools";

/// The operations the conductor may call, and no others (R19).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationName {
    /// The live state of the task.
    TaskStatus,
    /// The model and effort a step starts on.
    SetStepProfile,
    /// Global variables of the task.
    SetVariables,
    /// A clone of a workspace repository for the conductor.
    RepoClone,
    /// A push of a new branch to the workspace's remote.
    RepoPushBranch,
    /// A merge request (or pull request) for a pushed branch.
    RepoOpenMergeRequest,
}

impl OperationName {
    /// Every operation, in the order the helper lists them.
    pub const ALL: [OperationName; 6] = [
        Self::TaskStatus,
        Self::SetStepProfile,
        Self::SetVariables,
        Self::RepoClone,
        Self::RepoPushBranch,
        Self::RepoOpenMergeRequest,
    ];

    /// The name on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TaskStatus => "task_status",
            Self::SetStepProfile => "set_step_profile",
            Self::SetVariables => "set_variables",
            Self::RepoClone => "repo_clone",
            Self::RepoPushBranch => "repo_push_branch",
            Self::RepoOpenMergeRequest => "repo_open_merge_request",
        }
    }

    /// Whether the operation works on a workspace repository.
    pub fn is_repository(self) -> bool {
        matches!(
            self,
            Self::RepoClone | Self::RepoPushBranch | Self::RepoOpenMergeRequest
        )
    }

    /// The operation named `name`; `None` for any other name.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|known| known.as_str() == name)
    }
}

/// One call of the conductor, as the helper passes it on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationRequest {
    /// The token of the chat turn that makes the call.
    pub token: String,
    /// The operation's name; the runner refuses a name it does not know.
    pub operation: String,
    /// The arguments of the call.
    #[serde(default)]
    pub arguments: Value,
}

/// The arguments of `set_step_profile`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetStepProfileArguments {
    /// The step to profile.
    pub step_id: String,
    /// The model tier, if it changes.
    #[serde(default)]
    pub model: Option<String>,
    /// The effort, if it changes.
    #[serde(default)]
    pub effort: Option<String>,
}

/// The arguments of `set_variables`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetVariablesArguments {
    /// The global variables to set, by their declared names.
    pub values: Map<String, Value>,
}

/// The arguments of `repo_clone`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepoCloneArguments {
    /// The name of the workspace repository.
    pub repository: String,
    /// The branch to base the clone on; the remote's default branch if
    /// absent.
    #[serde(default)]
    pub base_branch: Option<String>,
    /// The name of the clone directory, if the default (the repository's
    /// name) is taken.
    #[serde(default)]
    pub name: Option<String>,
}

/// The arguments of `repo_push_branch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepoPushBranchArguments {
    /// The name of the clone, as `repo_clone` reported it.
    pub repository: String,
    /// The name of the new branch.
    pub branch: String,
}

/// The arguments of `repo_open_merge_request`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepoOpenMergeRequestArguments {
    /// The name of the clone.
    pub repository: String,
    /// The pushed branch.
    pub branch: String,
    /// The title.
    pub title: String,
    /// The text.
    #[serde(default)]
    pub description: Option<String>,
}

/// What became of an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus {
    /// The operation is done, or the change is in effect.
    Applied,
    /// The change waits until the running step ends.
    Queued,
    /// Nothing was done; the message says why.
    Refused,
}

/// The runner's answer to one [`OperationRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationReply {
    /// What became of the operation.
    pub status: OperationStatus,
    /// A sentence for the conductor: what happened, or why not.
    pub message: String,
    /// The result, for an operation that returns one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl OperationReply {
    /// A refusal.
    pub fn refused(message: impl Into<String>) -> Self {
        Self {
            status: OperationStatus::Refused,
            message: message.into(),
            data: None,
        }
    }

    /// A completed operation with its result.
    pub fn applied(message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            status: OperationStatus::Applied,
            message: message.into(),
            data,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_six_operations_parse() {
        for operation in OperationName::ALL {
            assert_eq!(OperationName::parse(operation.as_str()), Some(operation));
        }
        for other in [
            "transition",
            "move_to_state",
            "answer_gate",
            "TASK_STATUS",
            "",
        ] {
            assert_eq!(OperationName::parse(other), None, "{other}");
        }
    }
}
