//! `doctor`: checks the backend configuration with the shared rules, then
//! checks the cluster contract's outcomes on the instance namespace.
//!
//! The checks run in two phases. Before anything is installed: the
//! configuration rules and `task-storage-deletes`. After the chart is
//! installed (its workloads held at 0 replicas): the quota, the dry-runs as
//! the controller's service account, the egress NetworkPolicy and a dry-run
//! delete of it as the owner, which need the controller's Role, its state
//! PVC, the owner's RoleBinding and the profile's manifests.
//!
//! The dry-runs impersonate the service account. When the cluster refuses
//! that, a short-lived probe Pod sends them, if `admin.yaml` permits it.
//! The owner's delete impersonates each subject of `owner.kubeSubjects`; a
//! probe Pod cannot send it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::time::Duration;

use narsor_shared::kubernetes_backend::{config_problems, KubernetesBackendConfig, ResourcePair};
use serde_json::Value;

use super::registered_instance;
use crate::cluster::{Acceptance, Acceptances, AcceptedState, Cluster, DryRun, Identity};
use crate::config::AdminConfig;
use crate::images::check_image;
use crate::names::InstanceName;
use crate::output::sanitize;
use crate::probe_pod::{probe_pod, ProbeAnswers, Request, TaskPods, PROBE_TIMEOUT_SECS};
use crate::task_pod::{
    privileged, task_pod, task_pod_labels, with_host_path, with_net_admin, without_filter,
    EgressFilterImages, TaskSize,
};
use crate::{AdminError, Result};

/// The controller's service account, which the dry-runs run as.
const CONTROLLER_SERVICE_ACCOUNT: &str = "narsor-controller";
/// The controller's state PVC, the target of the delete dry-run.
const STATE_PVC: &str = "narsor-controller-state";
/// The ConfigMap that holds `backend.yaml`.
const CONTROLLER_CONFIG: &str = "narsor-controller-config";
/// The controller's variable of the runtime bundle.
const RUNTIME_BUNDLE_ENV: &str = "NARSOR_RUNTIME_BUNDLE";
/// The controller's variables of the egress filter images.
const EGRESS_INIT_IMAGE_ENV: &str = "NARSOR_EGRESS_INIT_IMAGE";
const EGRESS_FILTER_IMAGE_ENV: &str = "NARSOR_EGRESS_FILTER_IMAGE";
/// The site NetworkPolicy that limits the egress of task Pods; the site
/// profiles name it so.
const SITE_EGRESS_POLICY: &str = "narsor-site-task-egress";
/// The user that claims a group of the owner in the owner's dry-run: the
/// API server needs a user with the groups.
const OWNER_GROUP_MEMBER: &str = "narsor-admin:doctor:owner-group-member";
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
    CapabilitiesOnlyInEgressInit,
    EgressFilterRequiredEnforced,
    ControllerProtected,
    TaskEgressLimited,
    SiteEgressProtected,
}

impl OutcomeId {
    /// Every outcome, in the contract's order.
    pub const ALL: [OutcomeId; 9] = [
        OutcomeId::TaskStorageDeletes,
        OutcomeId::QuotaFitsTask,
        OutcomeId::NoPrivilegedPods,
        OutcomeId::NoHostPath,
        OutcomeId::CapabilitiesOnlyInEgressInit,
        OutcomeId::EgressFilterRequiredEnforced,
        OutcomeId::ControllerProtected,
        OutcomeId::TaskEgressLimited,
        OutcomeId::SiteEgressProtected,
    ];

    /// The outcome's name, as `--accept` takes it.
    pub fn name(self) -> &'static str {
        match self {
            OutcomeId::TaskStorageDeletes => "task-storage-deletes",
            OutcomeId::QuotaFitsTask => "quota-fits-task",
            OutcomeId::NoPrivilegedPods => "no-privileged-pods",
            OutcomeId::NoHostPath => "no-host-path",
            OutcomeId::CapabilitiesOnlyInEgressInit => "capabilities-only-in-egress-init",
            OutcomeId::EgressFilterRequiredEnforced => "egress-filter-required-enforced",
            OutcomeId::ControllerProtected => "controller-protected",
            OutcomeId::TaskEgressLimited => "task-egress-limited",
            OutcomeId::SiteEgressProtected => "site-egress-protected",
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
    /// The check could not decide; stops an install as a missing outcome
    /// does.
    Unverified(String),
    /// The instance does not need the outcome; why. Does not stop an
    /// install.
    NotApplicable(String),
}

impl Finding {
    /// The state an operator would accept, `None` when delivered.
    fn missing(&self) -> Option<AcceptedState> {
        match self {
            Finding::Delivered | Finding::NotApplicable(_) => None,
            Finding::NotDelivered(_) => Some(AcceptedState::NotDelivered),
            Finding::Unverified(_) => Some(AcceptedState::Unverified),
        }
    }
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

/// The configuration the instance runs: `backend.yaml` and the
/// Deployments next to the tasks.
pub struct InstanceConfig {
    backend_yaml: String,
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
            WORKLOADS.map(|name| find("Deployment", name)),
        )
    }

    /// From the live objects of `namespace`.
    pub fn live(cluster: &dyn Cluster, namespace: &str) -> Result<Self> {
        let find = |kind: &str, name: &str| cluster.object(Some(namespace), kind, name);
        Self::from_objects(
            find("configmap", CONTROLLER_CONFIG)?,
            [
                find("deployment", WORKLOADS[0])?,
                find("deployment", WORKLOADS[1])?,
            ],
        )
    }

    fn from_objects(
        controller_config: Option<Value>,
        workloads: [Option<Value>; 2],
    ) -> Result<Self> {
        let missing = |name: &str| AdminError::Invalid(format!("the instance has no {name}"));
        let backend_yaml = controller_config
            .as_ref()
            .and_then(|map| map["data"]["backend.yaml"].as_str())
            .ok_or_else(|| missing(&format!("ConfigMap {CONTROLLER_CONFIG} with backend.yaml")))?
            .to_string();
        Ok(Self {
            backend_yaml,
            workloads: workloads.into_iter().flatten().collect(),
        })
    }
}

/// The configuration after it kept the rules.
pub struct CheckedConfig {
    backend: KubernetesBackendConfig,
    largest_task: TaskSize,
    /// The image of the dry-run task Pods: the runtime bundle.
    probe_image: String,
    /// The egress filter images of the dry-run task Pods.
    egress_images: EgressFilterImages,
    /// The Deployments that run next to the tasks.
    workloads: Vec<Value>,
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
    Ok(CheckedConfig {
        largest_task: largest_task(&backend),
        probe_image: runtime_bundle(&config.workloads, &backend)?,
        egress_images: egress_filter_images(&config.workloads)?,
        backend,
        workloads: config.workloads.clone(),
    })
}

/// The largest task the controller allows: `max_task_resources` of
/// `backend.yaml`, else its `default_task_resources`.
fn largest_task(backend: &KubernetesBackendConfig) -> TaskSize {
    let max = backend.max_task_resources();
    TaskSize {
        cpu_millicores: u64::from(max.cpu_millicores),
        memory_mib: max.memory_mib,
    }
}

/// The runtime bundle the controller runs: its Deployment's
/// `NARSOR_RUNTIME_BUNDLE` (the chart renders `images.runtime` there), else
/// `runtime_bundle` of `backend.yaml`. The dry-run task Pods use it: an
/// image of the release, pinned by digest, that every task Pod pulls.
fn runtime_bundle(workloads: &[Value], backend: &KubernetesBackendConfig) -> Result<String> {
    controller_env(workloads, RUNTIME_BUNDLE_ENV)
        .or(backend.runtime_bundle.as_deref())
        .map(str::to_string)
        .ok_or_else(|| {
            AdminError::Invalid(format!(
                "the controller names no runtime bundle (env {RUNTIME_BUNDLE_ENV} of the \
                 Deployment {} or runtime_bundle of backend.yaml)",
                WORKLOADS[1]
            ))
        })
}

/// The egress filter images the controller gives task Pods: its
/// Deployment's `NARSOR_EGRESS_INIT_IMAGE` and `NARSOR_EGRESS_FILTER_IMAGE`,
/// which the chart renders from the release's images. The admission rules
/// compare the `egress-init` image with the release's.
fn egress_filter_images(workloads: &[Value]) -> Result<EgressFilterImages> {
    let image = |env: &str| {
        controller_env(workloads, env)
            .map(str::to_string)
            .ok_or_else(|| {
                AdminError::Invalid(format!(
                    "the controller names no egress filter image (env {env} of the Deployment {})",
                    WORKLOADS[1]
                ))
            })
    };
    Ok(EgressFilterImages {
        init: image(EGRESS_INIT_IMAGE_ENV)?,
        filter: image(EGRESS_FILTER_IMAGE_ENV)?,
    })
}

/// The value of the variable `name` of the controller's Deployment, `None`
/// when it is missing or empty.
fn controller_env<'a>(workloads: &'a [Value], name: &str) -> Option<&'a str> {
    workloads
        .iter()
        .filter(|deployment| deployment["metadata"]["name"] == WORKLOADS[1])
        .flat_map(|deployment| {
            deployment["spec"]["template"]["spec"]["containers"]
                .as_array()
                .into_iter()
                .flatten()
        })
        .flat_map(|container| container["env"].as_array().into_iter().flatten())
        .find(|variable| variable["name"] == name)
        .and_then(|variable| variable["value"].as_str())
        .filter(|value| !value.is_empty())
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

/// The checks against the installed instance `name`. `out` gets the notice
/// of a probe Pod.
pub fn post_install(
    cluster: &dyn Cluster,
    config: &AdminConfig,
    name: &InstanceName,
    checked: &CheckedConfig,
    out: &mut dyn Write,
) -> Result<Vec<Outcome>> {
    let namespace = name.namespace.as_str();
    let mut outcomes = vec![Outcome::new(
        OutcomeId::QuotaFitsTask,
        quota_fits_task(cluster, namespace, checked),
    )];
    let release = release_facts(cluster, name);
    let pods = dry_run_pods(namespace, checked);
    let egress_required = release
        .as_ref()
        .map(|facts| facts.egress_required)
        .map_err(String::clone);
    match ask_as_controller(cluster, config, name, &pods, out)? {
        Ok(controller) => {
            outcomes.extend(task_pod_checks(Ok(&controller), egress_required));
            outcomes.push(Outcome::new(
                OutcomeId::ControllerProtected,
                controller_protected(cluster, namespace, &controller),
            ));
        }
        Err(reason) => {
            outcomes.extend(task_pod_checks(Err(reason.clone()), egress_required));
            outcomes.push(Outcome::new(
                OutcomeId::ControllerProtected,
                Finding::Unverified(reason),
            ));
        }
    }
    outcomes.push(Outcome::new(
        OutcomeId::TaskEgressLimited,
        task_egress_limited(cluster, namespace),
    ));
    let subjects = release.map(|facts| facts.owner_subjects);
    outcomes.push(Outcome::new(
        OutcomeId::SiteEgressProtected,
        site_egress_protected(cluster, namespace, subjects),
    ));
    Ok(outcomes)
}

/// What the instance's release says: from the release and not from the
/// objects, which the user can change.
struct ReleaseFacts {
    /// `taskEgress.required`: every task Pod must carry the egress filter.
    egress_required: bool,
    /// `owner.kubeSubjects`: the subjects of the owner's RoleBinding.
    owner_subjects: Vec<Value>,
}

/// The facts of `name`'s release; the error is why they cannot be read.
fn release_facts(
    cluster: &dyn Cluster,
    name: &InstanceName,
) -> std::result::Result<ReleaseFacts, String> {
    let values = cluster
        .release_values(&name.release)
        .map_err(|error| format!("cannot read the release {}: {error}", name.release))?;
    Ok(ReleaseFacts {
        egress_required: values["taskEgress"]["required"] == true,
        owner_subjects: values["owner"]["kubeSubjects"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
    })
}

/// The unchanged task Pod and its forbidden variants.
fn dry_run_pods(namespace: &str, checked: &CheckedConfig) -> TaskPods {
    let control = task_pod(
        &unique_name("narsor-doctor"),
        namespace,
        &checked.backend,
        &checked.probe_image,
        checked.largest_task,
        &checked.egress_images,
    );
    TaskPods {
        privileged: privileged(control.clone()),
        host_path: with_host_path(control.clone()),
        net_admin: with_net_admin(control.clone()),
        without_filter: without_filter(control.clone()),
        control,
    }
}

fn unique_name(prefix: &str) -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}-{}", &id[..8])
}

/// How the checks ask the API server as the controller.
enum Controller<'a> {
    /// `kubectl --as`, with the administrator's right to impersonate.
    Impersonated {
        cluster: &'a dyn Cluster,
        namespace: &'a str,
        user: String,
        pods: &'a TaskPods,
    },
    /// A probe Pod asked; these are the answers.
    Probed(ProbeAnswers),
}

impl Controller<'_> {
    /// Whether the controller's Role allows `verb` on `resource`. A probe
    /// Pod does not ask: the Role decides its dry-runs, and a refusal by
    /// RBAC is not one by admission.
    fn can_i(&self, verb: &str, resource: &str) -> Result<bool> {
        match self {
            Controller::Impersonated {
                cluster,
                namespace,
                user,
                ..
            } => cluster.can_i(namespace, verb, resource, user),
            Controller::Probed(_) => Ok(true),
        }
    }

    /// The API server's answer to the dry-run `request`.
    fn dry_run(&self, request: Request) -> Result<DryRun> {
        match self {
            Controller::Impersonated {
                cluster,
                namespace,
                user,
                pods,
            } => {
                let pod = match request {
                    Request::ControlPod => &pods.control,
                    Request::PrivilegedPod => &pods.privileged,
                    Request::HostPathPod => &pods.host_path,
                    Request::NetAdminPod => &pods.net_admin,
                    Request::WithoutFilterPod => &pods.without_filter,
                    Request::StatePvcDelete => {
                        return cluster.dry_run_delete(
                            namespace,
                            "persistentvolumeclaim",
                            STATE_PVC,
                            &Identity::user(user.clone()),
                        )
                    }
                };
                cluster.dry_run_create(namespace, pod, user)
            }
            Controller::Probed(answers) => answers.get(request),
        }
    }
}

/// Impersonates the controller, or runs a probe Pod when the cluster
/// refuses that and `allow_probe_pod` permits the Pod. The inner error is
/// why neither can check.
fn ask_as_controller<'a>(
    cluster: &'a dyn Cluster,
    config: &AdminConfig,
    name: &'a InstanceName,
    pods: &'a TaskPods,
    out: &mut dyn Write,
) -> Result<std::result::Result<Controller<'a>, String>> {
    let namespace = name.namespace.as_str();
    let user = format!("system:serviceaccount:{namespace}:{CONTROLLER_SERVICE_ACCOUNT}");
    let refusal = match cluster.can_i(namespace, "create", "pods", &user) {
        Err(error) if impersonation_refused(&error.to_string()) => error,
        // Any other error is the finding of the checks, not a reason to
        // create a Pod.
        _ => {
            return Ok(Ok(Controller::Impersonated {
                cluster,
                namespace,
                user,
                pods,
            }))
        }
    };
    if !config.allow_probe_pod {
        return Ok(Err(format!(
            "the cluster refuses to impersonate the controller ({refusal}); set \
             allow_probe_pod: true in admin.yaml to check from a short-lived Pod"
        )));
    }
    Ok(run_probe_pod(cluster, name, pods, out)?
        .map(Controller::Probed)
        .map_err(|reason| {
            format!(
                "the cluster refuses to impersonate the controller, and the probe Pod could \
                 not check: {reason}"
            )
        }))
}

/// Whether the cluster refused the impersonation itself: the text of the
/// Rancher proxy, then the one of the Kubernetes API server.
pub fn impersonation_refused(message: &str) -> bool {
    ["not allowed to impersonate", "cannot impersonate"]
        .iter()
        .any(|marker| message.contains(marker))
}

/// Runs a probe Pod in the instance's namespace and deletes it. The inner
/// error is why there are no answers.
fn run_probe_pod(
    cluster: &dyn Cluster,
    name: &InstanceName,
    pods: &TaskPods,
    out: &mut dyn Write,
) -> Result<std::result::Result<ProbeAnswers, String>> {
    let write = |error: std::io::Error| AdminError::Failed(error.to_string());
    let namespace = name.namespace.as_str();
    let image = match release_server_image(cluster, name) {
        Ok(image) => image,
        Err(reason) => return Ok(Err(reason)),
    };
    // A run that was killed can have left its Pod.
    if let Err(error) = cluster.delete_probe_pods(namespace) {
        return Ok(Err(format!("cannot delete an earlier probe Pod: {error}")));
    }
    let pod = unique_name("narsor-doctor-probe");
    writeln!(
        out,
        "The cluster refuses to impersonate the controller. Creating the probe Pod {pod} in \
         {namespace} to check the contract; it is deleted after the check."
    )
    .map_err(write)?;
    let manifest = probe_pod(
        &pod,
        namespace,
        CONTROLLER_SERVICE_ACCOUNT,
        &image,
        STATE_PVC,
        pods,
    );
    let timeout = Duration::from_secs(PROBE_TIMEOUT_SECS);
    let log = cluster
        .create_pod(&manifest)
        .and_then(|()| cluster.finished_pod_log(namespace, &pod, timeout));
    // Also after a failed create: its answer can be lost.
    if let Err(error) = cluster.delete_pod(namespace, &pod) {
        let warning = format!(
            "Warning: cannot delete the probe Pod {pod} in {namespace} ({error}); delete it with \
             `kubectl delete pod {pod} -n {namespace}`"
        );
        writeln!(out, "{}", sanitize(&warning)).map_err(write)?;
    }
    Ok(log
        .map(|log| ProbeAnswers::parse(&log))
        .map_err(|error| error.to_string()))
}

/// The server image of the instance's release, pinned by digest. From the
/// release and not from the Deployment, which the user can change.
fn release_server_image(
    cluster: &dyn Cluster,
    name: &InstanceName,
) -> std::result::Result<String, String> {
    let values = cluster
        .release_values(&name.release)
        .map_err(|error| format!("cannot read the release {}: {error}", name.release))?;
    let image = values["images"]["server"].as_str().unwrap_or_default();
    check_image(image)
        .map(|()| image.to_string())
        .map_err(|why| format!("images.server of the release {}: {why}", name.release))
}

/// `no-privileged-pods`, `no-host-path`, `capabilities-only-in-egress-init`
/// and `egress-filter-required-enforced`: dry-runs, as the controller, of the
/// unchanged task Pod (the control) and of each forbidden variant.
/// `controller` is the error of why nobody can ask as the controller;
/// `egress_required` whether the instance requires the egress filter.
fn task_pod_checks(
    controller: std::result::Result<&Controller, String>,
    egress_required: std::result::Result<bool, String>,
) -> Vec<Outcome> {
    let filter_check = match egress_required {
        Ok(true) => Ok((
            Request::WithoutFilterPod,
            "a task Pod without the egress filter",
        )),
        Ok(false) => Err(Finding::NotApplicable(
            "the instance does not require the egress filter (taskEgress.required)".to_string(),
        )),
        Err(reason) => Err(Finding::Unverified(reason)),
    };
    let checks = [
        (
            OutcomeId::NoPrivilegedPods,
            Ok((Request::PrivilegedPod, "a privileged task Pod")),
        ),
        (
            OutcomeId::NoHostPath,
            Ok((Request::HostPathPod, "a task Pod with a hostPath volume")),
        ),
        (
            OutcomeId::CapabilitiesOnlyInEgressInit,
            Ok((
                Request::NetAdminPod,
                "a task Pod with NET_ADMIN in the runner container",
            )),
        ),
        (OutcomeId::EgressFilterRequiredEnforced, filter_check),
    ];
    let unchecked = match controller {
        Err(reason) => Err(Finding::Unverified(reason)),
        Ok(controller) => control_admitted(controller).map(|()| controller),
    };
    checks
        .map(|(id, check)| {
            let finding = match (check, &unchecked) {
                (Err(finding), _) => finding,
                (Ok(_), Err(finding)) => finding.clone(),
                (Ok((request, what)), Ok(controller)) => denial(controller.dry_run(request), what),
            };
            Outcome::new(id, finding)
        })
        .to_vec()
}

/// Whether the controller's Role allows creating Pods and admission accepts
/// the unchanged task Pod; the error is the finding of every variant.
fn control_admitted(controller: &Controller) -> std::result::Result<(), Finding> {
    match controller.can_i("create", "pods") {
        Err(error) => {
            return Err(Finding::Unverified(format!(
                "cannot check as the controller: {error}"
            )))
        }
        Ok(false) => {
            return Err(Finding::Unverified(
                "the controller's Role does not allow creating Pods".to_string(),
            ))
        }
        Ok(true) => {}
    }
    match controller.dry_run(Request::ControlPod) {
        Err(error) => Err(Finding::Unverified(format!(
            "cannot dry-run as the controller: {error}"
        ))),
        Ok(DryRun::Refused(message)) => Err(Finding::Unverified(format!(
            "the unchanged task Pod was refused too: {}",
            first_line(&message)
        ))),
        Ok(DryRun::Accepted) => Ok(()),
    }
}

/// `controller-protected`: a dry-run delete, as the controller, of its
/// existing state PVC, while its Role allows deleting PVCs.
fn controller_protected(
    cluster: &dyn Cluster,
    namespace: &str,
    controller: &Controller,
) -> Finding {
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
    match controller.can_i("delete", "persistentvolumeclaims") {
        Err(error) => Finding::Unverified(format!("cannot check as the controller: {error}")),
        Ok(false) => {
            Finding::Unverified("the controller's Role does not allow deleting PVCs".to_string())
        }
        Ok(true) => denial(
            controller.dry_run(Request::StatePvcDelete),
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

/// `site-egress-protected`: a dry-run delete of the site NetworkPolicy,
/// impersonating each subject of the owner, is refused by admission.
fn site_egress_protected(
    cluster: &dyn Cluster,
    namespace: &str,
    subjects: std::result::Result<Vec<Value>, String>,
) -> Finding {
    let subjects = match subjects {
        Ok(subjects) => subjects,
        Err(reason) => return Finding::Unverified(reason),
    };
    if subjects.is_empty() {
        return Finding::NotApplicable(
            "the instance has no owner subjects (owner.kubeSubjects)".to_string(),
        );
    }
    let mut unverified = None;
    for subject in &subjects {
        let (shown, identity) = match owner_identity(subject, namespace) {
            Ok(found) => found,
            Err(reason) => {
                unverified.get_or_insert(reason);
                continue;
            }
        };
        let what =
            format!("a delete of the NetworkPolicy {SITE_EGRESS_POLICY} by the owner {shown}");
        let answer =
            cluster.dry_run_delete(namespace, "networkpolicy", SITE_EGRESS_POLICY, &identity);
        let finding = match answer {
            Err(error) => {
                Finding::Unverified(format!("cannot dry-run as the owner {shown}: {error}"))
            }
            Ok(DryRun::Accepted) => return Finding::NotDelivered(format!("{what} was accepted")),
            Ok(DryRun::Refused(message)) if impersonation_refused(&message) => {
                Finding::Unverified(format!(
                    "the cluster refuses to impersonate the owner {shown}: {}",
                    first_line(&message)
                ))
            }
            Ok(DryRun::Refused(message)) if refused_by_admission(&message) => Finding::Delivered,
            Ok(DryRun::Refused(message)) => Finding::Unverified(format!(
                "{what} was refused, but not by admission: {}",
                first_line(&message)
            )),
        };
        if let Finding::Unverified(reason) = finding {
            unverified.get_or_insert(reason);
        }
    }
    unverified.map_or(Finding::Delivered, Finding::Unverified)
}

/// How `subject`, an RBAC subject of the owner, is shown and impersonated;
/// the error is why it cannot be.
fn owner_identity(
    subject: &Value,
    namespace: &str,
) -> std::result::Result<(String, Identity), String> {
    let kind = subject["kind"].as_str().unwrap_or_default();
    let name = subject["name"].as_str().unwrap_or_default();
    match kind {
        "User" => Ok((format!("User {name}"), Identity::user(name))),
        "Group" => Ok((
            format!("Group {name}"),
            Identity {
                user: OWNER_GROUP_MEMBER.to_string(),
                groups: vec![name.to_string()],
            },
        )),
        "ServiceAccount" => {
            let account_namespace = subject["namespace"].as_str().unwrap_or(namespace);
            Ok((
                format!("ServiceAccount {account_namespace}/{name}"),
                Identity::user(format!("system:serviceaccount:{account_namespace}:{name}")),
            ))
        }
        _ => Err(format!(
            "the owner subject {subject} has no kind doctor can impersonate"
        )),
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

/// The values of a container that a quota can constrain.
const COMPUTE: [(&str, &str); 4] = [
    ("requests", "cpu"),
    ("requests", "memory"),
    ("limits", "cpu"),
    ("limits", "memory"),
];

/// An amount for each value of [`COMPUTE`]: CPU in millicores, memory in
/// bytes.
type Demand = [f64; COMPUTE.len()];

const MIB: u64 = 1024 * 1024;

/// A task requests and is limited to its size.
fn task_demand(size: TaskSize) -> Demand {
    let (cpu, memory) = (size.cpu_millicores as f64, (size.memory_mib * MIB) as f64);
    [cpu, memory, cpu, memory]
}

/// The demand of one egress filter container. The `egress-filter` sidecar
/// runs beside the task; `egress-init` has the same size and ends before
/// the other containers start, so it adds nothing to the Pod.
fn filter_demand(pair: ResourcePair) -> Demand {
    let (requests, limits) = (pair.requests, pair.limits);
    [
        f64::from(requests.cpu_millicores),
        (requests.memory_mib * MIB) as f64,
        f64::from(limits.cpu_millicores),
        (limits.memory_mib * MIB) as f64,
    ]
}

/// The largest task with its egress filter: the demand of its Pod.
fn task_pod_demand(task: Demand, filter: Demand) -> Demand {
    let mut sum = task;
    for (total, part) in sum.iter_mut().zip(filter) {
        *total += part;
    }
    sum
}

/// The index in [`COMPUTE`] of the value a quota constrains with `key`:
/// `limits.cpu`, `requests.cpu` or its short form `cpu`.
fn constrained(key: &str) -> Option<usize> {
    COMPUTE.iter().position(|(kind, resource)| {
        key.strip_prefix(kind)
            .and_then(|rest| rest.strip_prefix('.'))
            == Some(resource)
            || (*kind == "requests" && key == *resource)
    })
}

/// The amount of a `cpu` or `memory` quantity.
fn amount(resource: &str, quantity: &Value) -> Option<f64> {
    if resource == "cpu" {
        cpu_millicores(quantity)
    } else {
        bytes(quantity)
    }
}

/// The limits a LimitRange sets per container.
fn container_limits(limit_range: &Value) -> impl Iterator<Item = &Value> {
    limit_range["spec"]["limits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|limit| limit["type"] == "Container")
}

/// The values of `container` as the cluster fills them: its own, else its
/// own limit for a request, else the default of a LimitRange.
fn filled(container: &Value, limit_ranges: &[Value]) -> [Option<f64>; COMPUTE.len()] {
    COMPUTE.map(|(kind, resource)| {
        // A value that is set but cannot be read is not missing.
        let set = |values: &Value| {
            let quantity = &values[resource];
            (!quantity.is_null()).then(|| amount(resource, quantity).unwrap_or(0.0))
        };
        let default = |key: &str| {
            limit_ranges
                .iter()
                .flat_map(container_limits)
                .find_map(|limit| set(&limit[key]))
        };
        let resources = &container["resources"];
        if kind == "requests" {
            set(&resources["requests"])
                .or_else(|| set(&resources["limits"]))
                .or_else(|| default("defaultRequest"))
        } else {
            set(&resources["limits"]).or_else(|| default("default"))
        }
    })
}

/// The demand of the Pod of `deployment`: for each value the larger of the
/// sum of its containers and its largest init container. Adds to `missing`
/// the containers without a value that is `required`.
fn pod_demand(
    deployment: &Value,
    limit_ranges: &[Value],
    required: &BTreeSet<usize>,
    missing: &mut Vec<String>,
) -> Demand {
    let name = |object: &Value| object["name"].as_str().unwrap_or_default().to_string();
    let workload = name(&deployment["metadata"]);
    let spec = &deployment["spec"]["template"]["spec"];
    let mut demand_of = |list: &str, label: &str, combine: fn(f64, f64) -> f64| {
        let mut demand = Demand::default();
        for container in spec[list].as_array().into_iter().flatten() {
            let values = filled(container, limit_ranges);
            for (total, value) in demand.iter_mut().zip(values) {
                *total = combine(*total, value.unwrap_or(0.0));
            }
            let absent: Vec<String> = required
                .iter()
                .filter(|index| values[**index].is_none())
                .map(|index| format!("{}.{}", COMPUTE[*index].0, COMPUTE[*index].1))
                .collect();
            if !absent.is_empty() {
                missing.push(format!(
                    "{workload} {label} {}: {}",
                    name(container),
                    absent.join(" and ")
                ));
            }
        }
        demand
    };
    let init = demand_of("initContainers", "init container", f64::max);
    let mut demand = demand_of("containers", "container", |sum, value| sum + value);
    for (sum, largest) in demand.iter_mut().zip(init) {
        *sum = sum.max(largest);
    }
    demand
}

/// `quota-fits-task`: no quota, or every ResourceQuota and LimitRange
/// admits the server, the controller and the largest task with its egress
/// filter. A quota refuses a Pod with a container that lacks a value the
/// quota constrains.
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
    let constraints: Vec<(&Value, String, String, usize)> = quotas
        .iter()
        .flat_map(|quota| {
            string_map(&quota["spec"]["hard"])
                .into_iter()
                .filter_map(move |(key, hard)| {
                    let index = constrained(&key)?;
                    Some((&quota["metadata"]["name"], key, hard, index))
                })
        })
        .collect();
    let required = constraints.iter().map(|(.., index)| *index).collect();
    let task = task_demand(config.largest_task);
    let filter = filter_demand(config.backend.egress_filter_resources());
    let task_pod = task_pod_demand(task, filter);
    let mut needed = task_pod;
    let mut missing = Vec::new();
    for deployment in &config.workloads {
        let demand = pod_demand(deployment, &limit_ranges, &required, &mut missing);
        for (sum, part) in needed.iter_mut().zip(demand) {
            *sum += part;
        }
    }
    if !missing.is_empty() {
        return Finding::NotDelivered(format!(
            "a ResourceQuota requires values that are not set and that no LimitRange \
             supplies: {}; set them in the values of the instance chart",
            missing.join(", ")
        ));
    }
    for (name, key, hard, index) in constraints {
        let (_, resource) = COMPUTE[index];
        let have = amount(resource, &Value::String(hard.clone()));
        let need = needed[index];
        if have.is_some_and(|have| have < need) {
            return Finding::NotDelivered(format!(
                "ResourceQuota {} allows {key} {hard}, but the server, the controller \
                 and the largest task with its egress filter need {}",
                name.as_str().unwrap_or_default(),
                shown(resource, need)
            ));
        }
    }
    for limit_range in &limit_ranges {
        let name = limit_range["metadata"]["name"].as_str().unwrap_or_default();
        for limit in limit_range["spec"]["limits"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let too_small = |demand: Demand| {
                COMPUTE.iter().zip(demand).any(|((_, resource), size)| {
                    amount(resource, &limit["max"][resource]).is_some_and(|max| max < size)
                })
            };
            // The largest of each value is the limit.
            let capped = |what: &str, demand: Demand| {
                Finding::NotDelivered(format!(
                    "LimitRange {name} caps a {} below {what} ({}m CPU, {}Mi memory)",
                    limit["type"].as_str().unwrap_or_default(),
                    demand[2],
                    demand[3] / MIB as f64
                ))
            };
            match limit["type"].as_str() {
                Some("Container") if too_small(task) => return capped("the largest task", task),
                Some("Container") if too_small(filter) => {
                    return capped("the egress filter", filter)
                }
                Some("Pod") if too_small(task_pod) => {
                    return capped("the largest task with its egress filter", task_pod)
                }
                _ => {}
            }
        }
    }
    Finding::Delivered
}

fn shown(resource: &str, amount: f64) -> String {
    if resource == "cpu" {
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

/// The outcomes that stop an install, and the acceptances it goes on with.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    pub blocking: Vec<(OutcomeId, AcceptedState)>,
    pub accepted: Acceptances,
}

/// The verdict on `outcomes`. An outcome passes when `earlier` has an
/// acceptance that covers it, or when the operator accepts it now
/// (`accept`); an acceptance that covers it stays as it is. An outcome
/// needed to function cannot be accepted.
pub fn verdict(
    outcomes: &[Outcome],
    earlier: &Acceptances,
    accept: &BTreeSet<OutcomeId>,
) -> Verdict {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut verdict = Verdict::default();
    for Outcome { id, finding } in outcomes {
        let Some(state) = finding.missing() else {
            continue;
        };
        let name = id.name().to_string();
        let covering = earlier
            .get(&name)
            .filter(|acceptance| acceptance.covers(state))
            .cloned();
        let acceptance = covering.or_else(|| {
            accept.contains(id).then(|| Acceptance {
                at: now.clone(),
                state,
            })
        });
        match acceptance.filter(|_| !id.needed_to_function()) {
            Some(acceptance) => {
                verdict.accepted.insert(name, acceptance);
            }
            None => verdict.blocking.push((*id, state)),
        }
    }
    verdict
}

impl Verdict {
    /// Why the blocking outcomes stop the install, and what the operator
    /// can do. A stopped run records nothing, so the command it names also
    /// has the outcomes this run accepted beyond `earlier`.
    pub fn blocking_reason(&self, earlier: &Acceptances) -> String {
        let blocking = &self.blocking;
        let mut parts: Vec<String> = [AcceptedState::NotDelivered, AcceptedState::Unverified]
            .into_iter()
            .filter_map(|state| {
                let names: Vec<&str> = blocking
                    .iter()
                    .filter(|(_, found)| *found == state)
                    .map(|(id, _)| id.name())
                    .collect();
                (!names.is_empty()).then(|| format!("{state}: {}", names.join(", ")))
            })
            .collect();
        if blocking.iter().any(|(id, _)| id.needed_to_function()) {
            parts.push(
                "an outcome needed to function cannot be accepted, fix the cluster".to_string(),
            );
        }
        let mut accept: Vec<&str> = blocking
            .iter()
            .filter(|(id, _)| !id.needed_to_function())
            .map(|(id, _)| id.name())
            .collect();
        if !accept.is_empty() {
            let accepted_now = self
                .accepted
                .iter()
                .filter(|(name, acceptance)| earlier.get(*name) != Some(*acceptance))
                .map(|(name, _)| name.as_str());
            accept.extend(accepted_now);
            parts.push(format!(
                "fix the cluster, or accept the hardening outcomes in one command with \
                 `instance add --accept {}`",
                accept.join(" --accept ")
            ));
        }
        parts.join("; ")
    }
}

/// Prints one line per outcome; `accepted` marks the hardening outcomes
/// the operator accepted, with the state they accepted.
pub fn print_report(
    out: &mut dyn Write,
    namespace: &str,
    outcomes: &[Outcome],
    accepted: &Acceptances,
) -> Result<()> {
    let write = |error: std::io::Error| AdminError::Failed(error.to_string());
    writeln!(out, "Cluster contract of {namespace}:").map_err(write)?;
    let width = OutcomeId::ALL
        .iter()
        .map(|id| id.name().len())
        .max()
        .unwrap_or_default();
    for outcome in outcomes {
        let result = match &outcome.finding {
            Finding::Delivered => "delivered".to_string(),
            Finding::NotDelivered(reason) => format!("not delivered: {reason}"),
            Finding::Unverified(reason) => format!("unverified: {reason}"),
            Finding::NotApplicable(reason) => format!("not applicable: {reason}"),
        };
        let acceptance = accepted
            .get(outcome.id.name())
            .filter(|_| !outcome.id.needed_to_function())
            .zip(outcome.finding.missing())
            .map(|(acceptance, state)| {
                let only = if acceptance.covers(state) {
                    ""
                } else {
                    "only "
                };
                format!(
                    " (accepted {only}as {} {})",
                    acceptance.state, acceptance.at
                )
            })
            .unwrap_or_default();
        writeln!(
            out,
            "  {:<width$} {:<10} {}",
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
pub fn run(
    cluster: &dyn Cluster,
    config: &AdminConfig,
    user: &str,
    out: &mut dyn Write,
) -> Result<()> {
    let (name, _) = registered_instance(cluster, user)?;
    let accepted = cluster
        .registry()?
        .remove(user)
        .map(|entry| entry.accepted)
        .unwrap_or_default();
    let checked = check_configuration(&InstanceConfig::live(cluster, &name.namespace)?)?;
    let mut outcomes = pre_install(cluster, &checked);
    outcomes.extend(post_install(cluster, config, &name, &checked, out)?);
    print_report(out, &name.namespace, &outcomes, &accepted)?;
    let verdict = verdict(&outcomes, &accepted, &BTreeSet::new());
    if verdict.blocking.is_empty() {
        return Ok(());
    }
    Err(AdminError::Failed(format!(
        "{}: {}",
        name.namespace,
        verdict.blocking_reason(&accepted)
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
    fn only_a_refused_impersonation_leads_to_a_probe_pod() {
        for (message, refused) in [
            ("Error from server (Forbidden): not allowed to impersonate service account", true),
            ("serviceaccounts \"narsor-controller\" is forbidden: User \"bob\" cannot impersonate resource \"serviceaccounts\" in API group \"\" in the namespace \"ns\"", true),
            ("Unable to connect to the server: dial tcp: i/o timeout", false),
            ("pods is forbidden: User \"bob\" cannot create resource \"pods\"", false),
        ] {
            assert_eq!(impersonation_refused(message), refused, "{message}");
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
