//! The boundary to the cluster: every Helm and Kubernetes call
//! `narsor-admin` makes. [`cli::CliCluster`] runs the `helm` and `kubectl`
//! command-line tools; the tests use an in-memory fake.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::names::InstanceName;
use crate::Result;

pub mod cli;
#[cfg(test)]
pub mod fake;

/// The ConfigMap in the system namespace that maps users to namespaces.
pub const REGISTRY_CONFIGMAP: &str = "narsor-instances";
/// The ConfigMap of an instance's admission parameters (plan B).
pub const ADMISSION_CONFIGMAP: &str = "narsor-admission";
/// The label `narsor-admin` sets on every object it creates; an existing
/// object without it was made by somebody else.
pub const CREATED_BY_LABEL: &str = "app.kubernetes.io/created-by";
/// The value of [`CREATED_BY_LABEL`].
pub const CREATED_BY: &str = "narsor-admin";

/// The ConfigMap the gateway keeps an instance's sleep state in.
pub const GATEWAY_STATE_CONFIGMAP: &str = "narsor-gateway-state";

/// A Helm release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// `deployed`, `failed`, `pending-install`, …
    pub status: String,
    /// The description of its last revision (`narsor <version>`).
    pub description: String,
}

/// What `narsor-admin` reads of a Deployment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployment {
    /// `spec.replicas` (1 when unset).
    pub replicas: i32,
    /// `metadata.annotations`.
    pub annotations: BTreeMap<String, String>,
    /// The images of its containers.
    pub images: Vec<String>,
}

/// Every call `narsor-admin` makes to Helm and Kubernetes.
pub trait Cluster {
    /// The release, `None` when there is none (`helm status`).
    fn release(&self, release: &str) -> Result<Option<Release>>;
    /// The user-supplied values of the release (`helm get values`).
    fn release_values(&self, release: &str) -> Result<serde_json::Value>;
    /// `helm upgrade [--install]` with exactly `values`.
    fn helm_upgrade(
        &self,
        release: &str,
        values: &serde_json::Value,
        description: &str,
        install: bool,
    ) -> Result<()>;
    /// `helm upgrade` of the gateway release with its own values kept and
    /// only `image` set.
    fn helm_upgrade_gateway(
        &self,
        gateway: &crate::config::GatewayRelease,
        image: &str,
        description: &str,
    ) -> Result<()>;
    /// `helm uninstall`.
    fn helm_uninstall(&self, release: &str) -> Result<()>;
    /// Creates or updates the instance Namespace with `labels` and
    /// `annotations`, plus the metadata that lets the release adopt it.
    fn ensure_namespace(
        &self,
        name: &InstanceName,
        labels: &BTreeMap<String, String>,
        annotations: &BTreeMap<String, String>,
    ) -> Result<()>;
    /// The labels of the Namespace, `None` when it does not exist.
    fn namespace_labels(&self, namespace: &str) -> Result<Option<BTreeMap<String, String>>>;
    /// The labels of the Secret, `None` when it does not exist.
    fn secret_labels(
        &self,
        namespace: &str,
        secret: &str,
    ) -> Result<Option<BTreeMap<String, String>>>;
    /// Creates the instance's `narsor-admission` ConfigMap, exactly as the
    /// chart would seed it from `values`, when it does not exist yet;
    /// whether it was created. Without it, the shared admission bindings
    /// deny every Pod and PVC of the namespace.
    fn ensure_admission_params(
        &self,
        name: &InstanceName,
        values: &serde_json::Value,
    ) -> Result<bool>;
    /// Creates the Secret with one key, labelled [`CREATED_BY_LABEL`], when
    /// it does not exist; whether it was created. An existing Secret is
    /// never changed.
    fn create_secret_if_absent(
        &self,
        namespace: &str,
        secret: &str,
        key: &str,
        value: &str,
    ) -> Result<bool>;
    /// One key of a Secret, `None` when the Secret or the key is missing.
    fn read_secret(&self, namespace: &str, secret: &str, key: &str) -> Result<Option<String>>;
    /// A Deployment, `None` when it is missing.
    fn deployment(&self, namespace: &str, name: &str) -> Result<Option<Deployment>>;
    /// Waits until the Deployment's rollout is complete.
    fn rollout_status(&self, namespace: &str, name: &str, timeout: Duration) -> Result<()>;
    /// The data a removal deletes: `PVC x (10Gi)`, `Secret y`.
    fn data_summary(&self, namespace: &str) -> Result<Vec<String>>;
    /// Deletes the namespace and waits until it is gone.
    fn delete_namespace(&self, namespace: &str) -> Result<()>;
    /// The registry: user → namespace.
    fn registry(&self) -> Result<BTreeMap<String, String>>;
    /// Adds or replaces a registry entry.
    fn registry_set(&self, user: &str, namespace: &str) -> Result<()>;
    /// Removes a registry entry.
    fn registry_remove(&self, user: &str) -> Result<()>;
    /// `GET path` on the instance's internal port with `bearer`: the status
    /// and body, `None` when the server has no ready endpoint.
    fn internal_get(
        &self,
        namespace: &str,
        path: &str,
        bearer: &str,
    ) -> Result<Option<(u16, String)>>;
    /// The `data` of ConfigMap `narsor-gateway-state` (empty when missing).
    fn gateway_state(&self, namespace: &str) -> Result<BTreeMap<String, String>>;
}
