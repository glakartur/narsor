//! `instance list`: one row per registered instance.

use std::io::Write;

use narsor_protocol::api::OwnerMatch;
use narsor_protocol::internal::{BootstrapStatus, OwnerRuleStatus};

use super::login_host::{is_login_host, login_host};
use super::status::{fetch_bootstrap_status, fetch_sleep_status};
use crate::cluster::{Cluster, RegistryEntry};
use crate::config::AdminConfig;
use crate::names::InstanceName;
use crate::output::sanitize;
use crate::{AdminError, Result};

/// Prints the instances of the registry, sorted by user.
pub fn run(cluster: &dyn Cluster, config: &AdminConfig, out: &mut dyn Write) -> Result<()> {
    let mut rows = vec![[
        "USER",
        "NAMESPACE",
        "VERSION",
        "STATE",
        "CLAIMED",
        "NEXT-WAKE",
        "ACCEPTED",
    ]
    .map(str::to_string)];
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let login_host = login_host(cluster, config).unwrap_or_else(|error| {
        errors.push(format!("the login host of the gateway: {error}"));
        None
    });
    for (user, entry) in cluster.registry()? {
        if let Some(host) = login_host
            .as_deref()
            .filter(|host| is_login_host(config, &user, host))
        {
            warnings.push(format!(
                "Warning: the instance of {user} has the address of the gateway's login host \
                 {host}; neither works until one of them gets another name"
            ));
        }
        let (cells, row_errors) = row(cluster, &user, &entry);
        // Every cell may come from the instance's user.
        rows.push(cells.map(|cell| sanitize(&cell)));
        errors.extend(
            row_errors
                .into_iter()
                .map(|error| format!("{user}: {error}")),
        );
    }
    let mut widths = [0usize; 7];
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.len());
        }
    }
    for row in rows {
        let line: Vec<String> = row
            .iter()
            .zip(widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        writeln!(out, "{}", line.join("  ").trim_end())
            .map_err(|error| AdminError::Failed(error.to_string()))?;
    }
    for warning in &warnings {
        writeln!(out, "{}", sanitize(warning))
            .map_err(|error| AdminError::Failed(error.to_string()))?;
    }
    if errors.is_empty() {
        return Ok(());
    }
    for error in &errors {
        writeln!(out, "{}", sanitize(error))
            .map_err(|error| AdminError::Failed(error.to_string()))?;
    }
    Err(AdminError::Failed(format!(
        "{} error(s) while reading the instances; the cells shown as ? are unknown",
        errors.len()
    )))
}

/// One instance's row, and the errors of the cells shown as `?`.
fn row(cluster: &dyn Cluster, user: &str, entry: &RegistryEntry) -> ([String; 7], Vec<String>) {
    let namespace = entry.namespace.as_str();
    let unknown = || "?".to_string();
    let mut errors = Vec::new();
    let name = InstanceName {
        user: user.to_string(),
        namespace: namespace.to_string(),
        release: InstanceName::new(user).map_or_else(|_| namespace.to_string(), |n| n.release),
    };
    let version = match cluster.release(&name.release) {
        Ok(release) => release
            .map(|release| {
                release
                    .description
                    .strip_prefix("narsor ")
                    .unwrap_or(&release.description)
                    .to_string()
            })
            .unwrap_or_else(|| "-".to_string()),
        Err(error) => {
            errors.push(error.to_string());
            unknown()
        }
    };
    let asleep = match cluster.deployment(namespace, "narsor-server") {
        Ok(deployment) => Some(deployment.is_some_and(|deployment| deployment.replicas == 0)),
        Err(error) => {
            errors.push(error.to_string());
            None
        }
    };
    let (state, claimed, next_wake) = match asleep {
        None => (unknown(), unknown(), unknown()),
        Some(true) => {
            // An unclaimed instance never sleeps.
            let wake = match cluster.gateway_state(namespace) {
                Ok(state) => state
                    .get("wake-at")
                    .cloned()
                    .unwrap_or_else(|| "-".to_string()),
                Err(error) => {
                    errors.push(error.to_string());
                    unknown()
                }
            };
            ("asleep".to_string(), "yes".to_string(), wake)
        }
        Some(false) => {
            let sleep = fetch_sleep_status(cluster, &name);
            let state = match &sleep {
                Ok(Some(status)) => status["state"].as_str().unwrap_or("unknown").to_string(),
                Ok(None) => "awake".to_string(),
                Err(_) => "unknown".to_string(),
            };
            let next_wake = match &sleep {
                Ok(Some(status)) if status["state"] == "idle" => {
                    status["until"].as_str().unwrap_or("-").to_string()
                }
                _ => "-".to_string(),
            };
            let claimed = match fetch_bootstrap_status(cluster, &name) {
                Ok(Some(status)) => claimed_cell(&status),
                _ => "?",
            };
            (state, claimed.to_string(), next_wake)
        }
    };
    (
        [
            user.to_string(),
            namespace.to_string(),
            version,
            state,
            claimed,
            next_wake,
            accepted_cell(entry),
        ],
        errors,
    )
}

/// The CLAIMED cell: `not yet bound` only for a first-binding owner rule
/// no token has matched yet; an every-request rule always has an owner.
fn claimed_cell(status: &BootstrapStatus) -> &'static str {
    match status.owner_rule {
        Some(OwnerRuleStatus {
            r#match: OwnerMatch::FirstBinding,
            bound: false,
        }) => "not yet bound",
        Some(_) => "yes",
        None if status.claimed => "yes",
        None => "no",
    }
}

/// The hardening outcomes the operator accepted, each with the accepted
/// state, `-` for none.
fn accepted_cell(entry: &RegistryEntry) -> String {
    if entry.accepted.is_empty() {
        return "-".to_string();
    }
    let accepted: Vec<String> = entry
        .accepted
        .iter()
        .map(|(outcome, acceptance)| format!("{outcome}:{}", acceptance.state.name()))
        .collect();
    accepted.join(",")
}
