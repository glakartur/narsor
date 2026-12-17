//! `instance claim-code`: the claim code of an unclaimed instance.

use std::io::Write;

use super::registered_instance;
use super::status::fetch_bootstrap_status;
use crate::cluster::Cluster;
use crate::output::sanitize;
use crate::{AdminError, Result};

/// Prints `user`'s claim code, or that it is claimed. An asleep instance
/// is claimed: an unclaimed instance never sleeps.
pub fn run(cluster: &dyn Cluster, user: &str, out: &mut dyn Write) -> Result<()> {
    let (name, _) = registered_instance(cluster, user)?;
    let status = fetch_bootstrap_status(cluster, &name)?;
    if status
        .as_ref()
        .is_some_and(|status| status.owner_rule.is_some())
    {
        return writeln!(
            out,
            "{user}'s instance has an owner rule; there is no claim code"
        )
        .map_err(|error| AdminError::Failed(error.to_string()));
    }
    let code = status
        .filter(|status| !status.claimed)
        .and_then(|status| status.claim_code);
    match code {
        Some(code) => writeln!(out, "{}", sanitize(&code)),
        None => writeln!(
            out,
            "{user} has claimed the instance; no claim code is left"
        ),
    }
    .map_err(|error| AdminError::Failed(error.to_string()))
}
