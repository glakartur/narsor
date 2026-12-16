//! `instance remove`: delete a user's instance and all its data.

use std::io::{BufRead, Write};

use super::registered_instance;
use crate::cluster::Cluster;
use crate::config::NamespaceMode;
use crate::output::sanitize;
use crate::{AdminError, Result};

/// Removes `user`'s instance after the administrator typed the user name
/// (or passed `--yes`). Without a terminal, `--yes` is required. A
/// namespace narsor-admin created is deleted with everything in it; in a
/// namespace the platform owns, only the release, Narsor's task Pods,
/// `doctor`'s probe Pods and task Secrets, the Secrets narsor-admin created and Narsor's PVCs are
/// deleted. Each step is skipped when its object is already gone, and the
/// registry entry goes last, so a rerun finishes a half removal.
pub fn run(
    cluster: &dyn Cluster,
    user: &str,
    yes: bool,
    interactive: bool,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<()> {
    let (name, mode) = registered_instance(cluster, user)?;
    let write = |error: std::io::Error| AdminError::Failed(error.to_string());
    let (data, pvcs) = match mode {
        NamespaceMode::Create => (cluster.data_summary(&name.namespace)?, Vec::new()),
        NamespaceMode::Existing => {
            let pvcs = cluster.narsor_pvcs(&name.namespace)?;
            let data = pvcs
                .iter()
                .map(|pvc| format!("PVC {} ({})", pvc.name, pvc.size))
                .collect();
            (data, pvcs.into_iter().map(|pvc| pvc.name).collect())
        }
    };
    writeln!(out, "Removing {} deletes its data:", name.namespace).map_err(write)?;
    for item in &data {
        writeln!(out, "  {}", sanitize(item)).map_err(write)?;
    }
    if !yes {
        if !interactive {
            return Err(AdminError::Invalid(
                "stdin is not a terminal: pass --yes to remove the instance".to_string(),
            ));
        }
        write!(out, "Type the user name to confirm: ").map_err(write)?;
        out.flush().map_err(write)?;
        let mut answer = String::new();
        confirm.read_line(&mut answer).map_err(write)?;
        if answer.trim() != user {
            return Err(AdminError::Failed(
                "the name does not match; nothing was removed".to_string(),
            ));
        }
    }
    if cluster.release(&name.release)?.is_some() {
        cluster.helm_uninstall(&name.release)?;
    }
    match mode {
        NamespaceMode::Create => cluster.delete_namespace(&name.namespace)?,
        NamespaceMode::Existing => {
            // The Pods go first: a PVC in use is not deleted until they do.
            cluster.delete_task_objects(&name.namespace)?;
            cluster.delete_probe_pods(&name.namespace)?;
            cluster.delete_created_secrets(&name.namespace)?;
            cluster.delete_pvcs(&name.namespace, &pvcs)?;
        }
    }
    if cluster.registry()?.contains_key(user) {
        cluster.registry_remove(user)?;
    }
    match mode {
        NamespaceMode::Create => writeln!(out, "Removed {}.", name.namespace),
        NamespaceMode::Existing => writeln!(
            out,
            "Removed {} from {}; the namespace stays.",
            name.release, name.namespace
        ),
    }
    .map_err(write)?;
    Ok(())
}
