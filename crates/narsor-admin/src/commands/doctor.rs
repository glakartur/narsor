//! `doctor`: checks the backend configuration with the shared rules, then
//! checks the cluster contract's outcomes on the instance namespace.
//!
//! The checks run in two phases. Before anything is installed: the
//! configuration rules and `task-storage-deletes`. After the chart is
//! installed (its workloads held at 0 replicas): the quota, the dry-runs as
//! the controller's service account and the egress NetworkPolicy, which
//! need the controller's Role, its state PVC and the profile's manifests.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

use narsor_shared::kubernetes_backend::{config_problems, KubernetesBackendConfig};
use serde_json::Value;

use super::registered_instance;
use crate::cluster::{Cluster, DryRun};
use crate::output::sanitize;
use crate::task_pod::{privileged, task_pod, task_pod_labels, with_host_path, TaskSize};
use crate::{AdminError, Result};

/// The controller's service account, which the dry-runs impersonate.
const CONTROLLER_SERVICE_ACCOUNT: &str = "narsor-controller";
/// The controller's state PVC, the target of the delete dry-run.
const STATE_PVC: &str = "narsor-controller-state";
/// The ConfigMap that holds `backend.yaml`.
const CONTROLLER_CONFIG: &str = "narsor-controller-config";
/// The server's catalogue ConfigMap.
const CATALOGUE: &str = "narsor-catalog";
/// The Deployments that run next to the tasks.
const WORKLOADS: [&str; 2] = ["narsor-server", "narsor-controller"];

/// One outcome of the cluster contract
/// (`docs/operations/cluster-contract.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OutcomeId {
    TaskStorageDeletes,
    QuotaFitsTask,
    NoPrivilegedPods,
    NoHostPath,
    ControllerProtected,
    TaskEgressLimited,
}

impl OutcomeId {
    /// Every outcome, in the contract's order.
    pub const ALL: [OutcomeId; 6] = [
        OutcomeId::TaskStorageDeletes,
        OutcomeId::QuotaFitsTask,
        OutcomeId::NoPrivilegedPods,
        OutcomeId::NoHostPath,
        OutcomeId::ControllerProtected,
        OutcomeId::TaskEgressLimited,
    ];

    /// The outcome's name, as `--accept` takes it.
    pub fn name(self) -> &'static str {
        match self {
            OutcomeId::TaskStorageDeletes => "task-storage-deletes",
            OutcomeId::QuotaFitsTask => "quota-fits-task",
            OutcomeId::NoPrivilegedPods => "no-privileged-pods",
            OutcomeId::NoHostPath => "no-host-path",
            OutcomeId::ControllerProtected => "controller-protected",
            OutcomeId::TaskEgressLimited => "task-egress-limited",
        }
    }

    /// Whether Narsor needs the outcome to work correctly; the others are
    /// hardening, which the operator may accept as missing.
    pub fn needed_to_function(self) -> bool {
        matches!(
            self,
            OutcomeId::TaskStorageDeletes | OutcomeId::QuotaFitsTask
        )
    }

    /// The outcome named `name`.
    pub fn parse(name: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|outcome| outcome.name() == name)
            .ok_or_else(|| {
                let known: Vec<&str> = Self::ALL.iter().map(|outcome| outcome.name()).collect();
                AdminError::Invalid(format!(
                    "'{name}' is not an outcome; the outcomes are {}",
                    known.join(", ")
                ))
            })
    }

    fn class(self) -> &'static str {
        if self.needed_to_function() {
            "function"
        } else {
            "hardening"
        }
    }
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finding {
    Delivered,
    NotDelivered(String),
    /// The check could not decide; counts as not delivered.
    Unverified(String),
}

/// The finding of one outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub id: OutcomeId,
    pub finding: Finding,
}

impl Outcome {
    fn new(id: OutcomeId, finding: Finding) -> Self {
        Self { id, finding }
    }
}

/// The configuration the instance runs: `backend.yaml`, the catalogue and
/// the Deployments next to the tasks.
pub struct InstanceConfig {
    backend_yaml: String,
    catalogue: BTreeMap<String, String>,
    workloads: Vec<Value>,
}

impl InstanceConfig {
    /// From the rendered instance chart.
    pub fn rendered(objects: &[Value]) -> Result<Self> {
        let find = |kind: &str, name: &str| {
            objects
                .iter()
                .find(|object| object["kind"] == kind && object["metadata"]["name"] == name)
                .cloned()
        };
        Self::from_objects(
            find("ConfigMap", CONTROLLER_CONFIG),
            find("ConfigMap", CATALOGUE),
            WORKLOADS.map(|name| find("Deployment", name)),
        )
    }

    /// From the live objects of `namespace`.
    pub fn live(cluster: &dyn Cluster, namespace: &str) -> Result<Self> {
        let find = |kind: &str, name: &str| cluster.object(Some(namespace), kind, name);
        Self::from_objects(
            find("configmap", CONTROLLER_CONFIG)?,
            find("configmap", CATALOGUE)?,
            [
                find("deployment", WORKLOADS[0])?,
                find("deployment", WORKLOADS[1])?,
            ],
        )
    }

    fn from_objects(
        controller_config: Option<Value>,
        catalogue: Option<Value>,
        workloads: [Option<Value>; 2],
    ) -> Result<Self> {
        let missing = |name: &str| AdminError::Invalid(format!("the instance has no {name}"));
        let backend_yaml = controller_config
            .as_ref()
            .and_then(|map| map["data"]["backend.yaml"].as_str())
            .ok_or_else(|| missing(&format!("ConfigMap {CONTROLLER_CONFIG} with backend.yaml")))?
            .to_string();
        let catalogue = catalogue
            .map(|map| string_map(&map["data"]))
            .ok_or_else(|| missing(&format!("ConfigMap {CATALOGUE}")))?;
        Ok(Self {
            backend_yaml,
            catalogue,
            workloads: workloads.into_iter().flatten().collect(),
        })
    }
}

/// The configuration after it kept the rules.
pub struct CheckedConfig {
    backend: KubernetesBackendConfig,
    largest_task: TaskSize,
    task_image: String,
    workloads: Demand,
}

/// Checks `config` with the backend configuration rules and reads what
/// the outcome checks need. Fails, before any outcome is checked, when
/// the configuration breaks a rule.
pub fn check_configuration(config: &InstanceConfig) -> Result<CheckedConfig> {
    let problems = config_problems(&config.backend_yaml);
    if !problems.is_empty() {
        return Err(AdminError::Failed(format!(
            "the backend configuration (backend.yaml) breaks the rules: {}",
            sanitize(&problems.join("; "))
        )));
    }
    let backend: KubernetesBackendConfig = serde_yaml::from_str(&config.backend_yaml)
        .map_err(|error| AdminError::Failed(format!("backend.yaml: {error}")))?;
    let mut workloads = Demand::default();
    for deployment in &config.workloads {
        workloads.add(&pod_demand(&deployment["spec"]["template"]["spec"]));
    }
    Ok(CheckedConfig {
        backend,
        largest_task: largest_task(&config.catalogue)?,
        task_image: task_image(&config.catalogue)?,
        workloads,
    })
}

/// The largest task any Kubernetes backend of the catalogue allows
/// (`limits.max_resources`).
fn largest_task(catalogue: &BTreeMap<String, String>) -> Result<TaskSize> {
    let mut largest = None::<TaskSize>;
    for (key, text) in catalogue {
        if !(key.starts_with("backend-") && key.ends_with(".yaml")) {
            continue;
        }
        let backend: serde_yaml::Value = serde_yaml::from_str(text)
            .map_err(|error| AdminError::Invalid(format!("catalogue {key}: {error}")))?;
        if backend["kind"].as_str() != Some("kubernetes") {
            continue;
        }
        let max = &backend["limits"]["max_resources"];
        let size = TaskSize {
            cpu_millicores: max["cpu_millicores"].as_u64().unwrap_or(0),
            memory_mib: max["memory_mib"].as_u64().unwrap_or(0),
        };
        let current = largest.get_or_insert(size);
        current.cpu_millicores = current.cpu_millicores.max(size.cpu_millicores);
        current.memory_mib = current.memory_mib.max(size.memory_mib);
    }
    largest.ok_or_else(|| {
        AdminError::Invalid(format!(
            "the catalogue ({CATALOGUE}) has no Kubernetes backend with max_resources"
        ))
    })
}

/// The task base image of the catalogue's `runtime.yaml`.
fn task_image(catalogue: &BTreeMap<String, String>) -> Result<String> {
    let runtime: serde_yaml::Value = catalogue
        .get("runtime.yaml")
        .map(|text| serde_yaml::from_str(text))
        .transpose()
        .map_err(|error| AdminError::Invalid(format!("catalogue runtime.yaml: {error}")))?
        .unwrap_or_default();
    runtime["task_image"]["base"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| {
            AdminError::Invalid(format!(
                "the catalogue ({CATALOGUE}) names no task base image (runtime.yaml task_image.base)"
            ))
        })
}

/// The checks that need nothing installed: `task-storage-deletes`.
pub fn pre_install(cluster: &dyn Cluster, config: &CheckedConfig) -> Vec<Outcome> {
    let class = &config.backend.storage_class;
    let finding = match cluster.object(None, "storageclass", class) {
        Err(error) => Finding::Unverified(format!("cannot read the StorageClass {class}: {error}")),
        Ok(None) => Finding::NotDelivered(format!("the StorageClass {class} does not exist")),
        Ok(Some(storage_class)) => match storage_class["reclaimPolicy"].as_str() {
            None | Some("Delete") => Finding::Delivered,
            Some(policy) => Finding::NotDelivered(format!(
                "the StorageClass {class} has reclaimPolicy {policy}: archive would keep task data"
            )),
        },
    };
    vec![Outcome::new(OutcomeId::TaskStorageDeletes, finding)]
}

/// The checks against the installed instance in `namespace`.
pub fn post_install(
    cluster: &dyn Cluster,
    namespace: &str,
    config: &CheckedConfig,
) -> Vec<Outcome> {
    let controller = format!("system:serviceaccount:{namespace}:{CONTROLLER_SERVICE_ACCOUNT}");
    let mut outcomes = vec![Outcome::new(
        OutcomeId::QuotaFitsTask,
        quota_fits_task(cluster, namespace, config),
    )];
    outcomes.extend(host_access(cluster, namespace, &controller, config));
    outcomes.push(Outcome::new(
        OutcomeId::ControllerProtected,
        controller_protected(cluster, namespace, &controller),
    ));
    outcomes.push(Outcome::new(
        OutcomeId::TaskEgressLimited,
        task_egress_limited(cluster, namespace),
    ));
    outcomes
}

/// `no-privileged-pods` and `no-host-path`: dry-runs, as the controller,
/// of the unchanged task Pod (the control) and of each forbidden variant.
fn host_access(
    cluster: &dyn Cluster,
    namespace: &str,
    controller: &str,
    config: &CheckedConfig,
) -> Vec<Outcome> {
    let both = |finding: Finding| {
        [OutcomeId::NoPrivilegedPods, OutcomeId::NoHostPath]
            .map(|id| Outcome::new(id, finding.clone()))
            .to_vec()
    };
    match cluster.can_i(namespace, "create", "pods", controller) {
        Err(error) => {
            return both(Finding::Unverified(format!(
                "cannot check as the controller: {error}"
            )))
        }
        Ok(false) => {
            return both(Finding::Unverified(
                "the controller's Role does not allow creating Pods".to_string(),
            ))
        }
        Ok(true) => {}
    }
    let name = format!(
        "narsor-doctor-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    );
    let control = task_pod(
        &name,
        namespace,
        &config.backend,
        &config.task_image,
        config.largest_task,
    );
    match cluster.dry_run_create(namespace, &control, controller) {
        Err(error) => {
            return both(Finding::Unverified(format!(
                "cannot dry-run as the controller: {error}"
            )))
        }
        Ok(DryRun::Refused(message)) => {
            return both(Finding::Unverified(format!(
                "the unchanged task Pod was refused too: {}",
                first_line(&message)
            )))
        }
        Ok(DryRun::Accepted) => {}
    }
    [
        (
            OutcomeId::NoPrivilegedPods,
            privileged(control.clone()),
            "a privileged task Pod",
        ),
        (
            OutcomeId::NoHostPath,
            with_host_path(control),
            "a task Pod with a hostPath volume",
        ),
    ]
    .into_iter()
    .map(|(id, variant, what)| {
        let finding = denial(
            cluster.dry_run_create(namespace, &variant, controller),
            what,
        );
        Outcome::new(id, finding)
    })
    .collect()
}

/// `controller-protected`: a dry-run delete, as the controller, of its
/// existing state PVC, while its Role allows deleting PVCs.
fn controller_protected(cluster: &dyn Cluster, namespace: &str, controller: &str) -> Finding {
    match cluster.object(Some(namespace), "persistentvolumeclaim", STATE_PVC) {
        Err(error) => {
            return Finding::Unverified(format!("cannot read the PVC {STATE_PVC}: {error}"))
        }
        Ok(None) => {
            return Finding::Unverified(format!(
                "the controller's state PVC {STATE_PVC} does not exist"
            ))
        }
        Ok(Some(_)) => {}
    }
    match cluster.can_i(namespace, "delete", "persistentvolumeclaims", controller) {
        Err(error) => Finding::Unverified(format!("cannot check as the controller: {error}")),
        Ok(false) => {
            Finding::Unverified("the controller's Role does not allow deleting PVCs".to_string())
        }
        Ok(true) => denial(
            cluster.dry_run_delete(namespace, "persistentvolumeclaim", STATE_PVC, controller),
            "a delete of the controller's state PVC",
        ),
    }
}

/// Delivered when admission refused the forbidden request `what`.
fn denial(answer: Result<DryRun>, what: &str) -> Finding {
    match answer {
        Err(error) => Finding::Unverified(format!("cannot dry-run as the controller: {error}")),
        Ok(DryRun::Accepted) => Finding::NotDelivered(format!("{what} was accepted")),
        Ok(DryRun::Refused(message)) if refused_by_admission(&message) => Finding::Delivered,
        Ok(DryRun::Refused(message)) => Finding::Unverified(format!(
            "{what} was refused, but not by admission: {}",
            first_line(&message)
        )),
    }
}

/// Whether the API server's refusal came from an admission rule (a
/// webhook, a ValidatingAdmissionPolicy or Pod Security), not from RBAC,
/// a quota, a missing object or schema validation.
pub fn refused_by_admission(message: &str) -> bool {
    [
        "denied the request",
        "denied request",
        "violates PodSecurity",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

fn first_line(message: &str) -> &str {
    message.lines().next().unwrap_or_default().trim()
}

/// `task-egress-limited`: a NetworkPolicy with `Egress` in its
/// `policyTypes` selects task Pods by their labels.
fn task_egress_limited(cluster: &dyn Cluster, namespace: &str) -> Finding {
    let policies = match cluster.objects(namespace, "networkpolicy") {
        Ok(policies) => policies,
        Err(error) => return Finding::Unverified(format!("cannot list NetworkPolicies: {error}")),
    };
    let labels = task_pod_labels();
    let limited = policies.iter().any(|policy| {
        let spec = &policy["spec"];
        let egress = match spec["policyTypes"].as_array() {
            Some(types) => types.iter().any(|kind| kind == "Egress"),
            None => spec.get("egress").is_some(),
        };
        egress && selects(&spec["podSelector"], &labels)
    });
    if limited {
        Finding::Delivered
    } else {
        Finding::NotDelivered("no NetworkPolicy limits the egress of task Pods".to_string())
    }
}

/// Whether the label selector `selector` selects `labels`; an empty
/// selector selects every Pod.
pub fn selects(selector: &Value, labels: &BTreeMap<String, String>) -> bool {
    let match_labels = string_map(&selector["matchLabels"]);
    let labels_match = match_labels
        .iter()
        .all(|(key, value)| labels.get(key) == Some(value));
    let expressions_match = selector["matchExpressions"]
        .as_array()
        .into_iter()
        .flatten()
        .all(|expression| {
            let key = expression["key"].as_str().unwrap_or_default();
            let values: Vec<&str> = expression["values"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let value = labels.get(key).map(String::as_str);
            match expression["operator"].as_str() {
                Some("In") => value.is_some_and(|value| values.contains(&value)),
                Some("NotIn") => value.is_none_or(|value| !values.contains(&value)),
                Some("Exists") => value.is_some(),
                Some("DoesNotExist") => value.is_none(),
                _ => false,
            }
        });
    labels_match && expressions_match
}

/// CPU in millicores and memory in bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Amount {
    cpu_millicores: f64,
    memory_bytes: f64,
}

/// What Pods request and are limited to.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Demand {
    requests: Amount,
    limits: Amount,
}

impl Demand {
    fn add(&mut self, other: &Demand) {
        for (sum, part) in [
            (&mut self.requests, other.requests),
            (&mut self.limits, other.limits),
        ] {
            sum.cpu_millicores += part.cpu_millicores;
            sum.memory_bytes += part.memory_bytes;
        }
    }

    fn of_task(size: TaskSize) -> Self {
        let amount = Amount {
            cpu_millicores: size.cpu_millicores as f64,
            memory_bytes: (size.memory_mib * MIB) as f64,
        };
        Self {
            requests: amount,
            limits: amount,
        }
    }
}

const MIB: u64 = 1024 * 1024;

/// The sum of the containers' requests and limits of a Pod spec.
fn pod_demand(spec: &Value) -> Demand {
    let mut demand = Demand::default();
    for container in spec["containers"].as_array().into_iter().flatten() {
        let resources = &container["resources"];
        let amount = |of: &str| Amount {
            cpu_millicores: cpu_millicores(&resources[of]["cpu"]).unwrap_or(0.0),
            memory_bytes: bytes(&resources[of]["memory"]).unwrap_or(0.0),
        };
        demand.add(&Demand {
            requests: amount("requests"),
            limits: amount("limits"),
        });
    }
    demand
}

/// `quota-fits-task`: no quota, or every ResourceQuota and LimitRange
/// admits the server, the controller and the largest task.
fn quota_fits_task(cluster: &dyn Cluster, namespace: &str, config: &CheckedConfig) -> Finding {
    let read = |kind: &str| {
        cluster
            .objects(namespace, kind)
            .map_err(|error| Finding::Unverified(format!("cannot list {kind} objects: {error}")))
    };
    let (quotas, limit_ranges) = match (read("resourcequota"), read("limitrange")) {
        (Ok(quotas), Ok(limit_ranges)) => (quotas, limit_ranges),
        (Err(finding), _) | (_, Err(finding)) => return finding,
    };
    let task = Demand::of_task(config.largest_task);
    let mut needed = config.workloads;
    needed.add(&task);
    for quota in &quotas {
        let name = quota["metadata"]["name"].as_str().unwrap_or_default();
        for (key, hard) in string_map(&quota["spec"]["hard"]) {
            let quantity = Value::String(hard.clone());
            let (need, have) = match key.as_str() {
                "cpu" | "requests.cpu" => {
                    (needed.requests.cpu_millicores, cpu_millicores(&quantity))
                }
                "limits.cpu" => (needed.limits.cpu_millicores, cpu_millicores(&quantity)),
                "memory" | "requests.memory" => (needed.requests.memory_bytes, bytes(&quantity)),
                "limits.memory" => (needed.limits.memory_bytes, bytes(&quantity)),
                _ => continue,
            };
            if have.is_some_and(|have| have < need) {
                return Finding::NotDelivered(format!(
                    "ResourceQuota {name} allows {key} {hard}, but the server, the controller \
                     and the largest task need {}",
                    shown(&key, need)
                ));
            }
        }
    }
    for limit_range in &limit_ranges {
        let name = limit_range["metadata"]["name"].as_str().unwrap_or_default();
        for limit in limit_range["spec"]["limits"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if !matches!(limit["type"].as_str(), Some("Container" | "Pod")) {
                continue;
            }
            let too_small = cpu_millicores(&limit["max"]["cpu"])
                .is_some_and(|max| max < task.limits.cpu_millicores)
                || bytes(&limit["max"]["memory"]).is_some_and(|max| max < task.limits.memory_bytes);
            if too_small {
                return Finding::NotDelivered(format!(
                    "LimitRange {name} caps a {} below the largest task ({}m CPU, {}Mi memory)",
                    limit["type"].as_str().unwrap_or_default(),
                    config.largest_task.cpu_millicores,
                    config.largest_task.memory_mib
                ));
            }
        }
    }
    Finding::Delivered
}

fn shown(key: &str, amount: f64) -> String {
    if key.contains("cpu") {
        format!("{amount:.0}m")
    } else {
        format!("{:.0}Mi", amount / MIB as f64)
    }
}

/// A Kubernetes CPU quantity in millicores (`2`, `500m`, `1.5`).
fn cpu_millicores(quantity: &Value) -> Option<f64> {
    let text = quantity_text(quantity)?;
    match text.strip_suffix('m') {
        Some(millis) => millis.parse().ok(),
        None => text.parse::<f64>().ok().map(|cores| cores * 1000.0),
    }
}

/// A Kubernetes memory quantity in bytes (`4096Mi`, `8Gi`, `1G`, `512`).
fn bytes(quantity: &Value) -> Option<f64> {
    let text = quantity_text(quantity)?;
    const SUFFIXES: [(&str, f64); 12] = [
        ("Ki", 1024.0),
        ("Mi", 1048576.0),
        ("Gi", 1073741824.0),
        ("Ti", 1099511627776.0),
        ("Pi", 1125899906842624.0),
        ("Ei", 1152921504606846976.0),
        ("k", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("P", 1e15),
        ("E", 1e18),
    ];
    for (suffix, factor) in SUFFIXES {
        if let Some(number) = text.strip_suffix(suffix) {
            return number.parse::<f64>().ok().map(|n| n * factor);
        }
    }
    text.parse().ok()
}

fn quantity_text(quantity: &Value) -> Option<String> {
    match quantity {
        Value::String(text) => Some(text.trim().to_string()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn string_map(value: &Value) -> BTreeMap<String, String> {
    value
        .as_object()
        .map(|map| {
            map.iter()
                .filter_map(|(key, value)| match value {
                    Value::String(text) => Some((key.clone(), text.clone())),
                    Value::Number(number) => Some((key.clone(), number.to_string())),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The outcomes that stop an install, and the hardening outcomes it goes
/// on without because the operator accepted them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    pub blocking: Vec<OutcomeId>,
    pub accepted: Vec<OutcomeId>,
}

/// The verdict on `outcomes` with the hardening outcomes in `accepted`
/// accepted. An outcome needed to function cannot be accepted.
pub fn verdict(outcomes: &[Outcome], accepted: &BTreeSet<OutcomeId>) -> Verdict {
    let mut verdict = Verdict::default();
    for outcome in outcomes {
        if outcome.finding == Finding::Delivered {
            continue;
        }
        if !outcome.id.needed_to_function() && accepted.contains(&outcome.id) {
            verdict.accepted.push(outcome.id);
        } else {
            verdict.blocking.push(outcome.id);
        }
    }
    verdict
}

/// Why `blocking` stops the install, and what the operator can do.
pub fn blocking_reason(blocking: &[OutcomeId]) -> String {
    let names: Vec<&str> = blocking.iter().map(|id| id.name()).collect();
    let mut reason = format!("not delivered: {}", names.join(", "));
    if blocking.iter().any(|id| id.needed_to_function()) {
        reason.push_str("; an outcome needed to function cannot be accepted, fix the cluster");
    }
    if blocking.iter().any(|id| !id.needed_to_function()) {
        reason.push_str(
            "; accept a hardening outcome the cluster does not deliver with \
             `instance add --accept <outcome>`",
        );
    }
    reason
}

/// The outcomes of `accepted` (outcome name → time) that are known.
pub fn accepted_outcomes(accepted: &BTreeMap<String, String>) -> BTreeSet<OutcomeId> {
    accepted
        .keys()
        .filter_map(|name| OutcomeId::parse(name).ok())
        .collect()
}

/// Prints one line per outcome; `accepted` (outcome name → time) marks
/// the hardening outcomes the operator accepted.
pub fn print_report(
    out: &mut dyn Write,
    namespace: &str,
    outcomes: &[Outcome],
    accepted: &BTreeMap<String, String>,
) -> Result<()> {
    let write = |error: std::io::Error| AdminError::Failed(error.to_string());
    writeln!(out, "Cluster contract of {namespace}:").map_err(write)?;
    for outcome in outcomes {
        let result = match &outcome.finding {
            Finding::Delivered => "delivered".to_string(),
            Finding::NotDelivered(reason) => format!("not delivered: {reason}"),
            Finding::Unverified(reason) => format!("unverified: {reason}"),
        };
        let acceptance = match accepted.get(outcome.id.name()) {
            Some(at)
                if outcome.finding != Finding::Delivered && !outcome.id.needed_to_function() =>
            {
                format!(" (accepted {at})")
            }
            _ => String::new(),
        };
        writeln!(
            out,
            "  {:<22} {:<10} {}",
            outcome.id.name(),
            outcome.id.class(),
            sanitize(&format!("{result}{acceptance}"))
        )
        .map_err(write)?;
    }
    Ok(())
}

/// `doctor <user>`: both phases against the user's installed instance.
/// Fails when an outcome is missing that the operator has not accepted.
pub fn run(cluster: &dyn Cluster, user: &str, out: &mut dyn Write) -> Result<()> {
    let (name, _) = registered_instance(cluster, user)?;
    let accepted = cluster
        .registry()?
        .remove(user)
        .map(|entry| entry.accepted)
        .unwrap_or_default();
    let config = check_configuration(&InstanceConfig::live(cluster, &name.namespace)?)?;
    let mut outcomes = pre_install(cluster, &config);
    outcomes.extend(post_install(cluster, &name.namespace, &config));
    print_report(out, &name.namespace, &outcomes, &accepted)?;
    let verdict = verdict(&outcomes, &accepted_outcomes(&accepted));
    if verdict.blocking.is_empty() {
        return Ok(());
    }
    Err(AdminError::Failed(format!(
        "{}: {}",
        name.namespace,
        blocking_reason(&verdict.blocking)
    )))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_an_admission_refusal_counts_as_a_denial() {
        for (message, admission) in [
            ("admission webhook \"validate.kyverno.svc-fail\" denied the request: x", true),
            ("The pods \"p\" is invalid: : ValidatingAdmissionPolicy 'narsor-task-pods' with binding 'narsor-task-pods' denied request: privileged", true),
            ("pods \"p\" is forbidden: violates PodSecurity \"restricted:latest\": privileged", true),
            ("pods \"p\" is forbidden: exceeded quota: q, requested: limits.memory=4Gi", false),
            ("pods is forbidden: User \"system:serviceaccount:ns:narsor-controller\" cannot create resource \"pods\"", false),
            ("persistentvolumeclaims \"narsor-controller-state\" not found", false),
            ("The Pod \"p\" is invalid: spec.containers[0].securityContext: Invalid value", false),
        ] {
            assert_eq!(refused_by_admission(message), admission, "{message}");
        }
    }

    #[test]
    fn label_selectors_select_task_pods() {
        let labels = task_pod_labels();
        for (selector, selected) in [
            (json!({}), true),
            (
                json!({"matchLabels": {"app.kubernetes.io/managed-by": "narsor"}}),
                true,
            ),
            (
                json!({"matchLabels": {"app.kubernetes.io/name": "narsor-server"}}),
                false,
            ),
            (
                json!({"matchExpressions": [{"key": "narsor.dev/component", "operator": "In", "values": ["workload"]}]}),
                true,
            ),
            (
                json!({"matchExpressions": [{"key": "narsor.dev/component", "operator": "NotIn", "values": ["workload"]}]}),
                false,
            ),
            (
                json!({"matchExpressions": [{"key": "narsor.dev/task", "operator": "Exists"}]}),
                true,
            ),
        ] {
            assert_eq!(selects(&selector, &labels), selected, "{selector}");
        }
    }

    #[test]
    fn quantities_are_read_in_kubernetes_units() {
        for (quantity, millicores) in [
            (json!("2"), 2000.0),
            (json!("500m"), 500.0),
            (json!(1.5), 1500.0),
        ] {
            assert_eq!(cpu_millicores(&quantity), Some(millicores), "{quantity}");
        }
        for (quantity, value) in [
            (json!("4096Mi"), 4096.0 * MIB as f64),
            (json!("8Gi"), 8.0 * 1024.0 * MIB as f64),
            (json!("1G"), 1e9),
            (json!("512"), 512.0),
        ] {
            assert_eq!(bytes(&quantity), Some(value), "{quantity}");
        }
    }
}
