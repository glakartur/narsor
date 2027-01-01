//! The owner's settings of the task egress allowlist:
//! `GET` and `PUT /control/v1/task-egress`, and the blocked attempts:
//! `GET /control/v1/task-egress/attempts`; and the effective allowlist
//! that the controller reads: `GET /controller/v1/task-egress`.
//!
//! The entry rules (normalisation, validation, matching) live in
//! `narsor_model::domain::task_egress`, whose `EgressEntry` reads and writes
//! the same [`EgressEntryForm`]. This crate only carries the wire shape, so
//! that a client without the model can read and send entries.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::ImageCapability;
use crate::identifier::TaskId;

/// The wire form of one allowlist entry: an object with `host` or `cidr`,
/// and optional `ports`. `{host: "api.example.com"}`,
/// `{host: "git.internal.example", ports: [22]}`,
/// `{cidr: "10.2.0.0/16", ports: [5432]}`.
///
/// A form is not checked here: the server checks each entry that it
/// receives and refuses an invalid one by name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EgressEntryForm {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cidr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ports: Option<Vec<u32>>,
}

/// Which tasks the filter applies to, from the last heartbeat of the
/// instance's controller. The filter exists only for Kubernetes task Pods.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EgressAppliesTo {
    /// The controller runs tasks on Kubernetes: the filter applies.
    Kubernetes,
    /// The controller runs tasks locally (processes or Docker): the filter
    /// does not apply.
    Local,
    /// No controller reported how it runs tasks yet.
    Unknown,
}

impl EgressAppliesTo {
    /// What the image capability of a controller's last heartbeat tells:
    /// `registry` is Kubernetes, `none` and `docker` are local, no report
    /// (or a kind from a newer controller) is unknown.
    pub fn of(capability: Option<&ImageCapability>) -> Self {
        match capability {
            Some(ImageCapability::Registry { .. }) => Self::Kubernetes,
            Some(ImageCapability::None | ImageCapability::Docker { .. }) => Self::Local,
            Some(ImageCapability::Unrecognized) | None => Self::Unknown,
        }
    }
}

/// One entry that a catalog set of the active catalogue version brings.
/// Read-only for the owner: it changes only with a catalogue approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetEgressEntry {
    /// The prefix of the set.
    pub set: String,
    pub entry: EgressEntryForm,
}

/// The task egress settings of the instance, as the owner sees them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEgressView {
    /// The owner's choice. A new instance, and one that never stored a
    /// choice, has the filter on.
    pub enabled: bool,
    /// The platform administrator made the filter required: the owner
    /// cannot turn it off.
    pub required: bool,
    /// Whether task Pods created now get the filter: `required || enabled`.
    pub effective_enabled: bool,
    pub applies_to: EgressAppliesTo,
    /// The owner's own entries, stored on the server.
    pub own_entries: Vec<EgressEntryForm>,
    /// The entries of the sets of the active catalogue version, by set
    /// prefix and then in file order.
    pub set_entries: Vec<SetEgressEntry>,
    /// The revision of the owner's settings; a change must name it.
    pub revision: u64,
}

/// `GET /controller/v1/task-egress`: the effective allowlist that the
/// instance's task Pods get, for the controller to write where their
/// filters read it. The owner's entries and the entries of the sets of the
/// active catalogue version, without repeats and without the set prefix.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControllerTaskEgress {
    pub entries: Vec<EgressEntryForm>,
    /// Changes exactly when `entries` change; the heartbeat names the
    /// current one.
    pub revision: String,
}

/// `PUT /control/v1/task-egress`: replaces the owner's settings. Set
/// entries are not part of it. `revision` is the one of the view that the
/// change is based on; a stale one is refused with `revision_conflict`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetTaskEgressRequest {
    pub enabled: bool,
    pub own_entries: Vec<EgressEntryForm>,
    pub revision: u64,
}

/// The `code` of the `409` for a change based on a stale revision.
pub const TASK_EGRESS_REVISION_CONFLICT: &str = "revision_conflict";
/// The `code` of the `409` for turning off a filter that is required.
pub const TASK_EGRESS_REQUIRED: &str = "task_egress_required";
/// The `code` of the `400` for an entry that breaks the rules.
pub const INVALID_EGRESS_ENTRY: &str = "invalid_egress_entry";

/// The check of the filter that blocked an attempt: the name lookup, the
/// TLS server name, the HTTP `Host` header or the address of other TCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EgressAttemptKind {
    Dns,
    Tls,
    Http,
    Tcp,
}

/// Blocked attempts of one task to one target, port and kind, merged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressAttemptView {
    /// The task whose filter reported the attempts.
    pub task: TaskId,
    /// The host name or the IPv4 address. A name that broke the rules of
    /// the filter starts with `~` and has each other character replaced
    /// by `-`.
    pub target: String,
    pub port: u16,
    pub kind: EgressAttemptKind,
    /// How many attempts the record merges.
    pub count: u32,
    pub first_at: DateTime<Utc>,
    pub last_at: DateTime<Utc>,
}

/// `GET /control/v1/task-egress/attempts[?task=<id>]`: the blocked attempts
/// that the server keeps, of the instance or of one task, the latest
/// attempt first. The server keeps a record for 7 days after its last
/// attempt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressAttemptsView {
    pub records: Vec<EgressAttemptView>,
}

/// The `code` of the `400` for a blocked-attempt report that breaks the
/// rules. The message never repeats the report's text.
pub const INVALID_EGRESS_ATTEMPT_REPORT: &str = "invalid_egress_attempt_report";
