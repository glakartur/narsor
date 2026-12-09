//! `instance add`: install a user's instance and hand out its claim code.

use std::collections::BTreeMap;
use std::io::Write;
use std::time::{Duration, Instant};

use narsor_protocol::internal::{BootstrapState, BootstrapStatus};

use super::status::{fetch_bootstrap_status, GATEWAY_SECRET};
use crate::cluster::{Cluster, CREATED_BY, CREATED_BY_LABEL};
use crate::config::AdminConfig;
use crate::images::ImageSet;
use crate::names::InstanceName;
use crate::output::sanitize;
use crate::secrets::{bootstrap_code, gateway_secret};
use crate::values::{instance_values, Subject, BOOTSTRAP_SECRET};
use crate::{AdminError, Result};

/// How often the controller's state is read while waiting.
const POLL: Duration = Duration::from_secs(2);

/// Installs `user`'s instance and prints its URL and claim code.
///
/// A rerun after a failure continues: the Namespace, the Secrets and the
/// admission parameters it already made are kept, so the bootstrap code
/// stays the one the server registers.
pub fn run(
    cluster: &dyn Cluster,
    config: &AdminConfig,
    user: &str,
    subjects: &[Subject],
    images: &ImageSet,
    adopt: bool,
    out: &mut dyn Write,
) -> Result<()> {
    let name = InstanceName::new(user)?;
    let installed = cluster
        .release(&name.release)?
        .is_some_and(|release| release.status == "deployed");
    if let Some(other) = cluster
        .registry()?
        .get(user)
        .filter(|namespace| **namespace != name.namespace)
    {
        return Err(AdminError::Invalid(format!(
            "the registry maps {user} to the namespace {other}, not {}",
            name.namespace
        )));
    }

    let write = |error: std::io::Error| AdminError::Failed(error.to_string());
    if installed {
        // A rerun after the chart was installed (the registry, the rollout
        // or the wait failed), or an add of a finished instance: the chart
        // is not touched again; only `upgrade` changes it.
        writeln!(
            out,
            "{} is already installed; its images and subjects stay as they are \
             (use `narsor-admin upgrade {user}` to change them).",
            name.release
        )
        .map_err(write)?;
    } else {
        install(cluster, config, &name, subjects, images, adopt)?;
    }
    cluster.registry_set(user, &name.namespace)?;

    let timeout = Duration::from_secs(config.ready_timeout_secs);
    cluster.rollout_status(&name.namespace, "narsor-server", timeout)?;
    let status = wait_until_ready(cluster, &name, timeout)?;

    let url = config.instance_url_for(user);
    let code = sanitize(status.claim_code.as_deref().unwrap_or("-"));
    writeln!(
        out,
        "Instance {} is ready.\nURL:        {url}\nClaim code: {code}\n\
         Send the user these commands:\n  export NARSOR_SERVER={url}\n  \
         narsor-cli auth login\n  narsor-cli auth claim {code}",
        name.namespace
    )
    .map_err(write)?;
    if !config.network_policies_enforced {
        writeln!(
            out,
            "Warning: NetworkPolicies are only a default: confirm that the cluster's network \
             plugin enforces them (set network_policies_enforced: true)"
        )
        .map_err(write)?;
    }
    Ok(())
}

/// Makes the instance's Namespace, Secrets and admission parameters, then
/// installs the chart.
fn install(
    cluster: &dyn Cluster,
    config: &AdminConfig,
    name: &InstanceName,
    subjects: &[Subject],
    images: &ImageSet,
    adopt: bool,
) -> Result<()> {
    refuse_foreign_objects(cluster, name, adopt)?;
    let (labels, annotations) = namespace_metadata(config, name);
    cluster.ensure_namespace(name, &labels, &annotations)?;
    cluster.create_secret_if_absent(
        &name.namespace,
        BOOTSTRAP_SECRET,
        "code",
        &bootstrap_code(),
    )?;
    cluster.create_secret_if_absent(
        &name.namespace,
        GATEWAY_SECRET,
        "secret",
        &gateway_secret(),
    )?;
    let values = instance_values(config, name, subjects, images, true);
    // Before any Pod or PVC: the admission bindings deny them without it.
    cluster.ensure_admission_params(name, &values)?;
    cluster.helm_upgrade(
        &name.release,
        &values,
        &format!("narsor {}", images.version),
        true,
    )?;
    Ok(())
}

/// Refuses, before any change, a Namespace or Secret of the instance that
/// narsor-admin did not create (no [`CREATED_BY_LABEL`]), unless `adopt`:
/// then the Namespace is taken over and the Secrets are kept as they are.
fn refuse_foreign_objects(cluster: &dyn Cluster, name: &InstanceName, adopt: bool) -> Result<()> {
    if adopt {
        return Ok(());
    }
    let ours = |labels: &BTreeMap<String, String>| {
        labels.get(CREATED_BY_LABEL).map(String::as_str) == Some(CREATED_BY)
    };
    if let Some(labels) = cluster.namespace_labels(&name.namespace)? {
        if !ours(&labels) {
            return Err(AdminError::Invalid(format!(
                "the namespace {} exists and narsor-admin did not create it; check whose it is, \
                 then pass --adopt to install the instance into it",
                name.namespace
            )));
        }
    }
    for secret in [BOOTSTRAP_SECRET, GATEWAY_SECRET] {
        if let Some(labels) = cluster.secret_labels(&name.namespace, secret)? {
            if !ours(&labels) {
                return Err(AdminError::Invalid(format!(
                    "the Secret {secret} in {} exists and narsor-admin did not create it; \
                     delete it, or pass --adopt to keep and use it",
                    name.namespace
                )));
            }
        }
    }
    Ok(())
}

/// Polls the bootstrap status until the controller holds its lease.
fn wait_until_ready(
    cluster: &dyn Cluster,
    name: &InstanceName,
    timeout: Duration,
) -> Result<BootstrapStatus> {
    let deadline = Instant::now() + timeout;
    let mut last = None;
    loop {
        let status = fetch_bootstrap_status(cluster, name)?;
        if let Some(status) = &status {
            if status
                .controller
                .as_ref()
                .is_some_and(|c| c.state == BootstrapState::Ready)
            {
                return Ok(status.clone());
            }
        }
        last = status.or(last);
        if Instant::now() + POLL > deadline {
            break;
        }
        std::thread::sleep(POLL);
    }
    let (state, detail) = match last.and_then(|status| status.controller) {
        Some(controller) => (
            serde_json::to_value(controller.state)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default(),
            sanitize(&controller.detail.unwrap_or_default()),
        ),
        None => (
            "unknown".to_string(),
            "the server did not answer".to_string(),
        ),
    };
    Err(AdminError::Failed(format!(
        "the controller of {} did not take its lease in {}s (last state: {state}; {detail}); \
         see `kubectl logs -n {} deploy/narsor-controller`; rerun the same command to go on",
        name.namespace,
        timeout.as_secs(),
        name.namespace
    )))
}

/// The labels and annotations of the instance Namespace: the admin's
/// `namespaceLabels`/`namespaceAnnotations`, then the ones the chart
/// renders and the admission bindings select.
pub fn namespace_metadata(
    config: &AdminConfig,
    name: &InstanceName,
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let strings = |value: &serde_json::Value| -> BTreeMap<String, String> {
        value
            .as_object()
            .map(|map| {
                map.iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut labels = strings(&config.values["namespaceLabels"]);
    for (key, value) in [
        ("app.kubernetes.io/part-of", "narsor"),
        ("app.kubernetes.io/instance", name.release.as_str()),
        ("narsor.dev/user", name.user.as_str()),
        ("pod-security.kubernetes.io/enforce", "restricted"),
        ("pod-security.kubernetes.io/enforce-version", "latest"),
        ("narsor.dev/admission", "enforce"),
        (CREATED_BY_LABEL, CREATED_BY),
    ] {
        labels.insert(key.to_string(), value.to_string());
    }
    let mut annotations = strings(&config.values["namespaceAnnotations"]);
    annotations.insert("helm.sh/resource-policy".to_string(), "keep".to_string());
    (labels, annotations)
}
