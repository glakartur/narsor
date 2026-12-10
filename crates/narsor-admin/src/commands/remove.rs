//! `instance remove`: delete a user's instance and all its data.

use std::io::{BufRead, Write};

use crate::cluster::Cluster;
use crate::names::InstanceName;
use crate::output::sanitize;
use crate::{AdminError, Result};

/// Removes `user`'s instance after the administrator typed the user name
/// (or passed `--yes`). Without a terminal, `--yes` is required. Each step
/// is skipped when its object is already gone, so a rerun finishes a half
/// removal.
pub fn run(
    cluster: &dyn Cluster,
    user: &str,
    yes: bool,
    interactive: bool,
    confirm: &mut dyn BufRead,
    out: &mut dyn Write,
) -> Result<()> {
    let name = InstanceName::new(user)?;
    let write = |error: std::io::Error| AdminError::Failed(error.to_string());
    let data = cluster.data_summary(&name.namespace)?;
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
    // First, so the gateway stops routing to the instance.
    if cluster.registry()?.contains_key(user) {
        cluster.registry_remove(user)?;
    }
    if cluster.release(&name.release)?.is_some() {
        cluster.helm_uninstall(&name.release)?;
    }
    cluster.delete_namespace(&name.namespace)?;
    writeln!(out, "Removed {}.", name.namespace).map_err(write)?;
    Ok(())
}
