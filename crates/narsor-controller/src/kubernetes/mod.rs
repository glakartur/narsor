//! The Kubernetes adapter: one directly managed Pod and one independently
//! retained PVC per task (U5: R7-R9, R12-R22, R34, R39-R40, R42; KTD2,
//! KTD5, KTD6).
//!
//! # Mapping the backend contract
//!
//! | contract | Kubernetes |
//! |---|---|
//! | workload | Pod `narsor-{key}-{hash}`, `restartPolicy: Never` |
//! | task storage | PVC `narsor-{key}-{hash}-storage`, no owner reference |
//! | `uid` | the Pod's UID |
//! | `resource_generation` | launch generation × 8 + phase rank (below) |
//! | `incarnation`, `launch_generation` | the Pod's annotations |
//! | release compute | delete the Pod (UID precondition) |
//! | archive | delete the Pod, then — once it is gone — the PVC |
//! | component files (KTD11) | ConfigMaps `narsor-component-{hash}`, no owner ([`component_copies`]) |
//! | task egress allowlist | one mutable ConfigMap `narsor-task-egress-allowlist`, no owner ([`task_egress`]) |
//! | reader (D63) | a second Pod `narsor-{key}-{hash}-reader`, the same PVC mounted `readOnly` |
//!
//! Why not a Job or a StatefulSet: both would restart or replace a Pod on
//! their own, while Narsor replaces a lost workload only for a newer launch
//! generation recorded by the control plane — the owner's start/resume or
//! the resume policy's `Resume` (KTD2, D58).
//!
//! # Observation
//!
//! A Pod with a `deletionTimestamp` is `Deleting`; otherwise `Pending` is
//! `Starting` (until [`KubernetesBackendConfig::start_timeout_secs`], after
//! which a Pod that never started — an image that will not pull, a launch
//! Secret that never arrived — counts as terminated), `Running` is
//! `Running`, `Succeeded`/`Failed` are `Exited` with the runner container's
//! exit code. While a Pod is `Pending`, an image it cannot pull or a
//! `PodScheduled=False` condition is its start problem ([`start_problem`]),
//! kept after the timeout so the loss names it. So is an `egress-filter`
//! sidecar that keeps failing, and an `egress-init` that failed (which
//! makes Kubernetes fail the Pod before the runner starts). `Unknown` (the node stopped reporting) is an observation
//! failure: the controller then reports the task Unknown rather than
//! guessing it dead while a partitioned node may still run it.
//!
//! The same holds when the controller looks again to confirm an Unknown
//! task's loss: only a Pod that is gone or `Succeeded`/`Failed` (its node
//! reported the runner's end) confirms it. A Pod in phase `Unknown` stays
//! an observation failure, a `Running` one on a `NotReady` node still
//! counts as running, and an evicted one is `Deleting` until its node lets
//! go of it — all of which keep the task Unknown. A Pod still `Pending`
//! past the start timeout counts as terminated here too: a relaunch
//! deletes it first and, the Pod's name being the task's, cannot create a
//! second one while it exists. The ReadWriteOnce claim is the second guard
//! against two runners on one storage.
//!
//! The controller is woken at once by any change of a managed Pod: the
//! first time it waits ([`ExecutionBackend::changed`]) the adapter starts
//! following them with a list and a watch (`watch`, R4). The watch only
//! wakes; the next observation tells what changed. Without it — an RBAC
//! that does not grant `list` and `watch` on pods, an API server that
//! drops it — the controller observes at its periodic pace.
//!
//! `resourceVersion` is opaque and must not be compared, so the monotonic
//! `resource_generation` is derived deliberately: the phase only ever moves
//! forward for one Pod (Starting 1 → Running 2 → Exited 3 → Deleting 4), and
//! scaling by the launch generation keeps successive Pods of one task in
//! order too.
//!
//! # Race safety
//!
//! * One name per task: a second Pod of a task cannot exist; a create that
//!   finds one (HTTP 409) returns it as is (`created_workload: false`).
//! * Deletions carry the observed UID as a precondition, so a replacement
//!   another controller created meanwhile is never deleted by mistake.
//! * A relaunch needs the existing PVC (`StorageMissing` otherwise), and a
//!   PVC being deleted is never launched on: an archived task's storage is
//!   not quietly recreated.
//! * The Pod carries the lease epoch and launch generation as labels: an
//!   operator (or an admission rule) sees which lease holder made it.
//!
//! # The reader
//!
//! While an owner reads a stopped task, the control plane has the controller
//! start a read-only runner: a Pod of its own ([`manifest::reader_pod`]) on
//! the task's PVC, mounted read-only. It is a different object under a
//! different name, so every rule above about the workload Pod — one name,
//! UID preconditions on deletion, foreign objects refused — holds for it
//! separately, and observing, creating and deleting it never touches the
//! workload Pod. The controller keeps the two apart: it removes the reader
//! and waits for it to be gone before it launches work or deletes storage.
//! The claim is `ReadWriteOnce`, which Kubernetes only enforces per node, so
//! that ordering — not the volume — is what keeps two runners off one
//! storage; the runner's storage lock is the last guard where the volume
//! supports locks.
//!
//! The controller decides everything else — when a Pod may go, when a new
//! one may come (KTD2); see [`narsor_controller_runtime::Controller`].

pub mod automation_worker;
pub mod client;
pub mod component_copies;
pub mod manifest;
pub mod names;
pub mod objects;
pub mod secrets;
pub mod task_egress;
mod watch;

use std::sync::{Arc, Once};

use chrono::Utc;
use serde_json::Value;
use tokio::sync::RwLock;

pub use self::automation_worker::OwnerPod;
use self::client::{ClusterAccess, Created, KubeClient, KubeTransport};
pub use self::manifest::KubernetesBackendConfig;
use self::manifest::{EPOCH_KEY, GENERATION_KEY, INCARNATION_ANNOTATION, RESOURCE_KEY_ANNOTATION};
use self::objects::{PersistentVolumeClaim, Pod};
use crate::ssh_host_keys::SshHostKeys;
use narsor_controller_runtime::backend::{
    ArchiveProgress, BackendError, BackendResult, ExecutionBackend, PreLaunch, Provisioned,
    ProvisioningFailureCause, ReaderStart, Removal, StartProblem, StorageState, TaskObservation,
    TaskResources, WakeListener, WakeSignal, WorkerInstance, WorkerLaunch, WorkerSpec,
    WorkloadLaunch, WorkloadPhase, WorkloadState, WorkloadTermination,
};
use narsor_controller_runtime::component_start::ComponentCopy;
use narsor_model::domain::task_egress::TaskEgressAllowlistFile;
use narsor_model::domain::TaskId;
use narsor_protocol::controller::{
    ControllerTaskEgress, RemainingResource, ResourcePart, RuntimeKey, SecretOutcome,
};

/// The Kubernetes adapter. Cloning shares the HTTP client and the Pod
/// watch; each clone is woken by it on its own.
#[derive(Debug)]
pub struct KubernetesBackend {
    client: KubeClient,
    config: Arc<KubernetesBackendConfig>,
    /// What a managed Pod's change wakes (R4).
    wake: WakeSignal,
    listener: Arc<WakeListener>,
    /// Starts the Pod watch, once, at the first wait.
    following: Arc<Once>,
    /// The SSH host keys of the tasks' repository hosts, recorded before a
    /// launch and given to the runner ([`crate::ssh_host_keys`]). `None`
    /// gives a runner no host key and records none.
    ssh_host_keys: Option<SshHostKeys>,
    /// The controller's own Pod, which owns the automation worker. `None`
    /// for a controller outside the cluster, which runs no worker.
    own_pod: Option<OwnerPod>,
    /// Read while the ConfigMaps of components and then the Pod that names
    /// them are created, written while unused ones are removed.
    component_changes: Arc<RwLock<()>>,
    /// The task egress allowlist file written last ([`task_egress`]), to
    /// make the ConfigMap again when it is missing before a Pod start.
    task_egress: Arc<std::sync::Mutex<Option<TaskEgressAllowlistFile>>>,
}

impl Clone for KubernetesBackend {
    fn clone(&self) -> Self {
        Self {
            client: self.client.clone(),
            config: Arc::clone(&self.config),
            listener: Arc::new(self.wake.listen()),
            wake: self.wake.clone(),
            following: Arc::clone(&self.following),
            ssh_host_keys: self.ssh_host_keys.clone(),
            own_pod: self.own_pod.clone(),
            component_changes: Arc::clone(&self.component_changes),
            task_egress: Arc::clone(&self.task_egress),
        }
    }
}

impl KubernetesBackend {
    /// An adapter working in `access`'s namespace.
    pub fn new(access: &ClusterAccess, config: KubernetesBackendConfig) -> Result<Self, String> {
        Self::checked(access.namespace.clone(), config, || KubeClient::new(access))
    }

    /// An adapter over `transport` instead of an HTTP connection, working in
    /// `namespace`: the seam tests use to stand in for the API server.
    pub fn with_transport(
        transport: Arc<dyn KubeTransport>,
        namespace: &str,
        config: KubernetesBackendConfig,
    ) -> Result<Self, String> {
        Self::checked(namespace.to_string(), config, || {
            Ok(KubeClient::with_transport(transport, namespace.to_string()))
        })
    }

    fn checked(
        namespace: String,
        config: KubernetesBackendConfig,
        client: impl FnOnce() -> Result<KubeClient, String>,
    ) -> Result<Self, String> {
        // The configuration's rules are not checked here: the
        // cluster's admission policy enforces them. The namespace is, as it
        // becomes part of every API path.
        if !names::is_dns_label(&namespace) {
            return Err(format!("namespace '{namespace}' is not a DNS-1123 label"));
        }
        let wake = WakeSignal::new();
        Ok(Self {
            client: client()?,
            config: Arc::new(config),
            listener: Arc::new(wake.listen()),
            wake,
            following: Arc::new(Once::new()),
            ssh_host_keys: None,
            own_pod: None,
            component_changes: Arc::default(),
            task_egress: Arc::default(),
        })
    }

    /// This adapter, recording the SSH host keys of its tasks' repository
    /// hosts in `keys` before a launch.
    pub fn with_ssh_host_keys(mut self, keys: SshHostKeys) -> Self {
        self.ssh_host_keys = Some(keys);
        self
    }

    /// This adapter of a controller running in the Pod `own_pod`: it runs
    /// the instance's automation worker too ([`automation_worker`]).
    pub fn with_own_pod(mut self, own_pod: OwnerPod) -> Self {
        self.own_pod = Some(own_pod);
        self
    }

    /// The configuration.
    pub fn config(&self) -> &KubernetesBackendConfig {
        &self.config
    }

    /// The namespace task objects live in.
    pub fn namespace(&self) -> &str {
        self.client.namespace()
    }

    async fn get_pod(&self, task: &TaskResources) -> BackendResult<Option<Pod>> {
        self.get_named_pod(task, &task.workload).await
    }

    /// The Pod `name` of the task: its workload's or its reader's.
    async fn get_named_pod(&self, task: &TaskResources, name: &str) -> BackendResult<Option<Pod>> {
        let path = self.client.core_path("pods", Some(name));
        let Some(value) = self.client.get(&path).await? else {
            return Ok(None);
        };
        let pod: Pod = parse("Pod", value)?;
        check_owner(task, &pod.metadata.annotations, name)?;
        Ok(Some(pod))
    }

    async fn get_pvc(&self, task: &TaskResources) -> BackendResult<Option<PersistentVolumeClaim>> {
        let path = self
            .client
            .core_path("persistentvolumeclaims", Some(&task.storage));
        let Some(value) = self.client.get(&path).await? else {
            return Ok(None);
        };
        let pvc: PersistentVolumeClaim = parse("PVC", value)?;
        check_owner(task, &pvc.metadata.annotations, &task.storage)?;
        Ok(Some(pvc))
    }

    /// The normalized state of one of this adapter's Pods.
    fn workload_state(&self, pod: &Pod) -> BackendResult<WorkloadState> {
        let annotations = &pod.metadata.annotations;
        let incarnation = annotations
            .get(INCARNATION_ANNOTATION)
            .cloned()
            .ok_or_else(|| {
                BackendError::rejected(format!(
                    "Pod '{}' carries no runner incarnation",
                    pod.metadata.name
                ))
            })?;
        let launch_generation = annotations
            .get(GENERATION_KEY)
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| {
                BackendError::rejected(format!(
                    "Pod '{}' carries no launch generation",
                    pod.metadata.name
                ))
            })?;
        let phase = self.phase(pod)?;
        let rank = match phase {
            WorkloadPhase::Starting => 1,
            WorkloadPhase::Running => 2,
            WorkloadPhase::Exited { .. } => 3,
            WorkloadPhase::Deleting => 4,
        };
        Ok(WorkloadState {
            uid: pod.metadata.uid.clone(),
            resource_generation: launch_generation.saturating_mul(8).saturating_add(rank),
            incarnation,
            launch_generation,
            phase,
            problem: start_problem(pod),
            termination: termination(pod),
        })
    }

    fn phase(&self, pod: &Pod) -> BackendResult<WorkloadPhase> {
        if pod.metadata.deletion_timestamp.is_some() {
            return Ok(WorkloadPhase::Deleting);
        }
        match pod.status.phase.as_deref() {
            None | Some("Pending") => {
                let started_long_ago = pod.metadata.creation_timestamp.is_some_and(|created| {
                    let age = Utc::now().signed_duration_since(created);
                    age.num_seconds() >= self.config.start_timeout_secs as i64
                });
                Ok(if started_long_ago {
                    WorkloadPhase::Exited { code: None }
                } else {
                    WorkloadPhase::Starting
                })
            }
            Some("Running") => Ok(WorkloadPhase::Running),
            Some("Succeeded") | Some("Failed") => {
                let code = pod
                    .status
                    .container_statuses
                    .iter()
                    .find(|status| status.name == manifest::RUNNER_CONTAINER)
                    .and_then(|status| status.state.terminated.as_ref())
                    .and_then(|terminated| terminated.exit_code);
                Ok(WorkloadPhase::Exited { code })
            }
            Some(other) => Err(BackendError::transient(format!(
                "Pod '{}' is in phase {other}: its node does not report",
                pod.metadata.name
            ))),
        }
    }

    async fn create(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
        create_storage: bool,
    ) -> BackendResult<Provisioned> {
        // Everything that can be refused is refused before the first call.
        let mut plan = manifest::plan(launch, &self.config)?;
        if let Some(keys) = &self.ssh_host_keys {
            let spec = serde_json::from_value(launch.launch_spec.clone()).map_err(|error| {
                BackendError::rejected(format!("the launch spec is malformed: {error}"))
            })?;
            plan.ssh_args = keys.runner_args(&spec).map_err(|error| {
                BackendError::transient(format!("cannot read the recorded SSH host keys: {error}"))
            })?;
        }
        let namespace = self.client.namespace();
        let pod = manifest::pod(&self.config, namespace, task, launch, &plan);
        let filtered = plan.egress_filter.is_some();

        let created_storage = match self.get_pvc(task).await? {
            Some(pvc) if pvc.metadata.deletion_timestamp.is_some() => {
                return Err(BackendError::transient(format!(
                    "task storage '{}' is being deleted",
                    task.storage
                )))
            }
            Some(_) => false,
            None if !create_storage => {
                return Err(BackendError::storage_missing(format!(
                    "task storage '{}' does not exist",
                    task.storage
                )))
            }
            None => {
                let claim = manifest::pvc(&self.config, namespace, task);
                let path = self.client.core_path("persistentvolumeclaims", None);
                matches!(
                    self.client.create(&path, &claim).await?,
                    Created::Created(_)
                )
            }
        };

        if filtered {
            self.ensure_task_egress_allowlist(&launch.control_plane_url)
                .await?;
        }
        let pods = self.client.core_path("pods", None);
        // Held until the Pod names the ConfigMaps, so that none is removed.
        let changes = self.component_changes.read().await;
        self.create_component_copies(&launch.start.components)
            .await?;
        let created = match self.client.create(&pods, &pod).await? {
            Created::Created(value) => parse::<Pod>("Pod", value)?,
            Created::AlreadyExists => {
                let existing = self.get_pod(task).await?.ok_or_else(|| {
                    BackendError::transient(format!(
                        "Pod '{}' existed and vanished; observe again",
                        task.workload
                    ))
                })?;
                return Ok(Provisioned {
                    workload: self.workload_state(&existing)?,
                    created_workload: false,
                    created_storage,
                });
            }
        };

        drop(changes);

        // The launch Secret is owned by the Pod, so it can only be made
        // after it. Should that fail, the Pod — which could never start —
        // goes again, and the controller retries with a new incarnation.
        let secret = manifest::launch_secret(namespace, task, launch, &created.metadata.uid)?;
        let secrets = self.client.core_path("secrets", None);
        let made = match self.client.create(&secrets, &secret).await {
            Ok(Created::Created(_)) => Ok(()),
            Ok(Created::AlreadyExists) => Err(BackendError::transient(format!(
                "the launch Secret of incarnation '{}' already exists",
                launch.incarnation
            ))),
            Err(error) => Err(error),
        };
        if let Err(error) = made {
            let path = self.client.core_path("pods", Some(&task.workload));
            if let Err(cleanup) = self.client.delete(&path, &created.metadata.uid).await {
                tracing::warn!(pod = %task.workload, %cleanup, "kubernetes: could not remove a Pod without its launch Secret");
            }
            return Err(error);
        }

        Ok(Provisioned {
            workload: self.workload_state(&created)?,
            created_workload: true,
            created_storage,
        })
    }

    async fn remove_pod(&self, task: &TaskResources) -> BackendResult<Removal> {
        self.remove_named_pod(task, &task.workload).await
    }

    async fn remove_named_pod(&self, task: &TaskResources, name: &str) -> BackendResult<Removal> {
        let Some(pod) = self.get_named_pod(task, name).await? else {
            return Ok(Removal::AlreadyAbsent);
        };
        if pod.metadata.deletion_timestamp.is_some() {
            return Ok(Removal::InProgress);
        }
        let path = self.client.core_path("pods", Some(name));
        if !self.client.delete(&path, &pod.metadata.uid).await? {
            return Ok(Removal::AlreadyAbsent);
        }
        Ok(match self.get_named_pod(task, name).await? {
            Some(_) => Removal::Initiated,
            None => Removal::Removed,
        })
    }

    /// Creates the task's reader Pod on its existing storage.
    async fn create_reader(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> BackendResult<ReaderStart> {
        let plan = manifest::plan(launch, &self.config)?;
        let namespace = self.client.namespace();
        let pod = manifest::reader_pod(&self.config, namespace, task, launch, &plan);
        // A reader reads what a runner left: no claim, nothing to read — and
        // never a claim being deleted.
        match self.get_pvc(task).await? {
            Some(pvc) if pvc.metadata.deletion_timestamp.is_some() => {
                return Err(BackendError::transient(format!(
                    "task storage '{}' is being deleted",
                    task.storage
                )))
            }
            Some(_) => {}
            None => {
                return Err(BackendError::storage_missing(format!(
                    "task storage '{}' does not exist",
                    task.storage
                )))
            }
        }
        if plan.egress_filter.is_some() {
            self.ensure_task_egress_allowlist(&launch.control_plane_url)
                .await?;
        }
        let pods = self.client.core_path("pods", None);
        let created = match self.client.create(&pods, &pod).await? {
            Created::Created(value) => parse::<Pod>("Pod", value)?,
            Created::AlreadyExists => {
                let existing = self
                    .get_named_pod(task, &task.reader)
                    .await?
                    .ok_or_else(|| {
                        BackendError::transient(format!(
                            "Pod '{}' existed and vanished; observe again",
                            task.reader
                        ))
                    })?;
                return Ok(ReaderStart {
                    workload: self.workload_state(&existing)?,
                    created: false,
                });
            }
        };
        let secret = manifest::launch_secret_of(
            namespace,
            task,
            &task.reader,
            launch,
            &created.metadata.uid,
        )?;
        let secrets = self.client.core_path("secrets", None);
        let made = match self.client.create(&secrets, &secret).await {
            Ok(Created::Created(_)) => Ok(()),
            Ok(Created::AlreadyExists) => Err(BackendError::transient(format!(
                "the launch Secret of incarnation '{}' already exists",
                launch.incarnation
            ))),
            Err(error) => Err(error),
        };
        if let Err(error) = made {
            let path = self.client.core_path("pods", Some(&task.reader));
            if let Err(cleanup) = self.client.delete(&path, &created.metadata.uid).await {
                tracing::warn!(pod = %task.reader, %cleanup, "kubernetes: could not remove a reader Pod without its launch Secret");
            }
            return Err(error);
        }
        Ok(ReaderStart {
            workload: self.workload_state(&created)?,
            created: true,
        })
    }

    async fn remove_pvc(&self, task: &TaskResources) -> BackendResult<Removal> {
        let Some(pvc) = self.get_pvc(task).await? else {
            return Ok(Removal::AlreadyAbsent);
        };
        if pvc.metadata.deletion_timestamp.is_some() {
            return Ok(Removal::InProgress);
        }
        let path = self
            .client
            .core_path("persistentvolumeclaims", Some(&task.storage));
        if !self.client.delete(&path, &pvc.metadata.uid).await? {
            return Ok(Removal::AlreadyAbsent);
        }
        Ok(match self.get_pvc(task).await? {
            Some(_) => Removal::Initiated,
            None => Removal::Removed,
        })
    }
}

impl ExecutionBackend for KubernetesBackend {
    /// One key of the task Secret or of `narsor-observer-secrets`, with a
    /// JSON merge patch ([`secrets`]).
    async fn secret(&self, op: narsor_protocol::controller::SecretOp) -> SecretOutcome {
        secrets::run(&self.client, &self.config.task_secret, op).await
    }

    async fn assemble_environment(
        &self,
        _task_id: &TaskId,
        spec: &narsor_model::domain::TaskLaunchSpec,
        active: &narsor_protocol::controller::ActiveRuntime,
    ) -> Result<narsor_model::domain::ResolvedEnvironment, String> {
        // Resources above this controller's limit are refused here too,
        // before the environment is pinned.
        narsor_controller_runtime::environment::assemble(
            spec,
            &manifest::environment_config(&self.config),
            &manifest::image_capability(&self.config),
            active,
        )
        .map_err(|problem| problem.to_string())
    }

    fn image_capability(&self) -> Option<narsor_protocol::controller::ImageCapability> {
        Some(manifest::image_capability(&self.config))
    }

    /// Waits until the SSH host keys of the task's repository hosts are
    /// recorded, before anything is issued or created; the scans run in the
    /// background ([`SshHostKeys::record_missing`]).
    async fn pre_launch(
        &self,
        _task_id: &TaskId,
        spec: &narsor_model::domain::TaskLaunchSpec,
    ) -> PreLaunch {
        let Some(keys) = self.ssh_host_keys.clone() else {
            return PreLaunch::Proceed;
        };
        let spec = spec.clone();
        tokio::task::spawn_blocking(move || keys.record_missing(&spec))
            .await
            .unwrap_or_else(|error| PreLaunch::Wait {
                detail: format!("the SSH host key scan failed: {error}"),
            })
    }

    async fn changed(&self) {
        self.following.call_once(|| {
            tokio::spawn(watch::follow_managed_pods(
                self.client.clone(),
                self.wake.clone(),
            ));
        });
        self.listener.woken().await;
    }

    fn resources(&self, task_id: &TaskId, resource_key: &str) -> BackendResult<TaskResources> {
        // The key must be a task id; names are derived from it, never from
        // anything that could be steered into another task's names.
        TaskId::parse(resource_key).map_err(|error| BackendError::rejected(error.to_string()))?;
        Ok(TaskResources {
            task_id: task_id.clone(),
            resource_key: resource_key.to_string(),
            workload: names::workload(resource_key),
            reader: names::reader(resource_key),
            storage: names::storage(resource_key),
        })
    }

    async fn observe(&self, task: &TaskResources) -> BackendResult<TaskObservation> {
        let workload = match self.get_pod(task).await? {
            Some(pod) => Some(self.workload_state(&pod)?),
            None => None,
        };
        let storage = match self.get_pvc(task).await? {
            None => StorageState::Absent,
            Some(pvc) if pvc.metadata.deletion_timestamp.is_some() => StorageState::Deleting,
            Some(_) => StorageState::Present,
        };
        Ok(TaskObservation { workload, storage })
    }

    async fn provision(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> BackendResult<Provisioned> {
        self.create(task, launch, true).await
    }

    async fn resume(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> BackendResult<Provisioned> {
        self.create(task, launch, false).await
    }

    async fn release_compute(&self, task: &TaskResources) -> BackendResult<Removal> {
        self.remove_pod(task).await
    }

    async fn archive(&self, task: &TaskResources) -> BackendResult<ArchiveProgress> {
        let workload = self.remove_pod(task).await?;
        if !workload.is_complete() {
            // The claim goes only once no Pod can write it any more.
            return Ok(ArchiveProgress {
                workload,
                storage: Removal::InProgress,
            });
        }
        let storage = self.remove_pvc(task).await?;
        Ok(ArchiveProgress { workload, storage })
    }

    async fn observe_reader(&self, task: &TaskResources) -> BackendResult<Option<WorkloadState>> {
        match self.get_named_pod(task, &task.reader).await? {
            Some(pod) => Ok(Some(self.workload_state(&pod)?)),
            None => Ok(None),
        }
    }

    async fn start_reader(
        &self,
        task: &TaskResources,
        launch: &WorkloadLaunch,
    ) -> BackendResult<ReaderStart> {
        self.create_reader(task, launch).await
    }

    /// The Pod or PVC, and the `kubectl` command that removes it in the
    /// adapter's namespace.
    fn remaining(&self, task: &TaskResources, part: ResourcePart) -> RemainingResource {
        let namespace = self.client.namespace();
        let pod = |name: &str| {
            (
                format!("Pod {name}"),
                format!("kubectl -n {namespace} delete pod {name} --grace-period=0 --force"),
            )
        };
        let (name, removal) = match part {
            ResourcePart::Workload => pod(&task.workload),
            ResourcePart::Reader => pod(&task.reader),
            ResourcePart::Storage | ResourcePart::Unrecognized => (
                format!("PVC {}", task.storage),
                format!("kubectl -n {namespace} delete pvc {}", task.storage),
            ),
        };
        RemainingResource {
            part,
            name,
            removal: Some(removal),
        }
    }

    async fn stop_reader(&self, task: &TaskResources) -> BackendResult<Removal> {
        self.remove_named_pod(task, &task.reader).await
    }

    fn runs_automation_worker(&self) -> bool {
        self.worker_parts().is_some()
    }

    async fn keep_component_copies(&self, active: &[ComponentCopy]) -> BackendResult<()> {
        self.sync_component_copies(active).await
    }

    async fn keep_task_egress(
        &self,
        allowlist: &ControllerTaskEgress,
        control_plane_url: &str,
    ) -> BackendResult<()> {
        self.write_task_egress_allowlist(allowlist, control_plane_url)
            .await
    }

    /// The node pulls the image.
    async fn prepare_automation_worker(
        &self,
        _key: &RuntimeKey,
        _worker: &WorkerSpec,
    ) -> BackendResult<()> {
        Ok(())
    }

    async fn observe_automation_workers(
        &self,
    ) -> BackendResult<std::collections::BTreeMap<RuntimeKey, WorkerInstance>> {
        self.observe_workers().await
    }

    async fn create_automation_worker(
        &self,
        key: &RuntimeKey,
        launch: &WorkerLaunch,
    ) -> BackendResult<()> {
        self.create_worker(key, launch).await
    }

    async fn remove_automation_worker(&self, key: &RuntimeKey) -> BackendResult<Removal> {
        self.remove_worker(key).await
    }
}

/// Refuses an object under a task's name that another task (or someone
/// else entirely) created: its annotations must name this resource key.
fn check_owner(
    task: &TaskResources,
    annotations: &std::collections::BTreeMap<String, String>,
    name: &str,
) -> BackendResult<()> {
    match annotations.get(RESOURCE_KEY_ANNOTATION) {
        Some(key) if *key == task.resource_key => Ok(()),
        _ => Err(BackendError::rejected(format!(
            "'{name}' exists but was not created for task '{}'; refusing to touch it",
            task.task_id
        ))),
    }
}

fn parse<T: serde::de::DeserializeOwned>(what: &str, value: Value) -> BackendResult<T> {
    serde_json::from_value(value)
        .map_err(|error| BackendError::transient(format!("unreadable {what}: {error}")))
}

/// The lease epoch a Pod was launched under, as its label records it.
pub fn launched_under_epoch(pod: &Value) -> Option<u64> {
    pod.pointer(&format!(
        "/metadata/labels/{}",
        EPOCH_KEY.replace('/', "~1")
    ))
    .and_then(Value::as_str)
    .and_then(|value| value.parse().ok())
}

/// How the Pod's runner container ended, as the kubelet recorded it: the
/// exit code, the reason and the termination message — the last lines of
/// its log, because the container falls back to its logs on an error
/// (#325). `None` while the runner did not terminate.
fn termination(pod: &Pod) -> Option<WorkloadTermination> {
    let terminated = pod
        .status
        .container_statuses
        .iter()
        .find(|status| status.name == manifest::RUNNER_CONTAINER)?
        .state
        .terminated
        .as_ref()?;
    Some(WorkloadTermination::new(
        terminated.exit_code,
        terminated.reason.clone(),
        terminated.message.clone(),
    ))
}

/// Why the Pending Pod `pod` does not start, when Kubernetes says it in a
/// way the owner can act on: an image it cannot pull, no node for it
/// (#308), or an egress filter container that fails. Kept after the start
/// timeout, so the loss names it. A failed `egress-init` fails the Pod
/// before the runner starts, so it is read in a failed Pod too.
pub fn start_problem(pod: &Pod) -> Option<StartProblem> {
    let status = &pod.status;
    let said = |reason: Option<&str>, message: Option<&str>| {
        let message = crate::automation_worker::last_line(message);
        match (reason, message) {
            (Some(reason), Some(message)) => format!("{reason}: {message}"),
            (Some(said), None) | (None, Some(said)) => said.to_string(),
            (None, None) => "no reason given".to_string(),
        }
    };
    let pending = matches!(status.phase.as_deref(), None | Some("Pending"));
    let filter_failed = status.init_container_statuses.iter().find_map(|container| {
        let name = container.name.as_str();
        let watched = name == manifest::EGRESS_INIT_CONTAINER
            || (pending && name == manifest::EGRESS_FILTER_CONTAINER);
        if !watched {
            return None;
        }
        let state = &container.state;
        let failed = match (&state.terminated, &state.waiting) {
            (Some(ended), _) if ended.exit_code.is_some_and(|code| code != 0) => {
                Some(said(ended.reason.as_deref(), ended.message.as_deref()))
            }
            (_, Some(waiting)) if waiting.reason.as_deref() == Some("CrashLoopBackOff") => {
                Some(said(waiting.reason.as_deref(), waiting.message.as_deref()))
            }
            _ => None,
        }?;
        Some(StartProblem {
            cause: ProvisioningFailureCause::Unknown,
            message: format!("the egress filter container '{name}' failed: {failed}"),
        })
    });
    if filter_failed.is_some() || !pending {
        return filter_failed;
    }
    if let Some(waiting) = status.waiting().filter(|waiting| {
        matches!(
            waiting.reason.as_deref(),
            Some("ErrImagePull" | "ImagePullBackOff" | "InvalidImageName" | "ErrImageNeverPull")
        )
    }) {
        return Some(StartProblem {
            cause: ProvisioningFailureCause::ImageUnavailable,
            message: said(waiting.reason.as_deref(), waiting.message.as_deref()),
        });
    }
    let unscheduled = status
        .unscheduled()
        .filter(|condition| matches!(condition.reason.as_deref(), None | Some("Unschedulable")))?;
    Some(StartProblem {
        cause: ProvisioningFailureCause::Unschedulable,
        message: said(
            unscheduled.reason.as_deref(),
            unscheduled.message.as_deref(),
        ),
    })
}
