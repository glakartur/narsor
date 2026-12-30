//! Minimal read-side types for the parts of Kubernetes objects the adapter
//! looks at. Everything else of an answer is ignored, so a newer API server
//! adding fields never breaks observation.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Deserialize;

/// `metadata`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ObjectMeta {
    /// Name.
    pub name: String,
    /// Server-assigned unique id.
    pub uid: String,
    /// Set once deletion was requested.
    pub deletion_timestamp: Option<String>,
    /// When the object was created.
    pub creation_timestamp: Option<DateTime<Utc>>,
    /// Annotations.
    pub annotations: BTreeMap<String, String>,
    /// Labels.
    pub labels: BTreeMap<String, String>,
}

/// A Pod, as far as the adapter reads it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Pod {
    /// Metadata.
    pub metadata: ObjectMeta,
    /// Spec.
    pub spec: PodSpec,
    /// Status.
    pub status: PodStatus,
}

/// `spec` of a Pod.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PodSpec {
    /// Its volumes.
    pub volumes: Vec<Volume>,
}

/// One entry of `spec.volumes`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Volume {
    /// Set on a volume made of several sources.
    pub projected: Option<Projected>,
}

/// `projected` of a volume.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Projected {
    /// What it is made of.
    pub sources: Vec<ProjectedSource>,
}

/// One entry of `projected.sources`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectedSource {
    /// Set on a source that is a ConfigMap.
    pub config_map: Option<ConfigMapSource>,
}

/// `configMap` of a source.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ConfigMapSource {
    /// The name of the ConfigMap.
    pub name: String,
}

/// A ConfigMap, as far as the adapter reads it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ConfigMap {
    /// Metadata.
    pub metadata: ObjectMeta,
}

/// `status` of a Pod.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PodStatus {
    /// `Pending`, `Running`, `Succeeded`, `Failed` or `Unknown`.
    pub phase: Option<String>,
    /// Why the Pod is in this phase, as one word.
    pub reason: Option<String>,
    /// Why the Pod is in this phase.
    pub message: Option<String>,
    /// What the Pod has reached.
    pub conditions: Vec<PodCondition>,
    /// Init containers.
    pub init_container_statuses: Vec<ContainerStatus>,
    /// Main containers.
    pub container_statuses: Vec<ContainerStatus>,
}

impl PodStatus {
    /// What a container of the Pod waits for, the first one that says more
    /// than what every container says while another one is waited for.
    pub fn waiting(&self) -> Option<&Waiting> {
        self.init_container_statuses
            .iter()
            .chain(&self.container_statuses)
            .filter_map(|container| container.state.waiting.as_ref())
            .find(|waiting| {
                !matches!(
                    waiting.reason.as_deref(),
                    Some("PodInitializing" | "ContainerCreating")
                )
            })
    }

    /// The `PodScheduled` condition of a Pod no node took yet.
    pub fn unscheduled(&self) -> Option<&PodCondition> {
        self.conditions
            .iter()
            .find(|condition| condition.kind == "PodScheduled" && condition.status == "False")
    }
}

/// One entry of `status.conditions`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PodCondition {
    /// `PodScheduled`, `Ready`, …
    #[serde(rename = "type")]
    pub kind: String,
    /// `True`, `False` or `Unknown`.
    pub status: String,
    /// What keeps it from being `True`, as one word (`Unschedulable`).
    pub reason: Option<String>,
    /// What keeps it from being `True`.
    pub message: Option<String>,
}

/// One container's status.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ContainerStatus {
    /// Container name.
    pub name: String,
    /// Its state.
    pub state: ContainerState,
}

/// `state` of a container.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ContainerState {
    /// Set while it does not run yet.
    pub waiting: Option<Waiting>,
    /// Set once it terminated.
    pub terminated: Option<Terminated>,
}

/// `state.waiting`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Waiting {
    /// What it waits for, as one word.
    pub reason: Option<String>,
    /// What it waits for.
    pub message: Option<String>,
}

/// `state.terminated`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Terminated {
    /// Exit code.
    pub exit_code: Option<i32>,
    /// Why it ended, as one word.
    pub reason: Option<String>,
    /// Its termination message.
    pub message: Option<String>,
}

/// A PVC, as far as the adapter reads it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PersistentVolumeClaim {
    /// Metadata.
    pub metadata: ObjectMeta,
}
