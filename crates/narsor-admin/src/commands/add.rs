//! `instance add`: install a user's instance and hand out its claim code.

use std::io::Write;
use std::time::{Duration, Instant};

use narsor_protocol::internal::{BootstrapState, BootstrapStatus};

use super::status::{fetch_bootstrap_status, GATEWAY_SECRET};
use crate::cluster::{
    created_by_narsor_admin, Cluster, RegistryEntry, CREATED_BY, CREATED_BY_LABEL,
};
use crate::config::{AdminConfig, NamespaceMode};
use crate::images::ImageSet;
use crate::names::InstanceName;
use crate::output::sanitize;
use crate::secrets::{bootstrap_code, gateway_secret};
use crate::values::{instance_values, Subject, BOOTSTRAP_SECRET};
use crate::{AdminError, Result};

/// How often the controller's state is read while waiting.
const POLL: Duration = Duration::from_secs(2);

/// What the administrator asked `instance add` for.
pub struct AddRequest<'a> {
    /// The user name.
    pub user: &'a str,
    /// The instance namespace (`--namespace`); `None` is the registered
    /// one, else `narsor-u-<user>`.
    pub namespace: Option<&'a str>,
    /// Who may administer the namespace.
    pub subjects: &'a [Subject],
    /// The images to install.
    pub images: &'a ImageSet,
    /// Install into a Namespace, and keep Secrets, narsor-admin did not
    /// create.
    pub adopt: bool,
}

/// Installs the user's instance and prints its URL and claim code.
///
/// A rerun after a failure continues: the Namespace and the Secrets it
/// already made are kept, so the bootstrap code stays the one the server
/// registers.
pub fn run(
    cluster: &dyn Cluster,
    config: &AdminConfig,
    request: &AddRequest,
    out: &mut dyn Write,
) -> Result<()> {
    let user = request.user;
    let name = instance_name(cluster, config, request)?;
    let installed = cluster
        .release(&name.release)?
        .is_some_and(|release| release.status == "deployed");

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
        install(cluster, config, &name, request)?;
    }
    let entry = RegistryEntry {
        namespace: name.namespace.clone(),
        mode: config.namespace.mode,
    };
    cluster.registry_set(user, &entry)?;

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
    Ok(())
}

/// The names of the instance: in `--namespace`, else in the registered
/// namespace, else in `narsor-u-<user>`. Refuses a namespace other than
/// the registered one, and the system namespace.
fn instance_name(
    cluster: &dyn Cluster,
    config: &AdminConfig,
    request: &AddRequest,
) -> Result<InstanceName> {
    let user = request.user;
    let registered = cluster
        .registry()?
        .remove(user)
        .map(|entry| entry.namespace);
    let name = match request.namespace.or(registered.as_deref()) {
        Some(namespace) => InstanceName::in_namespace(user, namespace)?,
        None => InstanceName::new(user)?,
    };
    if let Some(registered) = registered.filter(|namespace| *namespace != name.namespace) {
        return Err(AdminError::Invalid(format!(
            "the registry maps {user} to the namespace {registered}, not {}",
            name.namespace
        )));
    }
    if name.namespace == config.system_namespace {
        return Err(AdminError::Invalid(format!(
            "{} is the system namespace; an instance needs a namespace of its own",
            name.namespace
        )));
    }
    Ok(name)
}

/// Prepares the instance's Namespace, applies the site profile's
/// manifests, makes the Secrets, then installs the chart.
fn install(
    cluster: &dyn Cluster,
    config: &AdminConfig,
    name: &InstanceName,
    request: &AddRequest,
) -> Result<()> {
    check_namespace(cluster, config.namespace.mode, name, request.adopt)?;
    check_secrets(cluster, name, request.adopt)?;
    if config.namespace.mode == NamespaceMode::Create {
        let mut labels = config.namespace.labels.clone();
        labels.insert(CREATED_BY_LABEL.to_string(), CREATED_BY.to_string());
        cluster.ensure_namespace(&name.namespace, &labels, &config.namespace.annotations)?;
    }
    if let Some(manifests) = &config.manifests {
        cluster.apply_manifests(&name.namespace, manifests)?;
    }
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
    let values = instance_values(config, name, request.subjects, request.images, true);
    cluster.helm_upgrade(
        &name.release,
        &values,
        &format!("narsor {}", request.images.version),
        true,
    )?;
    Ok(())
}

/// Refuses, before any change, an absent namespace in `existing` mode,
/// and in `create` mode a Namespace narsor-admin did not create (no
/// [`CREATED_BY_LABEL`]) unless `adopt`.
fn check_namespace(
    cluster: &dyn Cluster,
    mode: NamespaceMode,
    name: &InstanceName,
    adopt: bool,
) -> Result<()> {
    let labels = cluster.namespace_labels(&name.namespace)?;
    match (mode, labels) {
        (NamespaceMode::Existing, None) => Err(AdminError::Invalid(format!(
            "the namespace {} does not exist; the site profile's namespace mode is existing, \
             so the platform creates it: create it there first",
            name.namespace
        ))),
        (NamespaceMode::Create, Some(labels)) if !adopt && !created_by_narsor_admin(&labels) => {
            Err(AdminError::Invalid(format!(
                "the namespace {} exists and narsor-admin did not create it; check whose it is, \
                 then pass --adopt to install the instance into it",
                name.namespace
            )))
        }
        _ => Ok(()),
    }
}

/// Refuses, before any change, a Secret of the instance narsor-admin did
/// not create, unless `adopt`: then the Secrets are kept as they are.
fn check_secrets(cluster: &dyn Cluster, name: &InstanceName, adopt: bool) -> Result<()> {
    if adopt {
        return Ok(());
    }
    for secret in [BOOTSTRAP_SECRET, GATEWAY_SECRET] {
        if let Some(labels) = cluster.secret_labels(&name.namespace, secret)? {
            if !created_by_narsor_admin(&labels) {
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
