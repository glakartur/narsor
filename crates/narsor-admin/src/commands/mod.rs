//! The commands of `narsor-admin`.

use crate::cluster::{created_by_narsor_admin, Cluster};
use crate::config::NamespaceMode;
use crate::names::InstanceName;
use crate::Result;

pub mod add;
pub mod claim_code;
pub mod doctor;
pub mod list;
mod login_host;
pub mod remove;
pub mod status;
pub mod upgrade;

#[cfg(test)]
pub(crate) mod tests;

/// The names and namespace mode of `user`'s instance, from its registry
/// entry. An unregistered instance (an `add` that failed before it
/// registered) is in the default namespace, in `create` mode only when
/// narsor-admin created that namespace.
pub fn registered_instance(
    cluster: &dyn Cluster,
    user: &str,
) -> Result<(InstanceName, NamespaceMode)> {
    if let Some(entry) = cluster.registry()?.remove(user) {
        return Ok((
            InstanceName::in_namespace(user, &entry.namespace)?,
            entry.mode,
        ));
    }
    let name = InstanceName::new(user)?;
    let created_here = cluster
        .namespace_labels(&name.namespace)?
        .is_some_and(|labels| created_by_narsor_admin(&labels));
    let mode = if created_here {
        NamespaceMode::Create
    } else {
        NamespaceMode::Existing
    };
    Ok((name, mode))
}
