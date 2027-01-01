//! Controller enrollment, key rotation, heartbeat and runner credential DTOs.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::controller::{
    CatalogueFile, CatalogueVersionId, ImageCapability, InstanceId, LeaseView, PublishedTaskImage,
    RuntimeKind, TaskImageRecord, TaskImageReference, TaskImageSecret,
};
use crate::identifier::TaskId;

/// A controller's protocol-visible identity after enrollment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnrollResponse {
    pub controller_id: String,
    pub protocol_version: u32,
}

/// Proof-of-possession body for controller enrollment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnrollRequest {
    pub enrollment_code: String,
    #[serde(default)]
    pub public_key: String,
    #[serde(default)]
    pub proof: String,
}

/// Request to replace a controller's public key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RotateKeyRequest {
    pub public_key: String,
    pub proof: String,
}

/// Controller identity after key rotation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RotateKeyResponse {
    pub controller_id: String,
    pub rotated_at: DateTime<Utc>,
}

/// `POST /controller/v1/heartbeat` body. Every field is optional and unknown
/// fields are ignored, so controllers of any version can send it; a
/// controller older than a field sends an empty object.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatRequest {
    /// What task image the controller can run. The server keeps the last
    /// report of each controller: it is the publication target of
    /// `GET /control/v1/task-image` and decides whether new tasks wait for a
    /// published image. `None` from a controller that does not report it;
    /// such a controller never makes a task wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_capability: Option<ImageCapability>,
    /// Whether the controller's Docker daemon answers (the local Docker
    /// mode only). While it does not, `image_capability` still names the
    /// last known daemon id, and the server holds new admissions (see
    /// [`crate::controller::docker_does_not_answer`]). `None` from a
    /// controller that runs no Docker or does not report it; such a
    /// controller never makes a task wait for Docker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker_answers: Option<bool>,
    /// Set by a controller that can run the automation worker from the
    /// published task image. `None` from a controller that cannot, or is
    /// older than the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_worker: Option<AutomationWorkerReport>,
    /// The same report for the automation worker of each catalog set that
    /// brings its own automation runtime, by set prefix.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set_automation_workers: BTreeMap<String, AutomationWorkerReport>,
}

/// What a controller that can run the automation worker says of it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutomationWorkerReport {
    /// Why the worker does not run although it is wanted; `None` when
    /// nothing is wrong. The server shows it on the queues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// The automation worker the server wants a controller to run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WantedAutomationWorker {
    /// The published image of the automations it runs from.
    pub image: TaskImageReference,
    /// What the worker hands to every script: the components of the
    /// published runtime that have a secret. Empty from an older server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<AutomationWorkerComponent>,
    /// What the components bring to the start of the worker, in the order
    /// their `start` scripts run. Of the same version as the image.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub start: Vec<ComponentStartManifest>,
    /// The secrets the automations of this runtime declare themselves, by
    /// name. With the secrets of `components` they are the only secrets the
    /// worker may see. `None` from an older server: the worker sees every
    /// secret of the automations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_secrets: Option<Vec<String>>,
    /// The approved catalogue version all of this is from; `None` before the
    /// first approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<CatalogueVersionId>,
}

/// The secrets of one component of the automations' runtime.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AutomationWorkerComponent {
    /// The component name.
    pub name: String,
    /// The secrets every script gets, by name and delivery; never a value.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<TaskImageSecret>,
}

impl AutomationWorkerComponent {
    /// The components of `record` that have something to hand over.
    pub fn of_record(record: &TaskImageRecord) -> Vec<Self> {
        record
            .components
            .iter()
            .filter(|component| !component.secrets.is_empty())
            .map(|component| Self {
                name: component.name.clone(),
                secrets: component.secrets.clone(),
            })
            .collect()
    }
}

/// What one component brings to the start of a container, by hashes: its
/// files and its `start` script.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentStartManifest {
    /// The component name.
    pub component: String,
    /// The SHA-256 of the text of the `start` script, 64 lower-case hex
    /// digits; `None` without a script.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// The files of its `files/` folder, by the path below it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, CatalogueFile>,
}

/// The refusal of a component file or `start` script that no kept catalogue
/// version has any more: the controller asks for a new [`ActiveRuntime`].
pub const COMPONENT_FILE_GONE_CODE: &str = "component_file_gone";

/// `GET /controller/v1/runtime`: which profile and which task the answer
/// is for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveRuntimeQuery {
    /// The id of the profile; `None` for an answer without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The task whose runner runtime the answer must have: the image and
    /// the runner's start manifests are of the runtime chosen for it.
    /// `None` (also from an older controller): the owner's runner runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskId>,
}

/// `GET /controller/v1/runtime`: what a controller starts tasks from, all of
/// it from one catalogue version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveRuntime {
    /// The approved version; `None` before the first approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<CatalogueVersionId>,
    /// The text of the file of the profile that was asked for; `None` when
    /// the catalogue does not define it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The published image of the runner runtime of the task that was
    /// asked for, else the owner's; `None` when that runtime has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<PublishedTaskImage>,
    /// The catalog set whose runner runtime `image` and the runner's
    /// `start` are of; `None` for the owner's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// What the components of each runtime bring to the start of a
    /// container, in the order their `start` scripts run. Each file and
    /// script is read by its hash from
    /// `GET /controller/v1/component-files/{sha256}`. Empty before the first
    /// approval.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub start: BTreeMap<RuntimeKind, Vec<ComponentStartManifest>>,
    /// The same for the runtimes of each catalog set that brings its own, by
    /// set prefix. Only in an answer without a task: a controller keeps the
    /// copies of every runtime's components.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set_start: BTreeMap<String, BTreeMap<RuntimeKind, Vec<ComponentStartManifest>>>,
    /// The images that the server can still name to a controller. `None`
    /// when it cannot tell: then no image may be removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_images: Option<KeptImages>,
}

/// The images of an instance that must stay in every container engine: those
/// of the versions whose files the server keeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptImages {
    /// The instance, which the images of its catalogue have as a label.
    pub instance: InstanceId,
    /// Local image ids and registry references by digest.
    pub images: BTreeSet<String>,
}

impl KeptImages {
    /// Adds the image of `record`.
    pub fn add(&mut self, record: &TaskImageRecord) {
        self.images.extend(record.image.as_str().map(str::to_owned));
    }
}

impl HeartbeatRequest {
    /// Why the server must not store this report, or `None` when it may:
    /// the server keeps the reported daemon id and gives it to clients.
    pub fn problem(&self) -> Option<String> {
        match &self.image_capability {
            Some(ImageCapability::Docker { daemon_id, .. }) => {
                crate::controller::daemon_id_problem(daemon_id)
            }
            _ => None,
        }
    }
}

/// Controller heartbeat response.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatResponse {
    pub controller_id: String,
    pub server_time: DateTime<Utc>,
    pub lease: Option<LeaseView>,
    /// The automation worker this controller must keep running; `None`
    /// (also from an older server) when it must run none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_worker: Option<WantedAutomationWorker>,
    /// The automation worker of each catalog set that brings its own
    /// automation runtime with an image, by set prefix. Empty from an older
    /// server.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set_automation_workers: BTreeMap<String, WantedAutomationWorker>,
    /// The active catalogue version; `None` before the first approval. When
    /// it changes, the controller reads the [`ActiveRuntime`] again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalogue: Option<CatalogueVersionId>,
    /// The revision of the instance's effective task egress allowlist;
    /// `None` from an older server, or when the server cannot read it now.
    /// When it differs from the revision the controller last wrote, the
    /// controller reads the list again
    /// (`GET /controller/v1/task-egress`,
    /// [`crate::controller::ControllerTaskEgress`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_egress: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunnerCredentialRequest {
    pub lease_epoch: u64,
    pub generation: u64,
    pub incarnation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunnerCredentialResponse {
    pub task_id: TaskId,
    pub generation: u64,
    pub incarnation: String,
    pub credential: String,
    pub expires_at: DateTime<Utc>,
    /// The credential of the Pod's egress filter; present exactly when the
    /// filter was on when the server issued the runner's credential. The
    /// controller adds the filter to the Pod exactly when it is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress: Option<EgressReporterGrant>,
}

/// What the egress filter of a task Pod gets with the Pod's runner or
/// reader credential.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EgressReporterGrant {
    /// `nsf.{task}.{secret}`: adds blocked attempts of this task through
    /// `POST /egress-filter/v1/attempts`, and does nothing else. Valid
    /// while the incarnation or reader session it came with is current;
    /// it is not renewed.
    pub reporter_credential: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunnerRenewResponse {
    pub expires_at: DateTime<Utc>,
}

/// Request to create a one-time controller enrollment code.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateEnrollmentRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
}

/// One-time controller enrollment code.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnrollmentResponse {
    pub enrollment_code: String,
    pub expires_at: DateTime<Utc>,
}

/// Controller identity details without its credential.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ControllerView {
    pub controller_id: String,
    pub name: Option<String>,
    pub enrolled_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub last_heartbeat_at: Option<DateTime<Utc>>,
    pub holds_lease: bool,
}

/// All controller identities visible to an owner.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ControllerListResponse {
    pub controllers: Vec<ControllerView>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::ImageUser;

    fn docker(daemon_id: &str) -> HeartbeatRequest {
        HeartbeatRequest {
            docker_answers: None,
            automation_worker: None,
            set_automation_workers: BTreeMap::new(),
            image_capability: Some(ImageCapability::Docker {
                daemon_id: daemon_id.to_string(),
                user: ImageUser {
                    uid: 1000,
                    gid: 1000,
                },
            }),
        }
    }

    /// The server stores and shows the reported daemon id, so only ids in
    /// the shape `docker info` prints are accepted.
    #[test]
    fn a_heartbeat_reports_only_a_daemon_id_shaped_like_dockers() {
        for valid in ["ABCD:EFGH:IJKL", "4b1e9b1c-23f0-4d2a-9a51-0c7e0f1d2a3b"] {
            assert_eq!(docker(valid).problem(), None, "{valid}");
        }
        for invalid in ["", "id with spaces", "id\nnewline", &"A".repeat(129)] {
            assert!(docker(invalid).problem().is_some(), "{invalid:?}");
        }
        assert_eq!(HeartbeatRequest::default().problem(), None);
    }

    /// A controller or a server of the previous version neither sends nor
    /// reads the fields of set runtimes: their messages read as before and
    /// are written without them.
    #[test]
    fn a_runtime_query_and_answer_without_the_new_fields_read_as_before() {
        let query: ActiveRuntimeQuery =
            serde_json::from_value(serde_json::json!({ "profile": "default" })).unwrap();
        assert_eq!(query.task, None);
        assert_eq!(
            serde_json::to_value(&query).unwrap(),
            serde_json::json!({ "profile": "default" })
        );

        let answer: ActiveRuntime =
            serde_json::from_value(serde_json::json!({ "profile": "text" })).unwrap();
        assert_eq!(answer.runtime, None);
        assert!(answer.set_start.is_empty());
        assert_eq!(
            serde_json::to_value(&answer).unwrap(),
            serde_json::json!({ "profile": "text" })
        );

        let old = serde_json::json!({
            "controller_id": "c1",
            "server_time": "2026-12-25T10:00:00Z",
            "lease": null,
            "automation_worker": {
                "image": { "kind": "registry", "reference": "registry.test/a@sha256:00" },
            },
        });
        let heartbeat: HeartbeatResponse = serde_json::from_value(old.clone()).unwrap();
        assert!(heartbeat.set_automation_workers.is_empty());
        assert_eq!(
            heartbeat.automation_worker.as_ref().unwrap().script_secrets,
            None
        );
        assert_eq!(serde_json::to_value(&heartbeat).unwrap(), old);

        let old = serde_json::json!({ "incarnation": "w-1", "definition": "d" });
        let request: crate::controller::ObserverWorkerCredentialRequest =
            serde_json::from_value(old.clone()).unwrap();
        assert_eq!(request.set, None);
        assert_eq!(serde_json::to_value(&request).unwrap(), old);

        let report: HeartbeatRequest = serde_json::from_str("{}").unwrap();
        assert!(report.set_automation_workers.is_empty());
        assert_eq!(serde_json::to_string(&report).unwrap(), "{}");
    }

    /// An older controller sends neither field, and an older server
    /// ignores the Docker state of a newer controller but keeps its last
    /// daemon id.
    #[test]
    fn a_heartbeat_reads_across_versions() {
        let older: HeartbeatRequest = serde_json::from_str("{}").unwrap();
        assert_eq!(older, HeartbeatRequest::default());

        let report = HeartbeatRequest {
            docker_answers: Some(false),
            ..docker("ABCD")
        };
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["docker_answers"], false);
        assert_eq!(
            serde_json::from_value::<HeartbeatRequest>(json.clone()).unwrap(),
            report
        );

        let mut newer = json;
        newer["a_field_of_a_newer_controller"] = serde_json::json!(1);
        let read: HeartbeatRequest = serde_json::from_value(newer).unwrap();
        assert_eq!(read, report);

        let silent = serde_json::to_value(docker("ABCD")).unwrap();
        assert!(silent.get("docker_answers").is_none());
    }
}
