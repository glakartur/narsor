//! `instance list`: one row per registered instance.

use std::io::Write;

use super::status::{fetch_bootstrap_status, fetch_sleep_status};
use crate::cluster::Cluster;
use crate::names::InstanceName;
use crate::output::sanitize;
use crate::{AdminError, Result};

/// Prints the instances of the registry, sorted by user.
pub fn run(cluster: &dyn Cluster, out: &mut dyn Write) -> Result<()> {
    let mut rows = vec![[
        "USER",
        "NAMESPACE",
        "VERSION",
        "STATE",
        "CLAIMED",
        "NEXT-WAKE",
    ]
    .map(str::to_string)];
    for (user, namespace) in cluster.registry()? {
        // Every cell may come from the instance's user.
        rows.push(row(cluster, &user, &namespace)?.map(|cell| sanitize(&cell)));
    }
    let mut widths = [0usize; 6];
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
    Ok(())
}

fn row(cluster: &dyn Cluster, user: &str, namespace: &str) -> Result<[String; 6]> {
    let name = InstanceName {
        user: user.to_string(),
        namespace: namespace.to_string(),
        release: InstanceName::new(user).map_or_else(|_| namespace.to_string(), |n| n.release),
    };
    let version = cluster
        .release(&name.release)?
        .map(|release| {
            release
                .description
                .strip_prefix("narsor ")
                .unwrap_or(&release.description)
                .to_string()
        })
        .unwrap_or_else(|| "-".to_string());
    let asleep = cluster
        .deployment(namespace, "narsor-server")?
        .is_some_and(|deployment| deployment.replicas == 0);
    let (state, claimed, next_wake) = if asleep {
        // An unclaimed instance never sleeps.
        let wake = cluster
            .gateway_state(namespace)?
            .get("wake-at")
            .cloned()
            .unwrap_or_else(|| "-".to_string());
        ("asleep".to_string(), "yes".to_string(), wake)
    } else {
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
            Ok(Some(status)) if status.claimed => "yes",
            Ok(Some(_)) => "no",
            _ => "?",
        };
        (state, claimed.to_string(), next_wake)
    };
    Ok([
        user.to_string(),
        namespace.to_string(),
        version,
        state,
        claimed,
        next_wake,
    ])
}
