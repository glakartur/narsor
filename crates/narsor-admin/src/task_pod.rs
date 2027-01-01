//! The task Pod as the controller generates it, for `doctor`'s dry-runs.
//!
//! Origin: `pod` and `egress_filter_parts` in
//! `crates/narsor-controller/src/kubernetes/manifest.rs` and `mount` in
//! `component_copies.rs` beside it. Only what admission rules and quotas look
//! at is kept: the labels, the service account, the Pod and container
//! security contexts, the resources, the volume of the component files and
//! the two egress filter init containers (with the pinned command of
//! `egress-init`) with the allowlist volume. Keep
//! these in step with the controller. A forbidden variant
//! changes only its forbidden field, so a refusal of the variant after the
//! unchanged Pod was accepted proves the admission rule.

use std::collections::BTreeMap;

use narsor_shared::kubernetes_backend::{
    KubernetesBackendConfig, ResourcePair, TaskResourceSettings, EGRESS_FILTER_UID,
};
use serde_json::{json, Value};

/// The size of one task: its requests, which equal its limits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaskSize {
    /// CPU, in millicores.
    pub cpu_millicores: u64,
    /// Memory, in MiB.
    pub memory_mib: u64,
}

/// The ConfigMap of the component files. It does not exist: the API server
/// does not look for it in a dry-run, and an admission rule sees its name.
const COMPONENT_FILES: &str = "narsor-component-00000000000000000000000000000000";

/// The init container that sets the task's egress rules, the one container
/// that may add a capability.
const EGRESS_INIT: &str = "egress-init";
/// The exact command of `egress-init`; the admission rules pin it.
const EGRESS_INIT_COMMAND: [&str; 2] = ["/opt/narsor/bin/narsor-egress-filter", "init"];
/// The native sidecar that filters the task's egress.
const EGRESS_FILTER: &str = "egress-filter";
/// The ConfigMap of the task egress allowlist, which only the sidecar mounts.
const ALLOWLIST_CONFIG_MAP: &str = "narsor-task-egress-allowlist";

/// The pinned images of the two egress filter containers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressFilterImages {
    /// The `egress-init` image.
    pub init: String,
    /// The `egress-filter` image.
    pub filter: String,
}

/// The labels of a working task Pod; the egress NetworkPolicy and the
/// admission rules select task Pods by them.
pub fn task_pod_labels() -> BTreeMap<String, String> {
    [
        ("app.kubernetes.io/managed-by", "narsor"),
        ("narsor.dev/component", "workload"),
        ("narsor.dev/task", "doctor"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value.to_string()))
    .collect()
}

/// A working task Pod named `name`, running `image` with `size`, with the
/// egress filter of `filter`.
pub fn task_pod(
    name: &str,
    namespace: &str,
    backend: &KubernetesBackendConfig,
    image: &str,
    size: TaskSize,
    filter: &EgressFilterImages,
) -> Value {
    let amount = json!({
        "cpu": format!("{}m", size.cpu_millicores),
        "memory": format!("{}Mi", size.memory_mib),
    });
    let filter_resources = resources(backend.egress_filter_resources());
    json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": name,
            "namespace": namespace,
            "labels": task_pod_labels(),
        },
        "spec": {
            "restartPolicy": "Never",
            "serviceAccountName": backend.workload_service_account,
            "automountServiceAccountToken": false,
            "enableServiceLinks": false,
            "hostNetwork": false,
            "hostPID": false,
            "hostIPC": false,
            "securityContext": {
                "runAsNonRoot": true,
                "runAsUser": backend.run_as_user,
                "runAsGroup": backend.run_as_group,
                "fsGroup": backend.fs_group,
                "fsGroupChangePolicy": "OnRootMismatch",
                "seccompProfile": { "type": "RuntimeDefault" },
            },
            "initContainers": [
                {
                    "name": EGRESS_INIT,
                    "image": filter.init,
                    "command": EGRESS_INIT_COMMAND,
                    "resources": filter_resources,
                    "securityContext": {
                        "privileged": false,
                        "allowPrivilegeEscalation": false,
                        "runAsNonRoot": false,
                        "runAsUser": 0,
                        "capabilities": { "drop": ["ALL"], "add": ["NET_ADMIN"] },
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                },
                {
                    "name": EGRESS_FILTER,
                    "image": filter.filter,
                    "restartPolicy": "Always",
                    "resources": filter_resources,
                    "securityContext": {
                        "privileged": false,
                        "allowPrivilegeEscalation": false,
                        "runAsNonRoot": true,
                        "runAsUser": EGRESS_FILTER_UID,
                        "runAsGroup": EGRESS_FILTER_UID,
                        "readOnlyRootFilesystem": true,
                        "capabilities": { "drop": ["ALL"] },
                        "seccompProfile": { "type": "RuntimeDefault" },
                    },
                    "volumeMounts": [{
                        "name": "egress-allowlist",
                        "mountPath": "/etc/narsor/egress",
                        "readOnly": true,
                    }],
                },
            ],
            "containers": [{
                "name": "runner",
                "image": image,
                "resources": { "requests": amount, "limits": amount },
                "securityContext": {
                    "privileged": false,
                    "allowPrivilegeEscalation": false,
                    "runAsNonRoot": true,
                    "capabilities": { "drop": ["ALL"] },
                    "seccompProfile": { "type": "RuntimeDefault" },
                },
                "volumeMounts": [
                    { "name": "narsor-runtime", "mountPath": "/opt/narsor" },
                    {
                        "name": "component-files",
                        "mountPath": "/var/run/narsor/components",
                        "readOnly": true,
                    },
                ],
            }],
            "volumes": [
                { "name": "narsor-runtime", "emptyDir": {} },
                {
                    "name": "component-files",
                    "projected": {
                        "defaultMode": 0o440,
                        "sources": [{ "configMap": {
                            "name": COMPONENT_FILES,
                            "items": [{ "key": "manifest", "path": "0/component.json" }],
                        }}],
                    },
                },
                {
                    "name": "egress-allowlist",
                    "projected": { "sources": [{ "configMap": {
                        "name": ALLOWLIST_CONFIG_MAP,
                        "items": [{ "key": "allowlist.json", "path": "allowlist.json" }],
                    }}]},
                },
            ],
        },
    })
}

/// The requests and limits of a container.
fn resources(pair: ResourcePair) -> Value {
    let quantities = |amount: TaskResourceSettings| {
        json!({
            "cpu": format!("{}m", amount.cpu_millicores),
            "memory": format!("{}Mi", amount.memory_mib),
        })
    };
    json!({ "requests": quantities(pair.requests), "limits": quantities(pair.limits) })
}

/// `pod` with a privileged container. The API refuses a privileged
/// container that forbids privilege escalation, so that goes too.
pub fn privileged(mut pod: Value) -> Value {
    let security = &mut pod["spec"]["containers"][0]["securityContext"];
    security["privileged"] = json!(true);
    security["allowPrivilegeEscalation"] = json!(true);
    pod
}

/// `pod` with a volume of the node's root file system.
pub fn with_host_path(mut pod: Value) -> Value {
    if let Some(volumes) = pod["spec"]["volumes"].as_array_mut() {
        volumes.push(json!({ "name": "host", "hostPath": { "path": "/" } }));
    }
    pod
}

/// `pod` whose `runner` container adds `NET_ADMIN`, which only
/// `egress-init` may add.
pub fn with_net_admin(mut pod: Value) -> Value {
    pod["spec"]["containers"][0]["securityContext"]["capabilities"]["add"] = json!(["NET_ADMIN"]);
    pod
}

/// `pod` as the controller makes it with the egress filter off: without the
/// two filter init containers and the allowlist volume.
pub fn without_filter(mut pod: Value) -> Value {
    let spec = &mut pod["spec"];
    if let Some(spec) = spec.as_object_mut() {
        spec.remove("initContainers");
    }
    if let Some(volumes) = spec["volumes"].as_array_mut() {
        volumes.retain(|volume| volume["name"] != "egress-allowlist");
    }
    pod
}
