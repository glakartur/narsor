//! The objects the adapter creates, and the checks that run before any of
//! them reaches the API server (KTD2, KTD5, KTD6).
//!
//! # One task, four kinds of object
//!
//! The files and `start` scripts of components are a fifth kind, which
//! belongs to no task: see [`super::component_copies`].
//!
//! * a **PVC** `narsor-…-storage` — the task storage (R9): Engine state,
//!   workspace and private HOME. No owner reference: it outlives every Pod
//!   and is deleted only by archive (R34);
//! * a **Pod** `narsor-…` — the compute of one launch, `restartPolicy:
//!   Never` (Kubernetes never restarts it; a replacement is a new launch
//!   generation from the control plane, D58). An init container per bundle
//!   copies the pinned runtime bundle (and each tool package) into an
//!   `emptyDir`; the main container runs the repository's own pinned base
//!   image with its command replaced by `narsor-runner` (R20, R21). When the
//!   launch carries a filter credential, two init containers come first:
//!   `egress-init`, which sets the task's egress rules and ends, and the
//!   `egress-filter` native sidecar (see "The egress filter" below);
//! * a **reader Pod** `narsor-…-reader` (D63) — the task's read-only runner
//!   while an owner reads a stopped task: the same images and the same
//!   storage claim, mounted `readOnly`, so the platform itself refuses a
//!   write whatever the runner does. Never beside the workload Pod: the
//!   controller removes it first, and the claim is `ReadWriteOnce`;
//! * a **Secret** `narsor-…-launch-…` per incarnation — the runner
//!   credential, and the filter credential when the Pod has the filter,
//!   each key mounted read-only into its own container only and *outside*
//!   the task storage (the runner fetches the launch spec itself and checks it against the
//!   `--launch-digest` in its arguments, R5) and owned by the Pod, so the garbage collector removes it with
//!   its Pod and the controller never needs permission to delete Secrets.
//!
//! Tool credentials are never copied: a projected volume maps each
//! `secret-name/key` of the backend's namespace to one file per secret
//! reference name, which is exactly the layout the runner's
//! `--secrets-dir` expects (R19). The runner turns them into environment
//! variables or HOME links itself; the Pod spec carries no value.
//!
//! # The runtime-bundle image contract
//!
//! A runtime bundle or tool package image carries its payload under
//! [`BUNDLE_PAYLOAD`] (`bin/` first of all) and a `cp` able to run
//! [`INSTALL_COMMAND`] — a static busybox is enough. Nothing else of it is
//! used, and nothing of the base image is changed: no derived image is ever
//! built (R20).
//!
//! # The egress filter
//!
//! The server decides per Pod: a launch carries a filter credential exactly
//! when the filter was on when the server issued the Pod's credential, and
//! exactly then [`pod`] and [`reader_pod`] add, before the bundles:
//!
//! | init container | runs | as | may |
//! |---|---|---|---|
//! | `egress-init` | `narsor-egress-filter init`, then ends | UID 0 | add `NET_ADMIN`, the only added capability of the Pod |
//! | `egress-filter` | `narsor-egress-filter run`, `restartPolicy: Always` (native sidecar) | UID 65532, read-only root | nothing |
//!
//! The sidecar mounts only the allowlist ConfigMap (projected, no
//! `subPath`, so the kubelet refreshes it in a running Pod) and the
//! reporter key of the launch Secret. The runner mounts neither. As a
//! native sidecar with a startup probe (`narsor-egress-filter ready`) the
//! filter listens before any task code runs, and the Pod still ends when
//! the runner does. The images come from the
//! controller's `NARSOR_EGRESS_INIT_IMAGE` and `NARSOR_EGRESS_FILTER_IMAGE`;
//! without one, or without a digest, the launch is refused: a Pod never
//! starts without its filter.
//!
//! # Validation before creation
//!
//! [`plan`] refuses, before a single API call, everything the adapter cannot
//! run faithfully: an image without a digest, a missing base image or
//! runtime bundle, a missing egress filter image when the filter is on, a
//! tool name that is not a DNS label, a secret reference name unsafe as a
//! file name, an unusable resource profile, a control plane URL that is not
//! http(s). Which registries and Secrets a Pod may use, and
//! what a Pod may ask of its node, is the cluster's admission policy.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::{component_copies, names};
use narsor_controller_runtime::backend::{
    BackendError, BackendResult, TaskResources, WorkloadLaunch,
};
use narsor_model::domain::task_egress::{
    ALLOWLIST_CONFIG_MAP, ALLOWLIST_FILE_ENV, ALLOWLIST_FILE_KEY, CONTROL_PLANE_URL_ENV,
    DEFAULT_ALLOWLIST_FILE, DEFAULT_REPORTER_CREDENTIAL_FILE, EGRESS_FILTER_UID,
    REPORTER_CREDENTIAL_FILE_ENV, TASK_ID_ENV,
};
use narsor_model::domain::{
    ImageReference, ImageSpec, ResolvedImage, SecretReference, TaskLaunchSpec,
};
use narsor_protocol::controller::{ImageCapability, ImageUser};
use narsor_shared::config::{HarnessHome, AGENT_ARGS_ENV};
pub use narsor_shared::kubernetes_backend::{split_secret_key, KubernetesBackendConfig};
use narsor_shared::kubernetes_backend::{ResourcePair, TaskResourceSettings};

use narsor_controller_runtime::environment::{
    task_resources, ControllerKind, EnvironmentConfig, ResourceLimits, SecretLocator,
};
use narsor_model::domain::ResourceProfile;

/// What image a Kubernetes controller runs: one pushed to a registry, built
/// for the Pod user `run_as_user:run_as_group` (KTD2).
pub fn image_capability(config: &KubernetesBackendConfig) -> ImageCapability {
    ImageCapability::Registry {
        user: ImageUser {
            uid: config.run_as_user,
            gid: config.run_as_group,
        },
    }
}

/// What the Kubernetes controller assembles environments with, beside the
/// answer of the server: its task resources, its runtime bundle and the task
/// Secret every declared secret is a key of.
pub fn environment_config(config: &KubernetesBackendConfig) -> EnvironmentConfig {
    let profile = |settings: TaskResourceSettings| {
        ResourceProfile::new(settings.cpu_millicores, settings.memory_mib)
    };
    EnvironmentConfig {
        kind: ControllerKind::Images {
            resources: ResourceLimits {
                default: profile(config.default_task_resources.limits),
                max: profile(config.max_task_resources()),
            },
            runtime_bundle: config.runtime_bundle.clone(),
        },
        secret_locator: SecretLocator::InSecret(config.task_secret.clone()),
    }
}

/// Component label of a read-only runner's Pod.
pub const READER_COMPONENT: &str = "reader";

/// The `resources` of a container: `pair` as Kubernetes quantities. A Pod's
/// init containers get the same value as its main container.
pub(super) fn container_resources(pair: ResourcePair) -> Value {
    let quantities = |amount: TaskResourceSettings| {
        json!({
            "cpu": format!("{}m", amount.cpu_millicores),
            "memory": format!("{}Mi", amount.memory_mib),
        })
    };
    json!({ "requests": quantities(pair.requests), "limits": quantities(pair.limits) })
}

/// Where the task storage is mounted in the main container.
pub const TASK_MOUNT: &str = "/task";
/// Where the runtime bundle is materialized (R20).
pub const RUNTIME_MOUNT: &str = "/opt/narsor";
/// Where each tool package is materialized: `{TOOLS_MOUNT}/{tool}`.
pub const TOOLS_MOUNT: &str = "/opt/narsor-tools";
/// The read-only launch material: the runner credential.
pub const LAUNCH_MOUNT: &str = "/var/run/narsor/launch";
/// The read-only tool secrets, one file per reference name.
pub const SECRETS_MOUNT: &str = "/var/run/narsor/secrets";
/// Where the Claude profile Secret is mounted, read-only, as one directory:
/// every key a file named like the key. The runner brings Claude's
/// configuration directory in the private HOME up to date with it.
pub const CLAUDE_PROFILE_MOUNT: &str = "/var/run/narsor/claude-profile";
/// Where a bundle image carries its payload.
pub const BUNDLE_PAYLOAD: &str = "/narsor";
/// What every init container runs: copy the payload into its volume.
pub const INSTALL_COMMAND: [&str; 4] = ["cp", "-a", "/narsor/.", "/opt/narsor/"];
/// Name of the main container.
pub const RUNNER_CONTAINER: &str = "runner";
/// Controller ConfigMap holding the runner's [`AGENT_ARGS_ENV`] under the
/// key of the same name.
const RUNNER_ARGS_CONFIG_MAP: &str = "narsor-controller-config";
const RUNNER_ARGS_CONFIG_KEY: &str = AGENT_ARGS_ENV;
/// Key of the runner credential in the launch Secret: the runner fetches
/// the launch spec itself (R5).
pub const CREDENTIAL_KEY: &str = "credential";
/// Key of the filter credential in the launch Secret, present when the Pod
/// has the egress filter. Only the filter's volume projects it.
pub const REPORTER_CREDENTIAL_KEY: &str = "egress-reporter-credential";
/// The init container that sets the task's egress rules and ends.
pub const EGRESS_INIT_CONTAINER: &str = "egress-init";
/// The native sidecar that filters the task's egress.
pub const EGRESS_FILTER_CONTAINER: &str = "egress-filter";
/// The controller's environment variable with the `egress-init` image.
pub const EGRESS_INIT_IMAGE_ENV: &str = "NARSOR_EGRESS_INIT_IMAGE";
/// The controller's environment variable with the `egress-filter` image.
pub const EGRESS_FILTER_IMAGE_ENV: &str = "NARSOR_EGRESS_FILTER_IMAGE";
/// The program of both egress filter images.
pub const EGRESS_FILTER_PROGRAM: &str = "/opt/narsor/bin/narsor-egress-filter";
/// The `PATH` after the bundle directories: the conventional system
/// directories. Kubernetes cannot append to an image's own `PATH`, so the
/// main container's `PATH` is spelled out in full.
pub const SYSTEM_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Label and annotation domain.
pub const DOMAIN: &str = "narsor.dev";
/// Label: every object the adapter creates.
pub const MANAGED_BY: (&str, &str) = ("app.kubernetes.io/managed-by", "narsor");
/// Label: the hash of the task's resource key.
pub const TASK_LABEL: &str = "narsor.dev/task";
/// Label: `workload`, `storage` or `launch`.
pub const COMPONENT_LABEL: &str = "narsor.dev/component";
/// Label and annotation: the desired generation the Pod was launched at.
pub const GENERATION_KEY: &str = "narsor.dev/launch-generation";
/// Label and annotation: the lease epoch of the controller that launched it.
pub const EPOCH_KEY: &str = "narsor.dev/lease-epoch";
/// Label on a reader Pod: `reader`, its role beside the task's working Pod.
pub const ROLE_LABEL: &str = "narsor.dev/role";
/// Annotation on a reader Pod: what it is and when it goes, for a person
/// who lists the task's Pods (#325).
pub const ROLE_ANNOTATION: &str = "narsor.dev/role-description";
/// The text of [`ROLE_ANNOTATION`] on a reader Pod.
pub const READER_ROLE_DESCRIPTION: &str = "the read-only reader of the task: it serves reads of \
     the stopped task's storage and is removed after the reader idle time without reads \
     (server.slot_reader_idle_secs), or before the task starts work";
/// Annotation: the full task id (a label value cannot hold every task id).
pub const TASK_ID_ANNOTATION: &str = "narsor.dev/task-id";
/// Annotation: the resource key the names derive from.
pub const RESOURCE_KEY_ANNOTATION: &str = "narsor.dev/resource-key";
/// Annotation: the runner incarnation.
pub const INCARNATION_ANNOTATION: &str = "narsor.dev/incarnation";
/// Annotation: the pinned environment's identity (R21).
pub const ENVIRONMENT_ANNOTATION: &str = "narsor.dev/environment-identity";
/// Annotation: the launch spec's content digest, as the controller
/// recomputed it; the runner gets the same value (`--launch-digest`).
pub const SPEC_DIGEST_ANNOTATION: &str = "narsor.dev/launch-spec-digest";

/// Longest tool name; it becomes part of a volume and container name.
const MAX_TOOL_NAME: usize = 40;

/// One tool package to materialize.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolBundle {
    /// The tool's name (a DNS label).
    pub name: String,
    /// Its pinned image.
    pub image: String,
}

/// One file of the projected secrets volume.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SecretFile {
    /// The Secret in the backend's namespace.
    pub secret: String,
    /// Its key.
    pub key: String,
    /// The file name: the reference name the runner looks for.
    pub path: String,
}

/// A launch, validated: everything the Pod is built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    /// Validated launch identity copied from the typed spec.
    pub environment_identity: String,
    /// The spec's content digest, recomputed (not its `digest` field).
    pub spec_digest: String,
    /// The identity of the environment the controller assembled, for a
    /// spec that leaves it to the controller (`--environment-digest`);
    /// `None` for a spec the server assembled.
    pub environment_digest: Option<String>,
    /// The repository's pinned base image (`repo@sha256:…`).
    pub base_image: String,
    /// The pinned runtime bundle.
    pub runtime_bundle: String,
    /// Tool packages, by name.
    pub tools: Vec<ToolBundle>,
    /// Tool and clone credentials, by file.
    pub secrets: Vec<SecretFile>,
    /// What the task Pod requests and may use: the task's size is the limit,
    /// the request is the configured default request capped at it.
    pub resources: ResourcePair,
    /// The runner's SSH host key arguments (the forget command text and the
    /// recorded lines of the task's hosts), which the backend adds after
    /// [`plan`]; none by default.
    pub ssh_args: Vec<String>,
    /// The images of the egress filter, when the launch carries a filter
    /// credential; `None`: the Pod has no filter.
    pub egress_filter: Option<EgressFilterImages>,
}

/// The pinned images of the two egress filter containers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressFilterImages {
    /// The `egress-init` image.
    pub init: String,
    /// The `egress-filter` image.
    pub filter: String,
}

fn rejected(message: impl Into<String>) -> BackendError {
    BackendError::rejected(message)
}

/// Checks one pinned image: a digest and the `pinned` form of it. Which
/// registries an image may come from is the cluster's admission policy.
fn check_image(what: &str, image: &ResolvedImage) -> BackendResult<String> {
    let parsed = ImageReference::parse(&image.pinned)
        .map_err(|error| rejected(format!("{what}: {error}")))?;
    if parsed.digest.as_ref() != Some(&image.digest) || parsed.tag.is_some() {
        return Err(rejected(format!(
            "{what} '{}' is not pinned as 'repository@{}'",
            image.pinned, image.digest
        )));
    }
    Ok(image.pinned.clone())
}

/// The egress filter images of `config`, each refused when it is missing or
/// has no digest: with the filter on, a Pod never starts without it.
fn egress_filter_images(config: &KubernetesBackendConfig) -> BackendResult<EgressFilterImages> {
    let image = |env: &str, image: &Option<String>| match image.as_deref() {
        None | Some("") => Err(rejected(format!(
            "the egress filter is on, but the controller has no image for it: set {env} \
             (the chart sets it from the release's images)"
        ))),
        Some(reference) => match ImageSpec::pinned(reference).check() {
            Ok(_) => Ok(reference.to_string()),
            Err(_) => Err(rejected(format!(
                "{env} '{reference}' is not an image pinned by digest"
            ))),
        },
    };
    Ok(EgressFilterImages {
        init: image(EGRESS_INIT_IMAGE_ENV, &config.egress_init_image)?,
        filter: image(EGRESS_FILTER_IMAGE_ENV, &config.egress_filter_image)?,
    })
}

/// The base image a Pod pulls: the published reference
/// (`repository:tag@digest`) or the `pinned` form, either way carrying the
/// digest of `image`. A tag may stay; the digest pins the image.
fn check_base_image(image: &ResolvedImage) -> BackendResult<String> {
    let reference = image.pull_reference();
    let parsed = ImageReference::parse(reference)
        .map_err(|error| rejected(format!("base image: {error}")))?;
    if parsed.digest.as_ref() != Some(&image.digest) {
        return Err(rejected(format!(
            "base image '{reference}' is not pinned by the digest {}",
            image.digest
        )));
    }
    Ok(reference.to_string())
}

/// Validates a launch's structure — before any API call — and returns what
/// the Pod is built from, with the task resources and the task Secret of
/// `config`.
pub fn plan(
    launch: &WorkloadLaunch,
    config: &KubernetesBackendConfig,
) -> BackendResult<LaunchPlan> {
    let spec: TaskLaunchSpec = serde_json::from_value(launch.launch_spec.clone())
        .map_err(|error| rejected(format!("the launch spec is malformed: {error}")))?;
    let environment = spec
        .pinned_environment()
        .ok_or_else(|| rejected("the task's environment is not assembled yet"))?;
    if !environment.identity_is_valid() {
        return Err(rejected(
            "the launch spec's environment does not match its identity",
        ));
    }
    let base_image = environment.base_image.as_ref().ok_or_else(|| {
        rejected(
            "the task has no base image; a Kubernetes task runs in the published task image: \
             approve a catalogue with one (`narsor-cli catalog approve`), then run \
             `narsor-cli task refresh-env`",
        )
    })?;
    let base_image = check_base_image(base_image)?;
    let bundle = environment
        .runtime_bundle
        .as_ref()
        .ok_or_else(|| rejected("the task pins no Narsor runtime bundle"))?;
    let runtime_bundle = check_image("runtime bundle", bundle)?;
    let mut tools = Vec::new();
    for (name, image) in &environment.tools {
        if name.len() > MAX_TOOL_NAME || !names::is_dns_label(name) {
            return Err(rejected(format!(
                "tool name '{name}' must be a DNS label of at most {MAX_TOOL_NAME} characters"
            )));
        }
        tools.push(ToolBundle {
            name: name.clone(),
            image: check_image(&format!("tool '{name}'"), image)?,
        });
    }

    let controller_spec = spec.is_controller_environment();
    let environment_config = environment_config(config);
    let resources = if controller_spec {
        task_resources(&spec, &environment_config)
            .map_err(|problem| rejected(problem.to_string()))?
    } else {
        // R25: old-spec compatibility — remove when every task created
        // before Phase B is archived or refreshed; see
        // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
        spec.resources
    }
    .ok_or_else(|| rejected("the launch spec carries no resource profile"))?;
    let problems = resources.problems();
    if !problems.is_empty() {
        return Err(rejected(format!(
            "invalid resource profile: {}",
            problems.join("; ")
        )));
    }
    let limits = TaskResourceSettings {
        cpu_millicores: resources.cpu_millicores,
        memory_mib: resources.memory_mib,
    };

    let mut references: Vec<SecretReference> = environment.secrets.clone();
    // Every repository of the task is cloned by the same runner, each with
    // its own credential. A controller spec names it only: it is the key of
    // that name in the task Secret.
    references.extend(
        spec.workspace
            .git_identities()
            .filter_map(|git| git.credential.clone())
            .map(|credential| {
                // A spec the server assembled keeps the key it stored.
                // R25: old-spec compatibility — remove when every task created before
                // Phase B is archived or refreshed; see
                // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
                if !controller_spec {
                    return credential;
                }
                environment_config.secret_locator.reference(
                    &credential.name,
                    credential.tool,
                    credential.delivery,
                )
            }),
    );
    let mut secrets: BTreeMap<String, SecretFile> = BTreeMap::new();
    for reference in &references {
        if let Some(problem) = reference.delivery.problem() {
            return Err(rejected(format!("secret '{}': {problem}", reference.name)));
        }
        let plain = !reference.name.is_empty()
            && !reference.name.starts_with('.')
            && names::is_secret_key(&reference.name);
        if !plain {
            return Err(rejected(format!(
                "secret reference name '{}' cannot be a file name",
                reference.name
            )));
        }
        let (secret, key) = split_secret_key(&reference.key).ok_or_else(|| {
            rejected(format!(
                "secret '{}' key '{}' is not 'secret-name/key'",
                reference.name, reference.key
            ))
        })?;
        let file = SecretFile {
            secret: secret.to_string(),
            key: key.to_string(),
            path: reference.name.clone(),
        };
        match secrets.get(&reference.name) {
            Some(existing) if *existing != file => {
                return Err(rejected(format!(
                    "secret reference '{}' names two different values",
                    reference.name
                )))
            }
            _ => {
                secrets.insert(reference.name.clone(), file);
            }
        }
    }

    let url = &launch.control_plane_url;
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(rejected(format!(
            "control plane URL '{url}' is not http(s)"
        )));
    }
    let egress_filter = match launch.egress_reporter {
        Some(_) => Some(egress_filter_images(config)?),
        None => None,
    };

    Ok(LaunchPlan {
        environment_identity: environment.identity.clone(),
        spec_digest: spec.compute_digest(),
        environment_digest: spec.environment_pin().map(str::to_owned),
        base_image,
        runtime_bundle,
        tools,
        secrets: secrets.into_values().collect(),
        resources: ResourcePair {
            requests: config.task_requests(limits),
            limits,
        },
        ssh_args: Vec::new(),
        egress_filter,
    })
}

pub(super) fn pod_security(config: &KubernetesBackendConfig) -> Value {
    json!({
        "runAsNonRoot": true,
        "runAsUser": config.run_as_user,
        "runAsGroup": config.run_as_group,
        "fsGroup": config.fs_group,
        "fsGroupChangePolicy": "OnRootMismatch",
        "seccompProfile": { "type": "RuntimeDefault" },
    })
}

pub(super) fn container_security() -> Value {
    json!({
        "privileged": false,
        "allowPrivilegeEscalation": false,
        "runAsNonRoot": true,
        "capabilities": { "drop": ["ALL"] },
        "seccompProfile": { "type": "RuntimeDefault" },
    })
}

/// `egress-init`: root with `NET_ADMIN` only, the one container of the Pod
/// with an added capability. A non-root user cannot use an added
/// capability without privilege escalation, which stays off. The container
/// values win over the Pod's `runAsNonRoot` and `runAsUser`.
fn egress_init_security() -> Value {
    json!({
        "privileged": false,
        "allowPrivilegeEscalation": false,
        "runAsNonRoot": false,
        "runAsUser": 0,
        "capabilities": { "drop": ["ALL"], "add": ["NET_ADMIN"] },
        "seccompProfile": { "type": "RuntimeDefault" },
    })
}

/// `egress-filter`: its own UID, which the egress rules exempt, no
/// capability and a read-only root file system (it writes nothing).
fn egress_filter_security() -> Value {
    json!({
        "privileged": false,
        "allowPrivilegeEscalation": false,
        "runAsNonRoot": true,
        "runAsUser": EGRESS_FILTER_UID,
        "runAsGroup": EGRESS_FILTER_UID,
        "readOnlyRootFilesystem": true,
        "capabilities": { "drop": ["ALL"] },
        "seccompProfile": { "type": "RuntimeDefault" },
    })
}

/// `path` as its directory and its file name.
fn dir_and_file(path: &'static str) -> (&'static str, &'static str) {
    path.rsplit_once('/').expect("an absolute path")
}

/// The launch Secret volume of the runner: its own key only.
fn launch_volume(launch_secret: &str) -> Value {
    json!({
        "name": "narsor-launch",
        "secret": {
            "secretName": launch_secret,
            "defaultMode": 0o440,
            "items": [{ "key": CREDENTIAL_KEY, "path": CREDENTIAL_KEY }],
        },
    })
}

/// The two egress filter init containers, in their order, and the volumes
/// only the sidecar mounts: the allowlist ConfigMap and the reporter key of
/// `launch_secret`.
fn egress_filter_parts(
    config: &KubernetesBackendConfig,
    launch: &WorkloadLaunch,
    images: &EgressFilterImages,
    launch_secret: &str,
) -> (Vec<Value>, Vec<Value>) {
    let resources = container_resources(config.egress_filter_resources());
    let (allowlist_dir, allowlist_file) = dir_and_file(DEFAULT_ALLOWLIST_FILE);
    let (reporter_dir, reporter_file) = dir_and_file(DEFAULT_REPORTER_CREDENTIAL_FILE);
    let containers = vec![
        json!({
            "name": EGRESS_INIT_CONTAINER,
            "image": images.init,
            "command": [EGRESS_FILTER_PROGRAM, "init"],
            "resources": resources,
            "securityContext": egress_init_security(),
            "terminationMessagePolicy": "FallbackToLogsOnError",
        }),
        json!({
            "name": EGRESS_FILTER_CONTAINER,
            "image": images.filter,
            "command": [EGRESS_FILTER_PROGRAM, "run"],
            "restartPolicy": "Always",
            // Without a startup probe a native sidecar counts as started
            // when its process starts, before its listeners are bound.
            "startupProbe": {
                "exec": { "command": [EGRESS_FILTER_PROGRAM, "ready"] },
                "periodSeconds": 1,
                "timeoutSeconds": 2,
                "failureThreshold": 30,
            },
            "env": [
                { "name": TASK_ID_ENV, "value": launch.task_id.as_str() },
                { "name": CONTROL_PLANE_URL_ENV, "value": launch.control_plane_url },
                { "name": ALLOWLIST_FILE_ENV, "value": DEFAULT_ALLOWLIST_FILE },
                { "name": REPORTER_CREDENTIAL_FILE_ENV, "value": DEFAULT_REPORTER_CREDENTIAL_FILE },
            ],
            "volumeMounts": [
                { "name": "egress-allowlist", "mountPath": allowlist_dir, "readOnly": true },
                { "name": "egress-reporter", "mountPath": reporter_dir, "readOnly": true },
            ],
            "resources": resources,
            "securityContext": egress_filter_security(),
            "terminationMessagePolicy": "FallbackToLogsOnError",
        }),
    ];
    let volumes = vec![
        json!({
            "name": "egress-allowlist",
            "projected": { "sources": [{ "configMap": {
                "name": ALLOWLIST_CONFIG_MAP,
                "items": [{ "key": ALLOWLIST_FILE_KEY, "path": allowlist_file }],
            }}]},
        }),
        json!({
            "name": "egress-reporter",
            "secret": {
                "secretName": launch_secret,
                "defaultMode": 0o440,
                "items": [{ "key": REPORTER_CREDENTIAL_KEY, "path": reporter_file }],
            },
        }),
    ];
    (containers, volumes)
}

fn labels(task: &TaskResources, component: &str) -> serde_json::Map<String, Value> {
    let mut labels = serde_json::Map::new();
    labels.insert(MANAGED_BY.0.into(), MANAGED_BY.1.into());
    labels.insert(
        TASK_LABEL.into(),
        names::key_hash(&task.resource_key).into(),
    );
    labels.insert(COMPONENT_LABEL.into(), component.into());
    labels
}

fn task_annotations(task: &TaskResources) -> serde_json::Map<String, Value> {
    let mut annotations = serde_json::Map::new();
    annotations.insert(TASK_ID_ANNOTATION.into(), task.task_id.as_str().into());
    annotations.insert(
        RESOURCE_KEY_ANNOTATION.into(),
        task.resource_key.clone().into(),
    );
    annotations
}

/// The task storage claim.
pub fn pvc(config: &KubernetesBackendConfig, namespace: &str, task: &TaskResources) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "metadata": {
            "name": task.storage,
            "namespace": namespace,
            "labels": labels(task, "storage"),
            "annotations": task_annotations(task),
        },
        "spec": {
            "accessModes": ["ReadWriteOnce"],
            "storageClassName": config.storage_class,
            "resources": { "requests": { "storage": format!("{}Mi", config.storage_mib) } },
        },
    })
}

/// The `PATH` of the main container: the runtime bundle first, then each
/// tool package, then the system directories.
pub fn runner_path(plan: &LaunchPlan) -> String {
    let mut path = format!("{RUNTIME_MOUNT}/bin");
    for tool in &plan.tools {
        path.push_str(&format!(":{TOOLS_MOUNT}/{}/bin", tool.name));
    }
    path.push(':');
    path.push_str(SYSTEM_PATH);
    path
}

/// The task Pod of one launch.
pub fn pod(
    config: &KubernetesBackendConfig,
    namespace: &str,
    task: &TaskResources,
    launch: &WorkloadLaunch,
    plan: &LaunchPlan,
) -> Value {
    let launch_secret = names::launch_secret(&task.workload, &launch.incarnation);
    let resources = container_resources(plan.resources);

    let mut labels = labels(task, "workload");
    labels.insert(GENERATION_KEY.into(), launch.generation.to_string().into());
    labels.insert(EPOCH_KEY.into(), launch.lease_epoch.to_string().into());
    let mut annotations = task_annotations(task);
    annotations.insert(
        INCARNATION_ANNOTATION.into(),
        launch.incarnation.clone().into(),
    );
    annotations.insert(GENERATION_KEY.into(), launch.generation.to_string().into());
    annotations.insert(EPOCH_KEY.into(), launch.lease_epoch.to_string().into());
    annotations.insert(
        ENVIRONMENT_ANNOTATION.into(),
        plan.environment_identity.clone().into(),
    );
    annotations.insert(
        SPEC_DIGEST_ANNOTATION.into(),
        plan.spec_digest.clone().into(),
    );

    let mut init_containers = vec![json!({
        "name": "runtime-bundle",
        "image": plan.runtime_bundle,
        "command": INSTALL_COMMAND,
        "volumeMounts": [{ "name": "narsor-runtime", "mountPath": RUNTIME_MOUNT }],
        "resources": resources,
        "securityContext": container_security(),
    })];
    let mut volumes = vec![
        json!({ "name": "task-storage", "persistentVolumeClaim": { "claimName": task.storage } }),
        json!({ "name": "narsor-runtime", "emptyDir": {} }),
        launch_volume(&launch_secret),
    ];
    if let Some(images) = &plan.egress_filter {
        let (filter, filter_volumes) = egress_filter_parts(config, launch, images, &launch_secret);
        init_containers.splice(0..0, filter);
        volumes.extend(filter_volumes);
    }
    let mut mounts = vec![
        json!({ "name": "task-storage", "mountPath": TASK_MOUNT }),
        json!({ "name": "narsor-runtime", "mountPath": RUNTIME_MOUNT, "readOnly": true }),
        json!({ "name": "narsor-launch", "mountPath": LAUNCH_MOUNT, "readOnly": true }),
    ];
    for tool in &plan.tools {
        let volume = format!("tool-{}", tool.name);
        init_containers.push(json!({
            "name": volume,
            "image": tool.image,
            "command": INSTALL_COMMAND,
            "volumeMounts": [{ "name": volume, "mountPath": RUNTIME_MOUNT }],
            "resources": resources,
            "securityContext": container_security(),
        }));
        volumes.push(json!({ "name": volume, "emptyDir": {} }));
        mounts.push(json!({
            "name": volume,
            "mountPath": format!("{TOOLS_MOUNT}/{}", tool.name),
            "readOnly": true,
        }));
    }

    let mut args = vec![
        "--task-id".into(),
        launch.task_id.to_string(),
        "--task-storage".into(),
        TASK_MOUNT.into(),
        "--incarnation".into(),
        launch.incarnation.clone(),
        "--control-plane".into(),
        launch.control_plane_url.clone(),
        "--credential-file".into(),
        format!("{LAUNCH_MOUNT}/{CREDENTIAL_KEY}"),
        "--launch-digest".into(),
        plan.spec_digest.clone(),
    ];
    if let Some(digest) = &plan.environment_digest {
        args.push("--environment-digest".into());
        args.push(digest.clone());
    }
    if !plan.secrets.is_empty() {
        // One projected source per Secret, each listing only the approved
        // keys: nothing else of that Secret becomes visible.
        let mut by_secret: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        for file in &plan.secrets {
            // Optional: a key missing from the Secret does not keep the Pod
            // from starting; the runner checks every declared secret before
            // work and names the missing one.
            by_secret
                .entry(file.secret.as_str())
                .or_default()
                .push(json!({ "key": file.key, "path": file.path }));
        }
        let sources: Vec<Value> = by_secret
            .into_iter()
            .map(|(secret, items)| {
                json!({ "secret": { "name": secret, "items": items, "optional": true } })
            })
            .collect();
        volumes.push(json!({
            "name": "tool-secrets",
            "projected": { "defaultMode": 0o440, "sources": sources },
        }));
        mounts
            .push(json!({ "name": "tool-secrets", "mountPath": SECRETS_MOUNT, "readOnly": true }));
        args.push("--secrets-dir".into());
        args.push(SECRETS_MOUNT.into());
    }
    if let Some(secret) = &config.claude_profile_secret {
        volumes.push(json!({"name": "claude-profile", "secret": {
            "secretName": secret,
            "defaultMode": 0o440,
        }}));
        mounts.push(
            json!({"name": "claude-profile", "mountPath": CLAUDE_PROFILE_MOUNT, "readOnly": true}),
        );
    }
    // Always the private HOME on the task storage.
    let home = HarnessHome {
        claude_profile_source: config
            .claude_profile_secret
            .as_ref()
            .map(|_| CLAUDE_PROFILE_MOUNT.into()),
        ..HarnessHome::default()
    };
    args.extend(
        home.runner_args()
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned()),
    );
    // Host keys are public: they go as arguments, like the digests.
    args.extend(plan.ssh_args.iter().cloned());
    if launch.start.image_outdated {
        args.push("--image-outdated".into());
    }

    let mut pod = json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": task.workload,
            "namespace": namespace,
            "labels": labels,
            "annotations": annotations,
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
            "initContainers": init_containers,
            "containers": [{
                "name": RUNNER_CONTAINER,
                "image": plan.base_image,
                "command": [format!("{RUNTIME_MOUNT}/bin/narsor-runner")],
                "args": args,
                // HOME is the runner's to set (R17). Only the non-secret
                // agent-args setting may also come from the controller ConfigMap.
                "env": [
                    { "name": "PATH", "value": runner_path(plan) },
                    {
                        "name": AGENT_ARGS_ENV,
                        "valueFrom": { "configMapKeyRef": {
                            "name": RUNNER_ARGS_CONFIG_MAP,
                            "key": RUNNER_ARGS_CONFIG_KEY,
                            "optional": true,
                        }},
                    },
                ],
                "volumeMounts": mounts,
                "resources": resources,
                "securityContext": container_security(),
                "terminationMessagePolicy": "FallbackToLogsOnError",
            }],
            "volumes": volumes,
        },
    });
    component_copies::mount(
        &mut pod,
        launch.start.version.as_ref(),
        &launch.start.components,
    );
    pod
}

/// The read-only runner's Pod for one launch (D63).
///
/// What a working Pod is, less everything that is for work: no tool
/// packages, tool secrets or Claude profile, and a small resource request.
/// The task storage is mounted `readOnly` — on the claim and on the mount —
/// and the runner is told `--read-only`, which makes it open nothing for
/// writing; the mount is what holds even if it did.
///
/// No node is chosen here, as none is for the working Pod: the claim is
/// `ReadWriteOnce`, the reader never runs beside the workload Pod (the
/// controller removes one before creating the other), and the cluster
/// places the Pod where the volume can be attached.
pub fn reader_pod(
    config: &KubernetesBackendConfig,
    namespace: &str,
    task: &TaskResources,
    launch: &WorkloadLaunch,
    plan: &LaunchPlan,
) -> Value {
    let launch_secret = names::launch_secret(&task.reader, &launch.incarnation);
    let resources = container_resources(config.reader_resources());
    let mut labels = labels(task, READER_COMPONENT);
    labels.insert(GENERATION_KEY.into(), launch.generation.to_string().into());
    labels.insert(EPOCH_KEY.into(), launch.lease_epoch.to_string().into());
    labels.insert(ROLE_LABEL.into(), READER_COMPONENT.into());
    let mut annotations = task_annotations(task);
    annotations.insert(
        INCARNATION_ANNOTATION.into(),
        launch.incarnation.clone().into(),
    );
    annotations.insert(GENERATION_KEY.into(), launch.generation.to_string().into());
    annotations.insert(EPOCH_KEY.into(), launch.lease_epoch.to_string().into());
    annotations.insert(
        ENVIRONMENT_ANNOTATION.into(),
        plan.environment_identity.clone().into(),
    );
    annotations.insert(
        SPEC_DIGEST_ANNOTATION.into(),
        plan.spec_digest.clone().into(),
    );
    annotations.insert(ROLE_ANNOTATION.into(), READER_ROLE_DESCRIPTION.into());
    let args: Vec<String> = [
        "--task-id",
        launch.task_id.as_str(),
        "--task-storage",
        TASK_MOUNT,
        "--incarnation",
        launch.incarnation.as_str(),
        "--control-plane",
        launch.control_plane_url.as_str(),
        "--credential-file",
        &format!("{LAUNCH_MOUNT}/{CREDENTIAL_KEY}"),
        "--launch-digest",
        plan.spec_digest.as_str(),
        "--read-only",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();

    let mut init_containers = vec![json!({
        "name": "runtime-bundle",
        "image": plan.runtime_bundle,
        "command": INSTALL_COMMAND,
        "volumeMounts": [{ "name": "narsor-runtime", "mountPath": RUNTIME_MOUNT }],
        "resources": resources,
        "securityContext": container_security(),
    })];
    let mut volumes = vec![
        json!({
            "name": "task-storage",
            "persistentVolumeClaim": { "claimName": task.storage, "readOnly": true },
        }),
        json!({ "name": "narsor-runtime", "emptyDir": {} }),
        launch_volume(&launch_secret),
    ];
    if let Some(images) = &plan.egress_filter {
        let (filter, filter_volumes) = egress_filter_parts(config, launch, images, &launch_secret);
        init_containers.splice(0..0, filter);
        volumes.extend(filter_volumes);
    }

    json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": task.reader,
            "namespace": namespace,
            "labels": labels,
            "annotations": annotations,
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
            "initContainers": init_containers,
            "containers": [{
                "name": RUNNER_CONTAINER,
                "image": plan.base_image,
                "command": [format!("{RUNTIME_MOUNT}/bin/narsor-runner")],
                "args": args,
                "env": [{
                    "name": "PATH",
                    "value": format!("{RUNTIME_MOUNT}/bin:{SYSTEM_PATH}"),
                }],
                "volumeMounts": [
                    { "name": "task-storage", "mountPath": TASK_MOUNT, "readOnly": true },
                    { "name": "narsor-runtime", "mountPath": RUNTIME_MOUNT, "readOnly": true },
                    { "name": "narsor-launch", "mountPath": LAUNCH_MOUNT, "readOnly": true },
                ],
                "resources": resources,
                "securityContext": container_security(),
                "terminationMessagePolicy": "FallbackToLogsOnError",
            }],
            "volumes": volumes,
        },
    })
}

/// The launch Secret of one incarnation, owned by its Pod.
pub fn launch_secret(
    namespace: &str,
    task: &TaskResources,
    launch: &WorkloadLaunch,
    pod_uid: &str,
) -> BackendResult<Value> {
    launch_secret_of(namespace, task, &task.workload, launch, pod_uid)
}

/// The launch Secret of one incarnation of the Pod `pod_name` — the
/// workload's or the reader's — owned by that Pod: the runner credential,
/// and the filter credential when the launch carries one.
pub fn launch_secret_of(
    namespace: &str,
    task: &TaskResources,
    pod_name: &str,
    launch: &WorkloadLaunch,
    pod_uid: &str,
) -> BackendResult<Value> {
    let mut data = serde_json::Map::new();
    data.insert(CREDENTIAL_KEY.into(), launch.credential.expose().into());
    if let Some(reporter) = &launch.egress_reporter {
        data.insert(REPORTER_CREDENTIAL_KEY.into(), reporter.expose().into());
    }
    Ok(json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "type": "Opaque",
        "immutable": true,
        "metadata": {
            "name": names::launch_secret(pod_name, &launch.incarnation),
            "namespace": namespace,
            "labels": labels(task, "launch"),
            "annotations": { INCARNATION_ANNOTATION: launch.incarnation },
            "ownerReferences": [owner_reference(pod_name, pod_uid)],
        },
        "stringData": data,
    }))
}

/// The owner reference to the Pod `name`: Kubernetes deletes what carries
/// it together with that Pod.
pub(super) fn owner_reference(name: &str, uid: &str) -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "name": name,
        "uid": uid,
        "blockOwnerDeletion": false,
    })
}
