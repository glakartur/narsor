//! The task Pod as the controller generates it, for `doctor`'s dry-runs.
//!
//! Origin: `pod` in `crates/narsor-controller/src/kubernetes/manifest.rs`
//! and `mount` in `component_copies.rs` beside it. Only what admission rules
//! and quotas look at is kept: the labels, the service account, the Pod and
//! container security contexts, the resources and the volume of the component
//! files. Keep these in step with the controller. A forbidden variant
//! changes only its forbidden field, so a refusal of the variant after the
//! unchanged Pod was accepted proves the admission rule.

use std::collections::BTreeMap;

use narsor_shared::kubernetes_backend::KubernetesBackendConfig;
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

/// A working task Pod named `name`, running `image` with `size`.
pub fn task_pod(
    name: &str,
    namespace: &str,
    backend: &KubernetesBackendConfig,
    image: &str,
    size: TaskSize,
) -> Value {
    let amount = json!({
        "cpu": format!("{}m", size.cpu_millicores),
        "memory": format!("{}Mi", size.memory_mib),
    });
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
            ],
        },
    })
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
