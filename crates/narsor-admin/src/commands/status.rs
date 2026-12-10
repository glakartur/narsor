//! The internal status routes of an instance, through the gateway secret.

use narsor_protocol::internal::BootstrapStatus;

use crate::cluster::Cluster;
use crate::names::InstanceName;
use crate::{AdminError, Result};

/// The Secret with the instance's gateway secret (key `secret`).
pub const GATEWAY_SECRET: &str = "narsor-gateway-secret";
/// The bootstrap status route.
pub const BOOTSTRAP_STATUS_PATH: &str = "/internal/v1/bootstrap-status";
/// The sleep status route (plan F).
pub const SLEEP_STATUS_PATH: &str = "/internal/v1/sleep-status";

fn bearer(cluster: &dyn Cluster, name: &InstanceName) -> Result<String> {
    cluster
        .read_secret(&name.namespace, GATEWAY_SECRET, "secret")?
        .ok_or_else(|| {
            AdminError::Failed(format!(
                "the Secret {GATEWAY_SECRET} in {} is missing; rerun `narsor-admin instance add {}`",
                name.namespace, name.user
            ))
        })
}

/// The instance's bootstrap status; `None` when its server has no ready
/// endpoint (asleep or starting).
pub fn fetch_bootstrap_status(
    cluster: &dyn Cluster,
    name: &InstanceName,
) -> Result<Option<BootstrapStatus>> {
    let bearer = bearer(cluster, name)?;
    match cluster.internal_get(&name.namespace, BOOTSTRAP_STATUS_PATH, &bearer)? {
        None => Ok(None),
        Some((200, body)) => serde_json::from_str(&body).map(Some).map_err(|error| {
            AdminError::Failed(format!(
                "{BOOTSTRAP_STATUS_PATH} of {}: {error}",
                name.namespace
            ))
        }),
        Some((status, _)) => Err(AdminError::Failed(format!(
            "{BOOTSTRAP_STATUS_PATH} of {} answered {status}",
            name.namespace
        ))),
    }
}

/// The instance's sleep status (plan F); `None` before plan F (404) or
/// without a ready endpoint.
pub fn fetch_sleep_status(
    cluster: &dyn Cluster,
    name: &InstanceName,
) -> Result<Option<serde_json::Value>> {
    let bearer = bearer(cluster, name)?;
    match cluster.internal_get(&name.namespace, SLEEP_STATUS_PATH, &bearer)? {
        None | Some((404, _)) => Ok(None),
        Some((200, body)) => serde_json::from_str(&body).map(Some).map_err(|error| {
            AdminError::Failed(format!(
                "{SLEEP_STATUS_PATH} of {}: {error}",
                name.namespace
            ))
        }),
        Some((status, _)) => Err(AdminError::Failed(format!(
            "{SLEEP_STATUS_PATH} of {} answered {status}",
            name.namespace
        ))),
    }
}
