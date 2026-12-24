//! The automation worker of the instance: one Pod that runs the
//! automations' scripts from the published image of `runtime-automation`.
//!
//! It has the shape of a task Pod (non-root, no capabilities, no
//! service-account token, the runtime bundle from an init container) but
//! belongs to no task: a fixed name, a component label of its own and no
//! task storage. What only it gets, and no task Pod does:
//!
//! * the Secret [`SECRETS`] with the automations' secrets, optional: an
//!   owner without such secrets has none;
//! * a Secret with its credential, owned by the Pod like a task's launch
//!   Secret.
//!
//! A component that copies host files into HOME cannot run here: a Pod has
//! no host of the owner. No Pod is created for it, and the owner sees why.
//!
//! The Pod is owned by the controller's own Pod. When the gateway scales
//! the controller to zero, Kubernetes removes the worker with it. The
//! Deployment's ReplicaSet would not do: it survives the scaling.
//!
//! When to create, replace and remove it is the generic controller's
//! ([`narsor_controller_runtime::Controller`]).

use serde_json::{json, Value};

use super::client::Created;
use super::manifest::{
    container_security, owner_reference, pod_security, COMPONENT_LABEL, CREDENTIAL_KEY,
    INCARNATION_ANNOTATION, INSTALL_COMMAND, LAUNCH_MOUNT, MANAGED_BY, RUNTIME_MOUNT,
    SECRETS_MOUNT,
};
use super::objects::Pod;
use super::{names, parse, KubernetesBackend, KubernetesBackendConfig};
use narsor_controller_runtime::backend::{
    BackendError, BackendResult, Removal, WorkerInstance, WorkerLaunch, WorkerPhase, WorkerSpec,
    WorkloadPhase,
};
use narsor_model::domain::ImageSpec;

use crate::automation_worker::{self as worker_end, last_line};

/// The worker Pod's name. No task's Pod can have it: a task's name ends
/// with a hash.
pub const POD: &str = "narsor-automation-worker";

/// The component label's value.
pub const COMPONENT: &str = "automation-worker";

/// The Secret with the automations' secrets, one key per secret name. The
/// owner creates it; the server reads its fetch secrets from it too.
pub const SECRETS: &str = "narsor-observer-secrets";

/// Annotation: the pinned image the Pod was created from.
const IMAGE_ANNOTATION: &str = "narsor.dev/task-image";

/// Annotation: the [`WorkerSpec::identity`] the Pod was created for.
const IDENTITY_ANNOTATION: &str = "narsor.dev/automation-worker-identity";

/// The worker's writable HOME, in memory: scripts keep tool logins there.
const HOME_MOUNT: &str = "/var/run/narsor/home";

/// Where the worker keeps its private copy of the secrets, in memory: the
/// mounted Secret cannot be closed to everyone but its owner.
const PRIVATE_MOUNT: &str = "/var/run/narsor/private";

/// The Pod this controller runs in, which owns the worker Pod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerPod {
    /// Its name.
    pub name: String,
    /// Its UID.
    pub uid: String,
}

/// The worker Pod for `launch`, running the static programs of `bundle`.
pub fn pod(
    config: &KubernetesBackendConfig,
    namespace: &str,
    owner: &OwnerPod,
    bundle: &str,
    launch: &WorkerLaunch,
) -> Value {
    let size = config.default_task_resources;
    let amounts = json!({
        "cpu": format!("{}m", size.cpu_millicores),
        "memory": format!("{}Mi", size.memory_mib),
    });
    let resources = json!({ "requests": amounts, "limits": amounts });
    let credential = names::launch_secret(POD, &launch.incarnation);
    let mut args = vec![
        "--server".to_string(),
        launch.control_plane_url.clone(),
        "--credential-file".to_string(),
        format!("{LAUNCH_MOUNT}/{CREDENTIAL_KEY}"),
        "--secrets-source".to_string(),
        SECRETS_MOUNT.to_string(),
        "--secrets-dir".to_string(),
        format!("{PRIVATE_MOUNT}/secrets"),
        "--insecure-same-user".to_string(),
    ];
    for secret in &launch.worker.secrets {
        args.push("--deliver-secret".to_string());
        args.push(secret.to_string());
    }
    json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": POD,
            "namespace": namespace,
            "labels": labels(),
            "annotations": {
                INCARNATION_ANNOTATION: launch.incarnation,
                IMAGE_ANNOTATION: launch.worker.image,
                IDENTITY_ANNOTATION: launch.worker.identity.clone(),
            },
            "ownerReferences": [owner_reference(&owner.name, &owner.uid)],
        },
        "spec": {
            "restartPolicy": "Never",
            "serviceAccountName": config.workload_service_account,
            "automountServiceAccountToken": false,
            "enableServiceLinks": false,
            "hostNetwork": false,
            "hostPID": false,
            "hostIPC": false,
            "securityContext": pod_security(config),
            "initContainers": [{
                "name": "runtime-bundle",
                "image": bundle,
                "command": INSTALL_COMMAND,
                "volumeMounts": [{ "name": "narsor-runtime", "mountPath": RUNTIME_MOUNT }],
                "resources": resources,
                "securityContext": container_security(),
            }],
            "containers": [{
                "name": COMPONENT,
                "image": launch.worker.image,
                "command": [format!("{RUNTIME_MOUNT}/bin/narsor-observer-worker")],
                "args": args,
                // No PATH: scripts get the bundle's directory, then the
                // image's own PATH.
                "env": [{ "name": "HOME", "value": HOME_MOUNT }],
                "volumeMounts": [
                    { "name": "narsor-runtime", "mountPath": RUNTIME_MOUNT, "readOnly": true },
                    { "name": "narsor-launch", "mountPath": LAUNCH_MOUNT, "readOnly": true },
                    { "name": "automation-secrets", "mountPath": SECRETS_MOUNT, "readOnly": true },
                    { "name": "home", "mountPath": HOME_MOUNT },
                    { "name": "private", "mountPath": PRIVATE_MOUNT },
                ],
                "resources": resources,
                "securityContext": container_security(),
                "terminationMessagePolicy": "FallbackToLogsOnError",
            }],
            "volumes": [
                { "name": "narsor-runtime", "emptyDir": {} },
                {
                    "name": "narsor-launch",
                    "secret": { "secretName": credential, "defaultMode": 0o440 },
                },
                {
                    "name": "automation-secrets",
                    "projected": {
                        "defaultMode": 0o440,
                        "sources": [{ "secret": { "name": SECRETS, "optional": true } }],
                    },
                },
                { "name": "home", "emptyDir": { "medium": "Memory" } },
                { "name": "private", "emptyDir": { "medium": "Memory" } },
            ],
        },
    })
}

/// The Secret with the credential of `launch`, owned by the worker Pod.
fn credential_secret(namespace: &str, launch: &WorkerLaunch, pod_uid: &str) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "type": "Opaque",
        "immutable": true,
        "metadata": {
            "name": names::launch_secret(POD, &launch.incarnation),
            "namespace": namespace,
            "labels": labels(),
            "annotations": { INCARNATION_ANNOTATION: launch.incarnation },
            "ownerReferences": [owner_reference(POD, pod_uid)],
        },
        "stringData": { CREDENTIAL_KEY: launch.credential.expose() },
    })
}

fn labels() -> Value {
    json!({ MANAGED_BY.0: MANAGED_BY.1, COMPONENT_LABEL: COMPONENT })
}

/// `reference`, refused unless it is pinned by digest.
fn pinned<'a>(what: &str, reference: &'a str) -> BackendResult<&'a str> {
    match ImageSpec::pinned(reference).check() {
        Ok(_) => Ok(reference),
        Err(_) => Err(BackendError::rejected(format!(
            "{what} '{reference}' is not an image pinned by digest"
        ))),
    }
}

/// Refuses a worker whose components copy host files into HOME.
pub(super) fn check_home(worker: &WorkerSpec) -> BackendResult<()> {
    match worker.home.first() {
        None => Ok(()),
        Some(component) => Err(BackendError::rejected(format!(
            "the component '{}' of runtime-automation copies host files into HOME, which a Pod \
             cannot get: remove its 'home' from the definition and publish the runtime again",
            component.name
        ))),
    }
}

impl KubernetesBackend {
    /// What owns the worker Pod and the runtime bundle it starts from;
    /// `None` when this controller cannot run the worker.
    pub(super) fn worker_parts(&self) -> Option<(&OwnerPod, &str)> {
        Some((
            self.own_pod.as_ref()?,
            self.config.runtime_bundle.as_deref()?,
        ))
    }

    async fn worker_pod(&self) -> BackendResult<Option<Pod>> {
        let path = self.client.core_path("pods", Some(POD));
        let Some(value) = self.client.get(&path).await? else {
            return Ok(None);
        };
        let pod: Pod = parse("Pod", value)?;
        if pod.metadata.labels.get(COMPONENT_LABEL).map(String::as_str) != Some(COMPONENT) {
            return Err(BackendError::rejected(format!(
                "Pod '{POD}' exists but is not Narsor's automation worker; refusing to touch it"
            )));
        }
        Ok(Some(pod))
    }

    pub(super) async fn observe_worker(&self) -> BackendResult<Option<WorkerInstance>> {
        let Some(pod) = self.worker_pod().await? else {
            return Ok(None);
        };
        let phase = match self.phase(&pod)? {
            WorkloadPhase::Starting => WorkerPhase::Starting,
            WorkloadPhase::Running => WorkerPhase::Running,
            WorkloadPhase::Deleting => WorkerPhase::Removing,
            WorkloadPhase::Exited { .. } => WorkerPhase::Ended {
                problem: end_of(&pod, self.config.start_timeout_secs),
            },
        };
        let annotation = |key: &str| {
            let annotations = &pod.metadata.annotations;
            annotations.get(key).cloned().unwrap_or_default()
        };
        Ok(Some(WorkerInstance {
            incarnation: annotation(INCARNATION_ANNOTATION),
            image: annotation(IMAGE_ANNOTATION),
            identity: annotation(IDENTITY_ANNOTATION),
            phase,
        }))
    }

    pub(super) async fn create_worker(&self, launch: &WorkerLaunch) -> BackendResult<()> {
        let (owner, bundle) = self.worker_parts().ok_or_else(|| {
            BackendError::rejected(
                "the controller knows neither its own Pod nor the runtime bundle, so it cannot \
                 run the automation worker",
            )
        })?;
        check_home(&launch.worker)?;
        pinned("the image of runtime-automation", &launch.worker.image)?;
        let bundle = pinned("the runtime bundle", bundle)?;
        let namespace = self.client.namespace();
        let manifest = pod(&self.config, namespace, owner, bundle, launch);
        let pods = self.client.core_path("pods", None);
        let created: Pod = match self.client.create(&pods, &manifest).await? {
            Created::Created(value) => parse("Pod", value)?,
            Created::AlreadyExists => {
                return Err(BackendError::transient(format!(
                    "Pod '{POD}' already exists"
                )))
            }
        };
        let secret = credential_secret(namespace, launch, &created.metadata.uid);
        let secrets = self.client.core_path("secrets", None);
        match self.client.create(&secrets, &secret).await? {
            Created::Created(_) => Ok(()),
            Created::AlreadyExists => Err(BackendError::transient(
                "the automation worker's credential Secret already exists",
            )),
        }
    }

    pub(super) async fn remove_worker(&self) -> BackendResult<Removal> {
        let Some(pod) = self.worker_pod().await? else {
            return Ok(Removal::AlreadyAbsent);
        };
        if pod.metadata.deletion_timestamp.is_some() {
            return Ok(Removal::InProgress);
        }
        let path = self.client.core_path("pods", Some(POD));
        if self.client.delete(&path, &pod.metadata.uid).await? {
            Ok(Removal::Initiated)
        } else {
            Ok(Removal::AlreadyAbsent)
        }
    }
}

/// Why the worker Pod `pod` ended, or did not start in `timeout_secs`: the
/// most specific thing Kubernetes says of it.
pub fn end_of(pod: &Pod, timeout_secs: u64) -> String {
    let status = &pod.status;
    let containers = || {
        status
            .init_container_statuses
            .iter()
            .chain(&status.container_statuses)
    };
    let ended = containers()
        .filter_map(|container| Some((&container.name, container.state.terminated.as_ref()?)))
        .find(|(_, end)| end.exit_code != Some(0));
    if let Some((name, end)) = ended {
        return worker_end::end_of(
            &format!("its container '{name}'"),
            end.exit_code,
            end.message.as_deref().or(end.reason.as_deref()),
        );
    }
    if status.phase.as_deref() != Some("Pending") {
        return last_line(status.message.as_deref())
            .or(status.reason.as_deref())
            .map_or_else(
                || "its Pod ended".to_string(),
                |said| format!("its Pod ended: {said}"),
            );
    }
    let waits_for = containers()
        .filter_map(|container| container.state.waiting.as_ref())
        // What every container says while another one is waited for.
        .find(|waiting| {
            !matches!(
                waiting.reason.as_deref(),
                Some("PodInitializing" | "ContainerCreating")
            )
        })
        .and_then(|waiting| last_line(waiting.message.as_deref()).or(waiting.reason.as_deref()))
        .or_else(|| {
            status
                .conditions
                .iter()
                .find(|condition| condition.kind == "PodScheduled" && condition.status == "False")
                .and_then(|condition| condition.message.as_deref())
        });
    match waits_for {
        Some(said) => format!("its Pod did not start within {timeout_secs} s: {said}"),
        None => format!("its Pod did not start within {timeout_secs} s"),
    }
}
