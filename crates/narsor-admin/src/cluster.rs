//! The boundary to the cluster: every Helm and Kubernetes call
//! `narsor-admin` makes. [`cli::CliCluster`] runs the `helm` and `kubectl`
//! command-line tools; the tests use an in-memory fake.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use crate::config::NamespaceMode;
use crate::Result;

pub mod cli;
#[cfg(test)]
pub mod fake;

/// The ConfigMap in the system namespace that maps users to namespaces
/// (`data`, which the gateway reads) and records each namespace's mode
/// (an annotation per user).
pub const REGISTRY_CONFIGMAP: &str = "narsor-instances";
/// The prefix of the registry annotation that holds a user's namespace
/// mode; an entry without it is in `create` mode.
pub const REGISTRY_MODE_ANNOTATION_PREFIX: &str = "narsor.dev/namespace-mode.";
/// The prefix of the registry annotation that holds the hardening
/// outcomes the operator accepted for a user's instance; an entry without
/// it accepts nothing.
pub const REGISTRY_ACCEPTED_ANNOTATION_PREFIX: &str = "narsor.dev/accepted-outcomes.";
/// The label `narsor-admin` sets on every object it creates; an existing
/// object without it was made by somebody else.
pub const CREATED_BY_LABEL: &str = "app.kubernetes.io/created-by";
/// The value of [`CREATED_BY_LABEL`].
pub const CREATED_BY: &str = "narsor-admin";

/// Whether an object with `labels` was made by narsor-admin.
pub fn created_by_narsor_admin(labels: &BTreeMap<String, String>) -> bool {
    labels.get(CREATED_BY_LABEL).map(String::as_str) == Some(CREATED_BY)
}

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

/// One instance of the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryEntry {
    /// The instance namespace.
    pub namespace: String,
    /// Whether `narsor-admin` created the namespace.
    pub mode: NamespaceMode,
    /// The hardening outcomes the operator accepted.
    pub accepted: Acceptances,
}

/// Outcome name → its acceptance.
pub type Acceptances = BTreeMap<String, Acceptance>;

/// What an outcome was when the operator accepted it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptedState {
    /// The check could not decide.
    Unverified,
    /// The cluster does not deliver the outcome.
    NotDelivered,
}

impl AcceptedState {
    /// The state as the registry and `instance list` write it.
    pub fn name(self) -> &'static str {
        match self {
            AcceptedState::Unverified => "unverified",
            AcceptedState::NotDelivered => "not-delivered",
        }
    }
}

impl std::fmt::Display for AcceptedState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            AcceptedState::Unverified => "unverified",
            AcceptedState::NotDelivered => "not delivered",
        })
    }
}

/// The operator's acceptance of one hardening outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acceptance {
    /// When it was accepted (RFC 3339).
    pub at: String,
    /// What the operator saw.
    pub state: AcceptedState,
}

impl Acceptance {
    /// Whether the acceptance covers an outcome that is now `state`: who
    /// accepted a check that could not run did not accept a missing
    /// protection.
    pub fn covers(&self, state: AcceptedState) -> bool {
        self.state == AcceptedState::NotDelivered || state == AcceptedState::Unverified
    }

    /// The registry's value of the acceptance.
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::json!({"at": self.at, "state": self.state.name()})
    }

    /// Reads a registry value, `None` when it is not an acceptance. 0.60.0
    /// and earlier wrote only the time; such an entry, and one with a state
    /// this version does not know, counts as `unverified`.
    pub fn from_value(value: &serde_json::Value) -> Option<Self> {
        let at = value.as_str().or_else(|| value["at"].as_str())?.to_string();
        let state = if value["state"] == AcceptedState::NotDelivered.name() {
            AcceptedState::NotDelivered
        } else {
            AcceptedState::Unverified
        };
        Some(Self { at, state })
    }
}

/// The cluster's answer to a server-side dry-run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DryRun {
    /// The request would have been carried out.
    Accepted,
    /// The request was refused; the API server's message.
    Refused(String),
}

/// Who a dry-run impersonates: a user, with the groups it claims.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The user name (`kubectl --as`).
    pub user: String,
    /// The groups (`kubectl --as-group`); none: the ones the API server
    /// gives the user.
    pub groups: Vec<String>,
}

impl Identity {
    /// The user `user`, without groups of its own.
    pub fn user(user: impl Into<String>) -> Self {
        Self {
            user: user.into(),
            groups: Vec::new(),
        }
    }
}

/// A PersistentVolumeClaim an instance's removal deletes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pvc {
    /// Its name.
    pub name: String,
    /// Its requested size (`10Gi`).
    pub size: String,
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
    /// Creates or updates the Namespace with exactly `labels` and
    /// `annotations` added to it.
    fn ensure_namespace(
        &self,
        namespace: &str,
        labels: &BTreeMap<String, String>,
        annotations: &BTreeMap<String, String>,
    ) -> Result<()>;
    /// Applies every manifest file of `dir` to `namespace`
    /// (`kubectl apply -n <namespace> -f <dir>`).
    fn apply_manifests(&self, namespace: &str, dir: &Path) -> Result<()>;
    /// The labels of the Namespace, `None` when it does not exist.
    fn namespace_labels(&self, namespace: &str) -> Result<Option<BTreeMap<String, String>>>;
    /// The labels of the Secret, `None` when it does not exist.
    fn secret_labels(
        &self,
        namespace: &str,
        secret: &str,
    ) -> Result<Option<BTreeMap<String, String>>>;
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
    /// The PVCs of the namespace that Narsor made: the chart's and the
    /// controller's task storage.
    fn narsor_pvcs(&self, namespace: &str) -> Result<Vec<Pvc>>;
    /// Deletes the PVCs; a missing one is skipped.
    fn delete_pvcs(&self, namespace: &str, pvcs: &[String]) -> Result<()>;
    /// The registry: user → entry.
    fn registry(&self) -> Result<BTreeMap<String, RegistryEntry>>;
    /// Adds or replaces a registry entry.
    fn registry_set(&self, user: &str, entry: &RegistryEntry) -> Result<()>;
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
    /// Deletes Narsor's task Pods and task Secrets of the namespace and
    /// waits until the Pods are gone, so their PVCs are free.
    fn delete_task_objects(&self, namespace: &str) -> Result<()>;
    /// Deletes the Secrets of the namespace that narsor-admin created.
    fn delete_created_secrets(&self, namespace: &str) -> Result<()>;
    /// The objects of the instance chart rendered with exactly `values`
    /// (`helm template`), as the cluster would get them.
    fn render_chart(
        &self,
        release: &str,
        values: &serde_json::Value,
    ) -> Result<Vec<serde_json::Value>>;
    /// One object, `None` when it does not exist; `namespace` is `None`
    /// for a cluster-scoped kind.
    fn object(
        &self,
        namespace: Option<&str>,
        kind: &str,
        name: &str,
    ) -> Result<Option<serde_json::Value>>;
    /// Every object of `kind` in the namespace.
    fn objects(&self, namespace: &str, kind: &str) -> Result<Vec<serde_json::Value>>;
    /// Whether `user` may `verb` `resource` in the namespace
    /// (`kubectl auth can-i --as`).
    fn can_i(&self, namespace: &str, verb: &str, resource: &str, user: &str) -> Result<bool>;
    /// A server-side dry-run create of `manifest` as `user`.
    fn dry_run_create(
        &self,
        namespace: &str,
        manifest: &serde_json::Value,
        user: &str,
    ) -> Result<DryRun>;
    /// A server-side dry-run delete of one object as `identity`.
    fn dry_run_delete(
        &self,
        namespace: &str,
        kind: &str,
        name: &str,
        identity: &Identity,
    ) -> Result<DryRun>;
    /// Creates the Pod `manifest`.
    fn create_pod(&self, manifest: &serde_json::Value) -> Result<()>;
    /// Waits until the Pod ended and returns its log; an error names why it
    /// did not end in `timeout`.
    fn finished_pod_log(&self, namespace: &str, name: &str, timeout: Duration) -> Result<String>;
    /// Deletes the Pod and waits, for a limited time, until it is gone; a
    /// missing one is skipped.
    fn delete_pod(&self, namespace: &str, name: &str) -> Result<()>;
    /// Deletes every probe Pod of `doctor` in the namespace, as
    /// [`Cluster::delete_pod`] does.
    fn delete_probe_pods(&self, namespace: &str) -> Result<()>;
}
