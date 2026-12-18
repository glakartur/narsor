//! `instance add`: install a user's instance and hand out its claim code.

use std::collections::BTreeSet;
use std::io::Write;
use std::time::{Duration, Instant};

use narsor_protocol::internal::{BootstrapState, BootstrapStatus};
use serde_json::{json, Value};

use super::doctor::{self, InstanceConfig, OutcomeId};
use super::login_host::{is_login_host, login_host};
use super::status::{fetch_bootstrap_status, GATEWAY_SECRET};
use crate::cluster::{
    created_by_narsor_admin, Cluster, RegistryEntry, CREATED_BY, CREATED_BY_LABEL,
};
use crate::config::{AdminConfig, NamespaceMode};
use crate::images::ImageSet;
use crate::names::InstanceName;
use crate::output::sanitize;
use crate::secrets::{bootstrap_code, gateway_secret};
use crate::values::{instance_values, set_path, Subject, BOOTSTRAP_SECRET};
use crate::{AdminError, Result};

/// How often the controller's state is read while waiting.
const POLL: Duration = Duration::from_secs(2);
/// The chart value that renders the server and the controller with
/// 0 replicas until `doctor`'s verdict.
const HELD: &str = "held";

/// What the administrator asked `instance add` for.
pub struct AddRequest<'a> {
    /// The user name.
    pub user: &'a str,
    /// The instance namespace (`--namespace`); `None` is the registered
    /// one, else `narsor-u-<user>`.
    pub namespace: Option<&'a str>,
    /// Who may administer the namespace.
    pub subjects: &'a [Subject],
    /// The owner value (`--owner`): the value of the configured owner claim
    /// that makes a token the owner; `None` hands out a claim code.
    pub owner: Option<&'a str>,
    /// The images to install.
    pub images: &'a ImageSet,
    /// Install into a Namespace, and keep Secrets, narsor-admin did not
    /// create.
    pub adopt: bool,
    /// The hardening outcomes the operator accepts in the state this run
    /// finds (`--accept`).
    pub accept: &'a [String],
}

/// Installs the user's instance and prints its URL and claim code.
///
/// `doctor` checks the configuration and the storage before anything is
/// written, then the rest of the cluster contract against the chart
/// installed with its workloads held at 0 replicas. Only when every
/// outcome is delivered or accepted do the workloads start and the
/// instance enter the registry.
///
/// A rerun after a failure continues: the Namespace and the Secrets it
/// already made are kept, so the bootstrap code stays the one the server
/// registers. While the instance is held, a rerun installs the chart again,
/// so the configuration that was checked is the one that starts.
pub fn run(
    cluster: &dyn Cluster,
    config: &AdminConfig,
    request: &AddRequest,
    out: &mut dyn Write,
) -> Result<()> {
    let user = request.user;
    let name = instance_name(cluster, config, request)?;
    check_adoption(config.namespace.mode, &name, request.adopt)?;
    let earlier_acceptance = cluster
        .registry()?
        .remove(user)
        .map(|entry| entry.accepted)
        .unwrap_or_default();
    let accepting = request
        .accept
        .iter()
        .map(|outcome| OutcomeId::parse(outcome))
        .collect::<Result<BTreeSet<_>>>()?;
    let installed = cluster
        .release(&name.release)?
        .is_some_and(|release| release.status == "deployed");
    if request.owner.is_some_and(|owner| owner.trim().is_empty()) {
        return Err(AdminError::Invalid(
            "--owner is empty; give the value of the owner claim or leave it out".to_string(),
        ));
    }
    let mut values = instance_values(
        config,
        &name,
        request.subjects,
        request.owner,
        request.images,
        true,
    );
    set_path(&mut values, HELD, json!(true));

    let checked = doctor::check_configuration(&InstanceConfig::rendered(
        &cluster.render_chart(&name.release, &values)?,
    )?)?;
    let mut outcomes = doctor::pre_install(cluster, &checked);
    let verdict = doctor::verdict(&outcomes, &earlier_acceptance, &accepting);
    if !verdict.blocking.is_empty() {
        doctor::print_report(out, &name.namespace, &outcomes, &earlier_acceptance)?;
        return Err(AdminError::Failed(format!(
            "{} is not installed, nothing was written: {}",
            name.namespace,
            verdict.blocking_reason(&earlier_acceptance)
        )));
    }

    let write = |error: std::io::Error| AdminError::Failed(error.to_string());
    let release_values = if installed {
        cluster.release_values(&name.release)?
    } else {
        Value::Null
    };
    let started = installed && release_values[HELD] != true;
    if started {
        // A rerun after the instance started (the registry, the rollout or
        // the wait failed), or an add of a finished instance: the chart is
        // not changed again; only `upgrade` changes it.
        writeln!(
            out,
            "{} is already installed; its images and subjects stay as they are \
             (use `narsor-admin upgrade {user}` to change them).",
            name.release
        )
        .map_err(write)?;
        let installed_owner = release_values["owner"]["value"].as_str().unwrap_or("");
        if installed_owner != request.owner.unwrap_or("") {
            writeln!(
                out,
                "Notice: --owner differs from the installed owner value ({}); the owner rule \
                 stays as installed.",
                display_owner(installed_owner)
            )
            .map_err(write)?;
        }
    } else {
        install(cluster, config, &name, request, &values)?;
    }

    // The installed configuration: the chart never overwrites the ConfigMaps
    // the user owns, so a rerun can differ from the rendering.
    let checked = doctor::check_configuration(&InstanceConfig::live(cluster, &name.namespace)?)?;
    outcomes.extend(doctor::post_install(cluster, config, &name, &checked, out)?);
    let verdict = doctor::verdict(&outcomes, &earlier_acceptance, &accepting);
    // A run that stops records nothing: it shows what the registry has.
    let shown = if verdict.blocking.is_empty() {
        &verdict.accepted
    } else {
        &earlier_acceptance
    };
    doctor::print_report(out, &name.namespace, &outcomes, shown)?;
    let held = cluster.release_values(&name.release)?[HELD] == true;
    if !verdict.blocking.is_empty() {
        let state = if held {
            "stays at 0 replicas"
        } else {
            "is not changed"
        };
        return Err(AdminError::Failed(format!(
            "{} {state}: {}; rerun the same command to go on",
            name.namespace,
            verdict.blocking_reason(&earlier_acceptance)
        )));
    }
    if held {
        release_hold(cluster, &name)?;
    }
    for (outcome, acceptance) in &verdict.accepted {
        if let Some(earlier) = earlier_acceptance
            .get(outcome)
            .filter(|earlier| earlier.state != acceptance.state)
        {
            writeln!(
                out,
                "Notice: {outcome} was accepted as {}; it is now accepted as {}.",
                earlier.state, acceptance.state
            )
            .map_err(write)?;
        }
    }
    let entry = RegistryEntry {
        namespace: name.namespace.clone(),
        mode: config.namespace.mode,
        accepted: verdict.accepted,
    };
    cluster.registry_set(user, &entry)?;

    let timeout = Duration::from_secs(config.ready_timeout_secs);
    cluster.rollout_status(&name.namespace, "narsor-server", timeout)?;
    let status = wait_until_ready(cluster, &name, timeout)?;

    let url = sanitize(&config.instance_url_for(user));
    let installed_owner = cluster.release_values(&name.release)?["owner"]["value"]
        .as_str()
        .unwrap_or("")
        .to_string();
    if installed_owner.is_empty() {
        let code = sanitize(status.claim_code.as_deref().unwrap_or("-"));
        writeln!(
            out,
            "Instance {} is ready.\nURL:        {url}\nClaim code: {code}\n\
             Send the user the URL and the claim code, and this command \
             (`auth login` asks for the code and saves the URL):\n  \
             narsor-cli auth login --server {url}",
            name.namespace
        )
        .map_err(write)?;
    } else {
        writeln!(
            out,
            "Instance {} is ready.\nURL:        {url}\nOwner:      {}\n\
             Send the user this command (`auth login` saves the URL):\n  \
             narsor-cli auth login --server {url}",
            name.namespace,
            sanitize(&installed_owner)
        )
        .map_err(write)?;
    }
    Ok(())
}

/// The installed owner value for a message, `none` when it is empty.
fn display_owner(value: &str) -> String {
    if value.is_empty() {
        "none".to_string()
    } else {
        sanitize(value)
    }
}

/// Starts the held workloads: the release's own values without the hold.
fn release_hold(cluster: &dyn Cluster, name: &InstanceName) -> Result<()> {
    let mut values: Value = cluster.release_values(&name.release)?;
    set_path(&mut values, HELD, json!(false));
    let description = cluster
        .release(&name.release)?
        .map(|release| release.description)
        .unwrap_or_default();
    cluster.helm_upgrade(&name.release, &values, &description, false)
}

/// The names of the instance: in `--namespace`, else in the registered
/// namespace, else in `narsor-u-<user>`. Refuses a namespace other than
/// the registered one, the system namespace, and a user whose address is
/// the gateway's login host.
fn instance_name(
    cluster: &dyn Cluster,
    config: &AdminConfig,
    request: &AddRequest,
) -> Result<InstanceName> {
    let user = request.user;
    if let Some(host) =
        login_host(cluster, config)?.filter(|host| is_login_host(config, user, host))
    {
        return Err(AdminError::Invalid(format!(
            "the name {user} is reserved: {host} is the login host of the gateway"
        )));
    }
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

/// Refuses, before any change, `--adopt` in `create` mode for a namespace
/// other than the default `narsor-u-<user>`: the adopted Namespace would
/// be marked as narsor-admin's own and `instance remove` would delete it.
fn check_adoption(mode: NamespaceMode, name: &InstanceName, adopt: bool) -> Result<()> {
    let default = InstanceName::new(&name.user)?.namespace;
    if adopt && mode == NamespaceMode::Create && name.namespace != default {
        return Err(AdminError::Invalid(format!(
            "--adopt takes over only the default namespace {default}, not {}: in the create \
             mode `instance remove` deletes the namespace it installed into",
            name.namespace
        )));
    }
    Ok(())
}

/// Prepares the instance's Namespace, applies the site profile's
/// manifests, makes the Secrets, then installs the chart with `values`
/// (its workloads held).
fn install(
    cluster: &dyn Cluster,
    config: &AdminConfig,
    name: &InstanceName,
    request: &AddRequest,
    values: &Value,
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
    cluster.helm_upgrade(
        &name.release,
        values,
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
