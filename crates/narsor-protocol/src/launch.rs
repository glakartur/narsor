//! Top-level shape of a task launch spec.
//!
//! The engine owns the typed launch spec; the controller must check the same
//! top-level fields without importing the engine's domain model. This module
//! is the one definition of that list, so a field cannot be added on one side
//! only. The nested parts stay opaque [`Value`]s here.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Current schema version of a launch spec.
///
/// Version 2 replaced version 1's opaque `workspace` with a typed workspace,
/// added the pinned environment and the resource profile, and moved the
/// digest from FNV-1a to SHA-256.
/// Version 3 added the `definition` snapshot, so a runner never has to find
/// the workflow again in a catalogue that may have changed (or that it cannot
/// even see) since the task was created.
/// Version 4 replaced the single `workspace` source with a list of named
/// repositories, each with its branch, for workflows of several repositories.
/// Version 5 is a version 4 spec whose definition snapshot is in the current
/// workflow form (`schema: v2`, unified state shape). It is the only version
/// this build writes and the only version it runs.
pub const TASK_LAUNCH_SPEC_VERSION: u32 = 5;

/// The version of a spec stored before [`TASK_LAUNCH_SPEC_VERSION`]: its
/// definition snapshot is in the legacy state shape, or it has none.
///
/// This build still reads it, so the store, the task list, the archive, the
/// history and reader workloads work for such a task. It never writes it and
/// never runs it: see [`unrunnable_launch_spec_version`].
pub const STORED_ONLY_LAUNCH_SPEC_VERSION: u32 = 4;

/// Why this build cannot read a spec of `version`, or `None` when it can.
///
/// Reading is wider than running: a spec this function accepts can still be
/// refused by [`unrunnable_launch_spec_version`].
pub fn unsupported_launch_spec_version(version: u64) -> Option<String> {
    let readable = u64::from(STORED_ONLY_LAUNCH_SPEC_VERSION)..=u64::from(TASK_LAUNCH_SPEC_VERSION);
    if readable.contains(&version) {
        return None;
    }
    let reads =
        format!("this build reads {STORED_ONLY_LAUNCH_SPEC_VERSION} to {TASK_LAUNCH_SPEC_VERSION}");
    Some(if version > u64::from(TASK_LAUNCH_SPEC_VERSION) {
        format!(
            "task launch spec version {version} was written by a newer Narsor build ({reads}); \
             update this runner and controller to the server's build"
        )
    } else {
        format!(
            "task launch spec version {version} is not supported ({reads}); an older spec \
             predates pinned environments, the workflow definition snapshot or the repository \
             list and cannot be upgraded faithfully — archive the task and create it again"
        )
    })
}

/// Why this build cannot run (launch or resume) a spec of `version`, or
/// `None` when it can.
///
/// Call it only on run paths. Paths that only read a stored task (the store,
/// the archive, the history, reader workloads) use
/// [`unsupported_launch_spec_version`], which also accepts
/// [`STORED_ONLY_LAUNCH_SPEC_VERSION`].
pub fn unrunnable_launch_spec_version(version: u64) -> Option<String> {
    if let Some(problem) = unsupported_launch_spec_version(version) {
        return Some(problem);
    }
    if version == u64::from(TASK_LAUNCH_SPEC_VERSION) {
        return None;
    }
    Some(format!(
        "task launch spec version {version} was written for a workflow form this build \
         does not run (this build runs version {TASK_LAUNCH_SPEC_VERSION}); its history \
         still reads, but the task cannot start or resume — archive the task and create it again"
    ))
}

/// Who assembles the environment of a task (Phase B of the one-backend
/// change).
///
/// A spec sealed before Phase B has no `environment_source` key: the server
/// assembled its environment and the digest covers it ([`Self::Server`]). A
/// new spec says `"environment_source": "controller"`: the controller
/// assembles the environment at the first start, and the digest covers the
/// task definition only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentSource {
    /// The server assembled the environment when it created the task. Never
    /// written: it is what an absent key means.
    // R25: old-spec compatibility — remove when every task created before
    // Phase B is archived or refreshed; see
    // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
    #[default]
    Server,
    /// The controller assembles the environment and reports it.
    Controller,
}

impl EnvironmentSource {
    /// Whether this is [`Self::Server`], the value left out of the stored
    /// form.
    pub fn is_server(&self) -> bool {
        matches!(self, Self::Server)
    }
}

/// Every top-level field of a current-version launch spec.
///
/// Fields are public so that a reader can unpack the envelope with an
/// exhaustive pattern: adding a field here then stops that reader compiling.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchSpecEnvelope {
    /// Schema version of the record.
    pub version: u32,
    /// Workflow the task runs.
    pub workflow_id: String,
    /// Version of that workflow.
    pub workflow_version: u32,
    /// Workflow inputs.
    pub inputs: Value,
    /// What the task clones into its empty storage.
    pub workspace: Value,
    /// Who assembles the environment; absent means the server.
    #[serde(default)]
    pub environment_source: EnvironmentSource,
    /// The pinned runner environment. Always present in a spec the server
    /// assembled; absent in a controller spec until the controller reports it.
    #[serde(default)]
    pub environment: Option<Value>,
    /// CPU and memory of the task workload. Always present in a spec the
    /// server assembled; in a controller spec only the owner's request.
    #[serde(default)]
    pub resources: Option<Value>,
    /// Snapshot of the workflow definition; absent for bookkeeping-only specs.
    #[serde(default)]
    pub definition: Option<Value>,
    /// Ticket the operator typed; absent in specs sealed before the field.
    #[serde(default)]
    pub ticket: Option<String>,
    /// Title the operator typed; absent in specs sealed before the field.
    #[serde(default)]
    pub title: Option<String>,
    /// The profile the controller resolves (controller specs only).
    #[serde(default)]
    pub profile: Option<Value>,
    /// The owner's explicit harness request (controller specs only).
    #[serde(default)]
    pub harness: Option<String>,
    /// The server's default harness at creation (controller specs only).
    #[serde(default)]
    pub default_harness: Option<String>,
    /// Historic, read from stored specs, never written: the base image an
    /// older server resolved from the workflow or the repository (controller
    /// specs only). Kept so a stored spec's digest still verifies; a
    /// controller ignores it.
    #[serde(default)]
    pub base_image: Option<Value>,
    /// `sha256:` digest of every other field; of a controller spec, of every
    /// other field but `environment` (the definition digest).
    pub digest: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> Value {
        json!({
            "version": 4,
            "workflow_id": "wf",
            "workflow_version": 1,
            "inputs": {},
            "workspace": {},
            "environment": {},
            "resources": {},
            "digest": "sha256:abc",
        })
    }

    #[test]
    fn a_stored_only_version_reads_but_does_not_run() {
        assert_eq!(unsupported_launch_spec_version(4), None);
        assert_eq!(unsupported_launch_spec_version(5), None);
        assert_eq!(unrunnable_launch_spec_version(5), None);

        let message = unrunnable_launch_spec_version(4).expect("refused");
        assert!(
            message.contains("archive the task and create it again"),
            "{message}"
        );
    }

    #[test]
    fn a_newer_version_asks_for_an_update() {
        let message = unsupported_launch_spec_version(6).expect("refused");
        assert!(message.contains("newer Narsor build"), "{message}");
        assert!(message.contains("update"), "{message}");
    }

    #[test]
    fn an_older_version_asks_to_create_the_task_again() {
        let message = unsupported_launch_spec_version(3).expect("refused");
        assert!(message.contains("create it again"), "{message}");
    }

    #[test]
    fn full_envelope_parses_with_ticket_and_title() {
        let mut value = base();
        value["definition"] = json!({"id": "wf"});
        value["ticket"] = json!("NAR-001");
        value["title"] = json!("Poprawa formularza");

        let envelope: LaunchSpecEnvelope = serde_json::from_value(value).unwrap();

        assert_eq!(envelope.version, STORED_ONLY_LAUNCH_SPEC_VERSION);
        assert_eq!(envelope.ticket.as_deref(), Some("NAR-001"));
        assert_eq!(envelope.title.as_deref(), Some("Poprawa formularza"));
        assert_eq!(envelope.definition, Some(json!({"id": "wf"})));
    }

    #[test]
    fn envelope_without_optional_fields_parses() {
        let envelope: LaunchSpecEnvelope = serde_json::from_value(base()).unwrap();

        assert_eq!(envelope.ticket, None);
        assert_eq!(envelope.title, None);
        assert_eq!(envelope.definition, None);
    }

    #[test]
    fn unknown_top_level_field_is_rejected_by_name() {
        let mut value = base();
        value["surprise"] = json!(1);

        let error = serde_json::from_value::<LaunchSpecEnvelope>(value).unwrap_err();

        assert!(error.to_string().contains("surprise"), "{error}");
    }

    #[test]
    fn missing_digest_is_rejected() {
        let mut value = base();
        value.as_object_mut().unwrap().remove("digest");

        let error = serde_json::from_value::<LaunchSpecEnvelope>(value).unwrap_err();

        assert!(error.to_string().contains("digest"), "{error}");
    }
}
