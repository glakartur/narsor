//! The automation workers of the instance: one Pod for each automation
//! runtime with a published image, the owner's `runtime-automation` and the
//! automation runtime of each catalog set that brings one. Each runs the
//! scripts of its runtime's automations from that image.
//!
//! A worker Pod has the shape of a task Pod (non-root, no capabilities, no
//! service-account token, the runtime bundle from an init container) but
//! belongs to no task: a fixed name ([`pod_name`]), a component label of its
//! own and no task storage. What only it gets, and no task Pod does:
//!
//! * the keys of the Secret [`SECRETS`] that its scripts may read: the
//!   secrets of its runtime's components and those its automations declare
//!   ([`WorkerSpec::visible_secrets`]), optional: an owner without such
//!   secrets has none. Scripts run as the worker's user, so no worker sees
//!   the secrets of another runtime;
//! * a Secret with its credential, owned by the Pod like a task's launch
//!   Secret.
//!
//! It mounts the files and `start` scripts of its components like a task Pod
//! ([`super::component_copies`]).
//!
//! The Pod is owned by the controller's own Pod. When the gateway scales
//! the controller to zero, Kubernetes removes the worker with it. The
//! Deployment's ReplicaSet would not do: it survives the scaling.
//!
//! When to create, replace and remove it is the generic controller's
//! ([`narsor_controller_runtime::Controller`]).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::client::Created;
use super::component_copies;
use super::manifest::{
    container_resources, container_security, owner_reference, pod_security, COMPONENT_LABEL,
    CREDENTIAL_KEY, INCARNATION_ANNOTATION, INSTALL_COMMAND, LAUNCH_MOUNT, MANAGED_BY,
    RUNTIME_MOUNT, SECRETS_MOUNT,
};
use super::objects::Pod;
use super::{names, parse, KubernetesBackend, KubernetesBackendConfig};
use narsor_controller_runtime::backend::{
    BackendError, BackendResult, Removal, WorkerInstance, WorkerLaunch, WorkerPhase, WorkloadPhase,
};
use narsor_model::domain::ImageSpec;
use narsor_protocol::controller::{RuntimeKey, RuntimeKind};
use narsor_protocol::identifier::set_prefix_problem;

use crate::automation_worker::{self as worker_end, last_line};

/// The name of the Pod of the owner's worker. No task's Pod can have it: a
/// task's name ends with a hash.
pub const POD: &str = "narsor-automation-worker";

/// What the name of the Pod of a set's worker starts with, before the set
/// prefix. It keeps the name apart from `narsor-automation-worker-reader`
/// and from the worker's launch Secrets (`narsor-automation-worker-launch-*`).
pub const SET_POD_START: &str = "narsor-automation-worker-set-";

/// What the name of the Pod of a set's worker ends with, after the set
/// prefix: a prefix may end with `-`, a DNS label may not.
const SET_POD_END: &str = "-w";

/// The name of the Pod of the worker of the automation runtime `key`:
/// [`POD`] for the owner's, `narsor-automation-worker-set-<prefix>-w` for a
/// set's. Every valid set prefix gives a DNS label of at most 63
/// characters.
pub fn pod_name(key: &RuntimeKey) -> String {
    match key.set() {
        None => POD.to_string(),
        Some(prefix) => format!("{SET_POD_START}{prefix}{SET_POD_END}"),
    }
}

/// The automation runtime whose worker has the Pod `name`; `None` for any
/// other name.
fn runtime_of_pod(name: &str) -> Option<RuntimeKey> {
    if name == POD {
        return Some(RuntimeKey::owner(RuntimeKind::Automation));
    }
    let prefix = name
        .strip_prefix(SET_POD_START)?
        .strip_suffix(SET_POD_END)?;
    set_prefix_problem(prefix)
        .is_none()
        .then(|| RuntimeKey::of_set(prefix, RuntimeKind::Automation))
}

/// The component label's value.
pub const COMPONENT: &str = "automation-worker";

/// The Secret with the automations' secrets, one key per secret name. The
/// owner creates it.
pub const SECRETS: &str = "narsor-observer-secrets";

/// Annotation: the pinned image the Pod was created from.
const IMAGE_ANNOTATION: &str = "narsor.dev/task-image";

/// Annotation: the log filter the Pod was made with
/// (`automation_worker_log`); absent when none was set. It is not part of
/// the worker's identity: the server knows that as the definition and gives
/// scripts only to a worker with it.
const LOG_ANNOTATION: &str = "narsor.dev/automation-worker-log";

/// Annotation: the identity of the definition
/// ([`WorkerSpec::identity`](narsor_controller_runtime::backend::WorkerSpec::identity)) the Pod was created for.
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

/// The Pod of the worker of the automation runtime `key` for `launch`,
/// running the static programs of `bundle`.
pub fn pod(
    config: &KubernetesBackendConfig,
    namespace: &str,
    owner: &OwnerPod,
    bundle: &str,
    key: &RuntimeKey,
    launch: &WorkerLaunch,
) -> Value {
    let name = pod_name(key);
    let resources = container_resources(config.automation_worker_resources());
    let credential = names::launch_secret(&name, &launch.incarnation);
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
    let mut env = vec![json!({ "name": "HOME", "value": HOME_MOUNT })];
    let mut annotations = json!({
        INCARNATION_ANNOTATION: launch.incarnation,
        IMAGE_ANNOTATION: launch.worker.image,
        IDENTITY_ANNOTATION: launch.worker.identity.clone(),
    });
    if let Some(log) = &config.automation_worker_log {
        env.push(json!({ "name": "RUST_LOG", "value": log }));
        annotations[LOG_ANNOTATION] = json!(log);
    }
    let mut pod = json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": name,
            "namespace": namespace,
            "labels": labels(),
            "annotations": annotations,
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
                "image": launch.worker.reference,
                "command": [format!("{RUNTIME_MOUNT}/bin/narsor-observer-worker")],
                "args": args,
                // No PATH: scripts get the bundle's directory, then the
                // image's own PATH.
                "env": env,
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
                secrets_volume(launch.worker.visible_secrets.as_ref()),
                { "name": "home", "emptyDir": { "medium": "Memory" } },
                { "name": "private", "emptyDir": { "medium": "Memory" } },
            ],
        },
    });
    component_copies::mount(&mut pod, launch.worker.version.as_ref(), &launch.components);
    pod
}

/// The identity `observe_workers` reports for `pod`: the one it was made
/// with, or an empty one, which no wanted identity equals, when it was made
/// with another `automation_worker_log` than `config` has now, so that the
/// controller replaces it.
fn reported_identity(pod: &Pod, config: &KubernetesBackendConfig) -> String {
    let annotations = &pod.metadata.annotations;
    let made_with = annotations.get(LOG_ANNOTATION);
    if made_with != config.automation_worker_log.as_ref() {
        return String::new();
    }
    annotations
        .get(IDENTITY_ANNOTATION)
        .cloned()
        .unwrap_or_default()
}

/// The volume with the secrets the worker may see: the keys `visible` of
/// [`SECRETS`], or all of its keys when the server does not say which
/// (`None`). Without a key it is empty: a Secret source without `items`
/// would show every key.
fn secrets_volume(visible: Option<&BTreeSet<String>>) -> Value {
    let mut source = json!({ "name": SECRETS, "optional": true });
    if let Some(visible) = visible {
        // A name that cannot be a key of a Secret has no value in it.
        let items: Vec<Value> = visible
            .iter()
            .filter(|name| names::is_secret_key(name))
            .map(|name| json!({ "key": name, "path": name }))
            .collect();
        if items.is_empty() {
            return json!({ "name": "automation-secrets", "emptyDir": {} });
        }
        source["items"] = json!(items);
    }
    json!({
        "name": "automation-secrets",
        "projected": { "defaultMode": 0o440, "sources": [{ "secret": source }] },
    })
}

/// The Secret with the credential of `launch` of the worker Pod `pod`.
fn credential_secret(namespace: &str, pod: &str, launch: &WorkerLaunch, pod_uid: &str) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "type": "Opaque",
        "immutable": true,
        "metadata": {
            "name": names::launch_secret(pod, &launch.incarnation),
            "namespace": namespace,
            "labels": labels(),
            "annotations": { INCARNATION_ANNOTATION: launch.incarnation },
            "ownerReferences": [owner_reference(pod, pod_uid)],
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

impl KubernetesBackend {
    /// What owns the worker Pod and the runtime bundle it starts from;
    /// `None` when this controller cannot run the worker.
    pub(super) fn worker_parts(&self) -> Option<(&OwnerPod, &str)> {
        Some((
            self.own_pod.as_ref()?,
            self.config.runtime_bundle.as_deref()?,
        ))
    }

    /// The Pod of the worker of `key`, refused when a Pod of that name is
    /// not Narsor's automation worker.
    async fn worker_pod(&self, key: &RuntimeKey) -> BackendResult<Option<Pod>> {
        let name = pod_name(key);
        let path = self.client.core_path("pods", Some(&name));
        let Some(value) = self.client.get(&path).await? else {
            return Ok(None);
        };
        let pod: Pod = parse("Pod", value)?;
        if pod.metadata.labels.get(COMPONENT_LABEL).map(String::as_str) != Some(COMPONENT) {
            return Err(BackendError::rejected(format!(
                "Pod '{name}' exists but is not Narsor's automation worker; refusing to touch it"
            )));
        }
        Ok(Some(pod))
    }

    pub(super) async fn observe_workers(
        &self,
    ) -> BackendResult<BTreeMap<RuntimeKey, WorkerInstance>> {
        let selector = format!(",{COMPONENT_LABEL}={COMPONENT}");
        let pods: Vec<Pod> = self.list_managed("pods", &selector).await?;
        let mut workers = BTreeMap::new();
        for pod in pods {
            let Some(key) = runtime_of_pod(&pod.metadata.name) else {
                tracing::warn!(pod = %pod.metadata.name, "kubernetes: a Pod with the automation worker's label has no worker's name");
                continue;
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
            let worker = WorkerInstance {
                incarnation: annotation(INCARNATION_ANNOTATION),
                image: annotation(IMAGE_ANNOTATION),
                identity: reported_identity(&pod, &self.config),
                phase,
            };
            workers.insert(key, worker);
        }
        Ok(workers)
    }

    pub(super) async fn create_worker(
        &self,
        key: &RuntimeKey,
        launch: &WorkerLaunch,
    ) -> BackendResult<()> {
        let (owner, bundle) = self.worker_parts().ok_or_else(|| {
            BackendError::rejected(
                "the controller knows neither its own Pod nor the runtime bundle, so it cannot \
                 run the automation worker",
            )
        })?;
        pinned(&format!("the image of {key}"), &launch.worker.reference)?;
        let bundle = pinned("the runtime bundle", bundle)?;
        let namespace = self.client.namespace();
        let name = pod_name(key);
        let manifest = pod(&self.config, namespace, owner, bundle, key, launch);
        let pods = self.client.core_path("pods", None);
        // Held until the Pod names the ConfigMaps, so that none is removed.
        let changes = self.component_changes.read().await;
        self.create_component_copies(&launch.components).await?;
        let created: Pod = match self.client.create(&pods, &manifest).await? {
            Created::Created(value) => parse("Pod", value)?,
            Created::AlreadyExists => {
                return Err(BackendError::transient(format!(
                    "Pod '{name}' already exists"
                )))
            }
        };
        drop(changes);
        let secret = credential_secret(namespace, &name, launch, &created.metadata.uid);
        let secrets = self.client.core_path("secrets", None);
        match self.client.create(&secrets, &secret).await? {
            Created::Created(_) => Ok(()),
            Created::AlreadyExists => Err(BackendError::transient(
                "the automation worker's credential Secret already exists",
            )),
        }
    }

    pub(super) async fn remove_worker(&self, key: &RuntimeKey) -> BackendResult<Removal> {
        let Some(pod) = self.worker_pod(key).await? else {
            return Ok(Removal::AlreadyAbsent);
        };
        if pod.metadata.deletion_timestamp.is_some() {
            return Ok(Removal::InProgress);
        }
        let path = self.client.core_path("pods", Some(&pod_name(key)));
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

#[cfg(test)]
mod tests {
    use narsor_controller_runtime::backend::{RunnerCredential, WorkerSpec};

    use super::*;

    fn set(prefix: &str) -> RuntimeKey {
        RuntimeKey::of_set(prefix, RuntimeKind::Automation)
    }

    /// The Pod of the worker of `key` that may see `visible`.
    fn worker_pod(key: &RuntimeKey, visible: &[&str]) -> Value {
        worker_pod_with_log(key, visible, None)
    }

    fn worker_pod_with_log(key: &RuntimeKey, visible: &[&str], log: Option<&str>) -> Value {
        let mut config = KubernetesBackendConfig::new("narsor-task-delete");
        config.automation_worker_log = log.map(str::to_string);
        worker_pod_with(&config, key, visible)
    }

    fn worker_pod_with(
        config: &KubernetesBackendConfig,
        key: &RuntimeKey,
        visible: &[&str],
    ) -> Value {
        let launch = WorkerLaunch {
            incarnation: "worker-1".into(),
            worker: WorkerSpec {
                image: format!("registry.test/task@sha256:{}", "c".repeat(64)),
                reference: format!(
                    "registry.test/task:automation-abc@sha256:{}",
                    "c".repeat(64)
                ),
                secrets: Vec::new(),
                visible_secrets: Some(visible.iter().map(|name| name.to_string()).collect()),
                start: Vec::new(),
                version: None,
                identity: "sha256:definition".into(),
            },
            components: Vec::new(),
            control_plane_url: "http://narsor-server:8081".into(),
            credential: RunnerCredential::new("nsw.worker-credential"),
        };
        let owner = OwnerPod {
            name: "narsor-controller-x".into(),
            uid: "uid-1".into(),
        };
        let bundle = format!("registry.test/runtime@sha256:{}", "b".repeat(64));
        pod(config, "narsor", &owner, &bundle, key, &launch)
    }

    /// The keys of the Secret of the automations that `pod` mounts.
    fn projected_keys(pod: &Value) -> Vec<String> {
        let volumes = pod["spec"]["volumes"].as_array().unwrap();
        let volume = volumes
            .iter()
            .find(|volume| volume["name"] == "automation-secrets")
            .unwrap();
        let source = &volume["projected"]["sources"][0]["secret"];
        assert_eq!(source["name"], SECRETS);
        let items = source["items"].as_array().expect("only listed keys");
        items
            .iter()
            .map(|item| item["key"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn the_worker_pod_and_its_bundle_init_container_take_the_worker_resources() {
        let configured: KubernetesBackendConfig = serde_yaml::from_str(
            "storage_class: narsor-task-delete\nautomation_worker_resources:\n  limits: { cpu_millicores: 250, memory_mib: 256 }\n  requests: { cpu_millicores: 50, memory_mib: 64 }\n",
        )
        .unwrap();
        let unconfigured = KubernetesBackendConfig::new("narsor-task-delete");
        // (configuration, requests, limits)
        let cases = [
            (configured, ("50m", "64Mi"), ("250m", "256Mi")),
            (unconfigured, ("1000m", "2048Mi"), ("1000m", "2048Mi")),
        ];
        for (config, requests, limits) in cases {
            let pod = worker_pod_with(&config, &RuntimeKey::owner(RuntimeKind::Automation), &["a"]);
            let init = &pod["spec"]["initContainers"][0];
            assert_eq!(init["name"], "runtime-bundle");
            for container in [&pod["spec"]["containers"][0], init] {
                let resources = &container["resources"];
                assert_eq!(resources["requests"]["cpu"], requests.0);
                assert_eq!(resources["requests"]["memory"], requests.1);
                assert_eq!(resources["limits"]["cpu"], limits.0);
                assert_eq!(resources["limits"]["memory"], limits.1);
            }
        }
    }

    #[test]
    fn the_pod_of_a_set_worker_is_named_with_its_set() {
        let longest = "p".repeat(32);
        let cases = [
            (RuntimeKey::owner(RuntimeKind::Automation), POD.to_string()),
            (
                set("team"),
                "narsor-automation-worker-set-team-w".to_string(),
            ),
            (
                set("team-"),
                "narsor-automation-worker-set-team--w".to_string(),
            ),
            (
                set(&longest),
                format!("narsor-automation-worker-set-{longest}-w"),
            ),
        ];
        for (key, expected) in cases {
            let pod = worker_pod(&key, &["a"]);
            let name = pod["metadata"]["name"].as_str().unwrap();
            assert_eq!(name, expected);
            assert!(names::is_dns_label(name) && name.len() <= 63, "{name}");
            assert_eq!(pod["metadata"]["labels"][COMPONENT_LABEL], COMPONENT);
            assert_eq!(runtime_of_pod(name), Some(key.clone()), "{name}");
            let launch = names::launch_secret(name, "worker-1");
            let volumes = pod["spec"]["volumes"].to_string();
            assert!(volumes.contains(&launch), "{name}");
        }
        assert_eq!(runtime_of_pod("narsor-automation-worker-reader"), None);
    }

    #[test]
    fn a_set_worker_pod_projects_only_the_keys_of_its_runtime() {
        let owner = worker_pod(&RuntimeKey::owner(RuntimeKind::Automation), &["a-token"]);
        let team = worker_pod(&set("team"), &["b-token"]);

        assert_eq!(projected_keys(&owner), ["a-token"]);
        assert_eq!(projected_keys(&team), ["b-token"]);
        let nothing = worker_pod(&set("team"), &[]);
        let volumes = nothing["spec"]["volumes"].to_string();
        assert!(!volumes.contains(SECRETS), "no key, no Secret: {volumes}");
    }

    fn env_of(pod: &Value) -> Vec<(String, String)> {
        pod["spec"]["containers"][0]["env"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                (
                    entry["name"].as_str().unwrap().to_string(),
                    entry["value"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn the_worker_pod_gets_rust_log_only_when_the_backend_sets_a_level() {
        let key = RuntimeKey::owner(RuntimeKind::Automation);
        for log in [None, Some("narsor=debug")] {
            let env = env_of(&worker_pod_with_log(&key, &["a"], log));

            let rust_log = env.iter().find(|(name, _)| name == "RUST_LOG");
            assert_eq!(rust_log.map(|(_, value)| value.as_str()), log, "{env:?}");
        }
    }

    #[test]
    fn a_changed_worker_log_level_changes_the_identity_the_controller_sees() {
        let key = RuntimeKey::owner(RuntimeKind::Automation);
        let manifest = worker_pod_with_log(&key, &["a"], Some("info"));
        let pod: Pod = serde_json::from_value(manifest).unwrap();
        let mut config = KubernetesBackendConfig::new("narsor-task-delete");

        config.automation_worker_log = Some("info".into());
        assert_eq!(reported_identity(&pod, &config), "sha256:definition");
        for changed in [Some("debug"), None] {
            config.automation_worker_log = changed.map(str::to_string);
            assert_ne!(reported_identity(&pod, &config), "sha256:definition");
        }
    }
}
