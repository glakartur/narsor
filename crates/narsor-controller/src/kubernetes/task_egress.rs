//! The task egress allowlist in the cluster: one mutable ConfigMap per
//! namespace, [`ALLOWLIST_CONFIG_MAP`], with the file
//! [`TaskEgressAllowlistFile`] under [`ALLOWLIST_FILE_KEY`].
//!
//! Only the `egress-filter` container of a task Pod mounts it, as a
//! projected volume without `subPath`, so the kubelet refreshes the file in
//! running Pods and a change reaches them without a restart. A ConfigMap
//! named after its content (as the component files are) would need a new
//! Pod spec for every change.
//!
//! The controller's Role lets it create ConfigMaps, and read and change
//! only this one by its name. The ConfigMap has no owner reference: it
//! belongs to the instance, not to a task.

use std::sync::PoisonError;

use reqwest::Url;
use serde_json::{json, Value};

use narsor_controller_runtime::backend::{BackendError, BackendResult};
use narsor_model::domain::task_egress::{
    EgressEntry, EgressServerEndpoint, TaskEgressAllowlistFile, ALLOWLIST_CONFIG_MAP,
    ALLOWLIST_FILE_KEY,
};
use narsor_protocol::controller::ControllerTaskEgress;

use super::client::Created;
use super::manifest::{COMPONENT_LABEL, MANAGED_BY};
use super::KubernetesBackend;

/// The component label of the ConfigMap.
pub const COMPONENT: &str = "task-egress-allowlist";

/// The Narsor server that a task can always reach: the host and the port
/// of `control_plane_url`, the URL handed to runners.
pub fn server_endpoint(control_plane_url: &str) -> Result<EgressServerEndpoint, String> {
    let url = Url::parse(control_plane_url)
        .map_err(|error| format!("the control-plane URL '{control_plane_url}': {error}"))?;
    match (url.host_str(), url.port_or_known_default()) {
        (Some(host), Some(port)) => Ok(EgressServerEndpoint {
            host: host.to_string(),
            port,
        }),
        _ => Err(format!(
            "the control-plane URL '{control_plane_url}' names no host and port"
        )),
    }
}

/// The file of `allowlist`, with the server of `control_plane_url`.
fn allowlist_file(
    allowlist: &ControllerTaskEgress,
    control_plane_url: &str,
) -> Result<TaskEgressAllowlistFile, String> {
    let entries = allowlist
        .entries
        .iter()
        .cloned()
        .map(EgressEntry::try_from)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|problem| format!("the task egress allowlist has an invalid entry: {problem}"))?;
    Ok(TaskEgressAllowlistFile {
        revision: allowlist.revision.clone(),
        entries,
        server: server_endpoint(control_plane_url)?,
    })
}

fn config_map(namespace: &str, file: &TaskEgressAllowlistFile) -> Value {
    let text = serde_json::to_string(file).expect("the allowlist file serializes");
    json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {
            "name": ALLOWLIST_CONFIG_MAP,
            "namespace": namespace,
            "labels": { MANAGED_BY.0: MANAGED_BY.1, COMPONENT_LABEL: COMPONENT },
        },
        "data": { ALLOWLIST_FILE_KEY: text },
    })
}

impl KubernetesBackend {
    /// Makes the ConfigMap hold `allowlist`: creates it when it is absent,
    /// else replaces it when its file differs. A write that another one
    /// overtook fails and is tried again by the caller.
    pub(super) async fn write_task_egress_allowlist(
        &self,
        allowlist: &ControllerTaskEgress,
        control_plane_url: &str,
    ) -> BackendResult<()> {
        let file = allowlist_file(allowlist, control_plane_url).map_err(BackendError::rejected)?;
        let mut object = config_map(self.client.namespace(), &file);
        let path = self
            .client
            .core_path("configmaps", Some(ALLOWLIST_CONFIG_MAP));
        match self.client.get(&path).await? {
            None => {
                let collection = self.client.core_path("configmaps", None);
                if let Created::AlreadyExists = self.client.create(&collection, &object).await? {
                    return Err(BackendError::transient(format!(
                        "ConfigMap '{ALLOWLIST_CONFIG_MAP}' appeared during its creation"
                    )));
                }
            }
            Some(current) if current["data"] == object["data"] => {}
            Some(current) => {
                // Refused when the ConfigMap changed since it was read.
                object["metadata"]["resourceVersion"] =
                    current["metadata"]["resourceVersion"].clone();
                self.client.replace(&path, &object).await?;
            }
        }
        *self
            .task_egress
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(file);
        Ok(())
    }

    /// Makes sure that the ConfigMap exists before a Pod with the egress
    /// filter is created: a Pod whose projected ConfigMap is missing does
    /// not start. A missing one is created with the allowlist written last,
    /// or, before the first write, with no entry (the filter then lets the
    /// task reach only the server of `control_plane_url`) until the next
    /// heartbeat writes the list. One that exists is left as it is.
    pub async fn ensure_task_egress_allowlist(&self, control_plane_url: &str) -> BackendResult<()> {
        let written = self
            .task_egress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let file = match written {
            Some(file) => file,
            None => allowlist_file(&ControllerTaskEgress::default(), control_plane_url)
                .map_err(BackendError::rejected)?,
        };
        let collection = self.client.core_path("configmaps", None);
        let object = config_map(self.client.namespace(), &file);
        match self.client.create(&collection, &object).await? {
            Created::Created(_) | Created::AlreadyExists => Ok(()),
        }
    }
}
