//! An in-memory [`Cluster`] that records every change it is asked for.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use narsor_protocol::internal::BootstrapStatus;
use serde_json::{json, Value};

use super::{
    created_by_narsor_admin, Cluster, Deployment, DryRun, Identity, Pvc, RegistryEntry, Release,
    CREATED_BY, CREATED_BY_LABEL,
};
use crate::probe_pod::tests::answer_line;
use crate::{AdminError, Result};

/// One change, in the order it was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    Namespace {
        name: String,
        labels: BTreeMap<String, String>,
        annotations: BTreeMap<String, String>,
    },
    ApplyManifests(String),
    Secret(String),
    Helm {
        install: bool,
        server: String,
        controller: String,
    },
    Rollout(String),
    GatewayHelm {
        release: String,
        image: String,
    },
    RegistrySet(String),
    RegistryRemove(String),
    Uninstall(String),
    DeleteNamespace(String),
    DeletePvcs(Vec<String>),
    DeleteTaskObjects(String),
    DeleteCreatedSecrets(String),
    CreatePod(String),
}

/// What the cluster delivers of the cluster contract, and how it answers
/// `doctor`. The default delivers every outcome.
pub struct FakeContract {
    /// The `reclaimPolicy` of every StorageClass.
    pub reclaim_policy: &'static str,
    /// Admission lets the controller create a privileged Pod.
    pub privileged_allowed: bool,
    /// Admission lets the controller create a Pod with a `hostPath` volume.
    pub host_path_allowed: bool,
    /// Admission lets the controller delete its state PVC.
    pub state_pvc_delete_allowed: bool,
    /// Admission lets the controller create a Pod where a container other
    /// than `egress-init` adds a capability.
    pub net_admin_allowed: bool,
    /// Admission lets the controller create a task Pod without the init
    /// containers `egress-init` and `egress-filter`.
    pub pod_without_filter_allowed: bool,
    /// Admission lets the owner delete the NetworkPolicy
    /// `narsor-site-task-egress`.
    pub site_egress_delete_allowed: bool,
    /// Admission refuses a Pod with a `projected` volume of a ConfigMap, the
    /// volume of the component files.
    pub component_files_refused: bool,
    /// A quota refuses every Pod the controller creates.
    pub quota_refuses_pods: bool,
    /// The cluster refuses to impersonate the controller, with this message.
    pub impersonation_refused: Option<&'static str>,
    /// The cluster refuses to impersonate the owner's subjects, with this
    /// message.
    pub owner_impersonation_refused: Option<&'static str>,
    /// A quota refuses the probe Pod.
    pub quota_refuses_probe_pod: bool,
    /// The probe Pod does not end in time.
    pub probe_pod_hangs: bool,
    /// The NetworkPolicies of every namespace.
    pub network_policies: Vec<Value>,
    /// The ResourceQuotas of every namespace.
    pub quotas: Vec<Value>,
    /// The LimitRanges of every namespace.
    pub limit_ranges: Vec<Value>,
    /// Appended to the rendered and the live `backend.yaml`.
    pub backend_yaml_extra: String,
}

impl Default for FakeContract {
    fn default() -> Self {
        Self {
            reclaim_policy: "Delete",
            privileged_allowed: false,
            host_path_allowed: false,
            state_pvc_delete_allowed: false,
            net_admin_allowed: false,
            pod_without_filter_allowed: false,
            site_egress_delete_allowed: false,
            component_files_refused: false,
            quota_refuses_pods: false,
            impersonation_refused: None,
            owner_impersonation_refused: None,
            quota_refuses_probe_pod: false,
            probe_pod_hangs: false,
            network_policies: vec![json!({
                "metadata": {"name": "narsor-site-task-egress"},
                "spec": {
                    "podSelector": {
                        "matchLabels": {"app.kubernetes.io/managed-by": "narsor"},
                        "matchExpressions": [{
                            "key": "narsor.dev/component",
                            "operator": "In",
                            "values": ["workload", "reader"],
                        }],
                    },
                    "policyTypes": ["Egress"],
                },
            })],
            quotas: Vec::new(),
            limit_ranges: Vec::new(),
            backend_yaml_extra: String::new(),
        }
    }
}

/// The message an admission webhook refuses with.
const ADMISSION_DENIAL: &str =
    "admission webhook \"validate.kyverno.svc-fail\" denied the request: refused by policy";

/// The objects the instance chart renders for `values`: the seeded
/// ConfigMap and the two Deployments, in the chart's shape. A `null` in
/// `values` removes a default, as in Helm.
fn rendered(values: &Value, contract: &FakeContract) -> Vec<Value> {
    let storage_class = values["storageClass"].as_str().unwrap_or("narsor-delete");
    let max_cpu = values["backend"]["maxResources"]["cpuMillicores"]
        .as_u64()
        .unwrap_or(2000);
    let backend = format!(
        "storage_class: {storage_class}\nworkload_service_account: narsor-task\n\
         max_task_resources: {{ cpu_millicores: {max_cpu}, memory_mib: 4096 }}\n{}",
        contract.backend_yaml_extra
    );
    let container = |name: &str, set: &Value, mut resources: Value| {
        for kind in ["requests", "limits"] {
            for (resource, value) in set["resources"][kind].as_object().into_iter().flatten() {
                resources[kind][resource] = value.clone();
            }
        }
        json!({"name": name, "resources": resources})
    };
    let deployment = |name: &str, init: Vec<Value>, container: Value| {
        json!({
            "kind": "Deployment",
            "metadata": {"name": name},
            "spec": {"template": {"spec": {
                "initContainers": init,
                "containers": [container],
            }}},
        })
    };
    let secrets = container(
        "observer-secrets",
        &values["server"]["secretsInit"],
        json!({
            "requests": {"cpu": "50m", "memory": "64Mi"},
            "limits": {"cpu": "250m", "memory": "128Mi"},
        }),
    );
    let server = container(
        "server",
        &values["server"],
        json!({"requests": {"cpu": "50m", "memory": "128Mi"}, "limits": {"memory": "1Gi"}}),
    );
    let mut controller = container(
        "controller",
        &values["controller"],
        json!({"requests": {"cpu": "50m", "memory": "64Mi"}, "limits": {"memory": "256Mi"}}),
    );
    controller["env"] = json!([
        {"name": "NARSOR_RUNTIME_BUNDLE", "value": image(values, "runtime")},
        {"name": "NARSOR_EGRESS_INIT_IMAGE", "value": image(values, "egressInit")},
        {"name": "NARSOR_EGRESS_FILTER_IMAGE", "value": image(values, "egressFilter")},
    ]);
    vec![
        json!({
            "kind": "ConfigMap",
            "metadata": {"name": "narsor-controller-config"},
            "data": {"backend.yaml": backend},
        }),
        deployment("narsor-server", vec![secrets], server),
        deployment("narsor-controller", Vec::new(), controller),
    ]
}

fn kind_name(object: &Value) -> (String, String) {
    (
        object["kind"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase(),
        object["metadata"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
    )
}

/// One key, its value, and the Secret's labels.
pub type FakeSecret = (String, String, BTreeMap<String, String>);

#[derive(Default)]
pub struct FakeCluster {
    pub ops: RefCell<Vec<Op>>,
    pub releases: RefCell<BTreeMap<String, (Release, Value)>>,
    pub namespaces: RefCell<BTreeMap<String, BTreeMap<String, String>>>,
    /// `(namespace, name)` → `(key, value, labels)`.
    pub secrets: RefCell<BTreeMap<(String, String), FakeSecret>>,
    pub deployments: RefCell<BTreeMap<(String, String), Deployment>>,
    pub registry: RefCell<BTreeMap<String, RegistryEntry>>,
    /// `namespace` → the PVCs Narsor made in it.
    pub pvcs: RefCell<BTreeMap<String, Vec<Pvc>>>,
    pub gateway: RefCell<BTreeMap<String, BTreeMap<String, String>>>,
    /// The bootstrap status each namespace answers.
    pub statuses: RefCell<BTreeMap<String, BootstrapStatus>>,
    /// Fails the n-th Helm upgrade (1-based).
    pub fail_helm_call: Cell<Option<usize>>,
    helm_calls: Cell<usize>,
    /// Fails the next call of this method once (`registry_set`,
    /// `rollout_status`, `can_i`, `delete_pod`, `delete_probe_pods`).
    pub fail_once: Cell<Option<&'static str>>,
    /// What the cluster delivers of the cluster contract.
    pub contract: RefCell<FakeContract>,
    /// `namespace` → the chart's objects installed there.
    pub installed: RefCell<BTreeMap<String, Vec<Value>>>,
    /// `(namespace, name)` → the probe Pods.
    pub probe_pods: RefCell<BTreeMap<(String, String), Value>>,
    /// The task Pods the cluster dry-ran, directly or for a probe Pod.
    pub dry_run_pods: RefCell<Vec<Value>>,
}

impl FakeCluster {
    pub fn ops(&self) -> Vec<Op> {
        self.ops.borrow().clone()
    }

    fn record(&self, op: Op) {
        self.ops.borrow_mut().push(op);
    }

    pub fn set_status(&self, namespace: &str, status: BootstrapStatus) {
        self.statuses
            .borrow_mut()
            .insert(namespace.to_string(), status);
    }

    /// A Namespace somebody else made.
    pub fn foreign_namespace(&self, namespace: &str) {
        self.namespaces
            .borrow_mut()
            .insert(namespace.to_string(), BTreeMap::new());
    }

    /// A Secret somebody else made.
    pub fn foreign_secret(&self, namespace: &str, secret: &str, key: &str, value: &str) {
        self.secrets.borrow_mut().insert(
            (namespace.to_string(), secret.to_string()),
            (key.to_string(), value.to_string(), BTreeMap::new()),
        );
    }

    fn fail(&self, method: &str) -> Result<()> {
        if self.fail_once.get() == Some(method) {
            self.fail_once.set(None);
            return Err(AdminError::Cluster(format!("{method}: connection lost")));
        }
        Ok(())
    }

    /// The replicas of `namespace`'s server Deployment.
    pub fn server_replicas(&self, namespace: &str) -> Option<i32> {
        self.deployments
            .borrow()
            .get(&(namespace.to_string(), "narsor-server".to_string()))
            .map(|deployment| deployment.replicas)
    }

    pub fn set_replicas(&self, namespace: &str, replicas: i32) {
        for ((ns, _), deployment) in self.deployments.borrow_mut().iter_mut() {
            if ns == namespace {
                deployment.replicas = replicas;
            }
        }
    }
}

fn image(values: &Value, key: &str) -> String {
    values["images"][key]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

impl Cluster for FakeCluster {
    fn helm_upgrade_gateway(
        &self,
        gateway: &crate::config::GatewayRelease,
        image: &str,
        _description: &str,
    ) -> Result<()> {
        self.record(Op::GatewayHelm {
            release: gateway.release.clone(),
            image: image.to_string(),
        });
        Ok(())
    }

    fn release(&self, release: &str) -> Result<Option<Release>> {
        Ok(self.releases.borrow().get(release).map(|(r, _)| r.clone()))
    }

    fn release_values(&self, release: &str) -> Result<Value> {
        self.releases
            .borrow()
            .get(release)
            .map(|(_, values)| values.clone())
            .ok_or_else(|| AdminError::Cluster(format!("helm get values: {release} not found")))
    }

    fn helm_upgrade(
        &self,
        release: &str,
        values: &Value,
        description: &str,
        install: bool,
    ) -> Result<()> {
        let call = self.helm_calls.get() + 1;
        self.helm_calls.set(call);
        if self.fail_helm_call.get() == Some(call) {
            return Err(AdminError::Cluster("helm: timed out".to_string()));
        }
        if !install && !self.releases.borrow().contains_key(release) {
            return Err(AdminError::Cluster(format!(
                "{release} has no deployed releases"
            )));
        }
        let was_held = self
            .releases
            .borrow()
            .get(release)
            .is_some_and(|(_, old)| old["held"] == true);
        let held = values["held"] == true;
        let (server, controller) = (image(values, "server"), image(values, "controller"));
        self.record(Op::Helm {
            install,
            server: server.clone(),
            controller: controller.clone(),
        });
        self.releases.borrow_mut().insert(
            release.to_string(),
            (
                Release {
                    status: "deployed".to_string(),
                    description: description.to_string(),
                },
                values.clone(),
            ),
        );
        let namespace = values["namespace"].as_str().unwrap_or_default().to_string();
        self.pvcs
            .borrow_mut()
            .entry(namespace.clone())
            .or_insert_with(|| {
                ["narsor-server-data", "narsor-controller-state"]
                    .map(|name| Pvc {
                        name: name.to_string(),
                        size: "10Gi".to_string(),
                    })
                    .to_vec()
            });
        // The chart writes a ConfigMap the user owns only once.
        let mut objects = rendered(values, &self.contract.borrow());
        let mut installed = self.installed.borrow_mut();
        for old in installed.remove(&namespace).into_iter().flatten() {
            if old["kind"] == "ConfigMap" {
                objects.retain(|object| kind_name(object) != kind_name(&old));
                objects.push(old);
            }
        }
        installed.insert(namespace.clone(), objects);
        let mut deployments = self.deployments.borrow_mut();
        for (name, image) in [("narsor-server", server), ("narsor-controller", controller)] {
            let deployment = deployments
                .entry((namespace.clone(), name.to_string()))
                .or_insert(Deployment {
                    replicas: 1,
                    annotations: BTreeMap::new(),
                    images: Vec::new(),
                });
            // A held release renders replicas 0; leaving the hold drops
            // the rendered count, which Helm resets to the default of one.
            // Otherwise no rendered replicas: an upgrade keeps the count.
            if held {
                deployment.replicas = 0;
            } else if was_held {
                deployment.replicas = 1;
            }
            deployment.images = vec![image];
        }
        Ok(())
    }

    fn helm_uninstall(&self, release: &str) -> Result<()> {
        self.releases.borrow_mut().remove(release);
        self.record(Op::Uninstall(release.to_string()));
        Ok(())
    }

    fn ensure_namespace(
        &self,
        namespace: &str,
        labels: &BTreeMap<String, String>,
        annotations: &BTreeMap<String, String>,
    ) -> Result<()> {
        self.namespaces
            .borrow_mut()
            .entry(namespace.to_string())
            .or_default()
            .extend(labels.clone());
        self.record(Op::Namespace {
            name: namespace.to_string(),
            labels: labels.clone(),
            annotations: annotations.clone(),
        });
        Ok(())
    }

    fn apply_manifests(&self, namespace: &str, _dir: &Path) -> Result<()> {
        self.record(Op::ApplyManifests(namespace.to_string()));
        Ok(())
    }

    fn namespace_labels(&self, namespace: &str) -> Result<Option<BTreeMap<String, String>>> {
        Ok(self.namespaces.borrow().get(namespace).cloned())
    }

    fn secret_labels(
        &self,
        namespace: &str,
        secret: &str,
    ) -> Result<Option<BTreeMap<String, String>>> {
        Ok(self
            .secrets
            .borrow()
            .get(&(namespace.to_string(), secret.to_string()))
            .map(|(_, _, labels)| labels.clone()))
    }

    fn create_secret_if_absent(
        &self,
        namespace: &str,
        secret: &str,
        key: &str,
        value: &str,
    ) -> Result<bool> {
        self.record(Op::Secret(secret.to_string()));
        let mut secrets = self.secrets.borrow_mut();
        let id = (namespace.to_string(), secret.to_string());
        if secrets.contains_key(&id) {
            return Ok(false);
        }
        let labels = BTreeMap::from([(CREATED_BY_LABEL.to_string(), CREATED_BY.to_string())]);
        secrets.insert(id, (key.to_string(), value.to_string(), labels));
        Ok(true)
    }

    fn read_secret(&self, namespace: &str, secret: &str, key: &str) -> Result<Option<String>> {
        Ok(self
            .secrets
            .borrow()
            .get(&(namespace.to_string(), secret.to_string()))
            .filter(|(k, _, _)| k == key)
            .map(|(_, v, _)| v.clone()))
    }

    fn deployment(&self, namespace: &str, name: &str) -> Result<Option<Deployment>> {
        self.fail("deployment")?;
        Ok(self
            .deployments
            .borrow()
            .get(&(namespace.to_string(), name.to_string()))
            .cloned())
    }

    fn rollout_status(&self, _namespace: &str, name: &str, _timeout: Duration) -> Result<()> {
        self.fail("rollout_status")?;
        self.record(Op::Rollout(name.to_string()));
        Ok(())
    }

    fn data_summary(&self, namespace: &str) -> Result<Vec<String>> {
        Ok(if self.namespaces.borrow().contains_key(namespace) {
            vec![
                "PVC narsor-server-data (10Gi)".to_string(),
                "Secret narsor-gateway-secret".to_string(),
            ]
        } else {
            Vec::new()
        })
    }

    fn delete_namespace(&self, namespace: &str) -> Result<()> {
        self.namespaces.borrow_mut().remove(namespace);
        self.record(Op::DeleteNamespace(namespace.to_string()));
        Ok(())
    }

    fn narsor_pvcs(&self, namespace: &str) -> Result<Vec<Pvc>> {
        Ok(self
            .pvcs
            .borrow()
            .get(namespace)
            .cloned()
            .unwrap_or_default())
    }

    fn delete_pvcs(&self, namespace: &str, pvcs: &[String]) -> Result<()> {
        if let Some(existing) = self.pvcs.borrow_mut().get_mut(namespace) {
            existing.retain(|pvc| !pvcs.contains(&pvc.name));
        }
        self.record(Op::DeletePvcs(pvcs.to_vec()));
        Ok(())
    }

    fn registry(&self) -> Result<BTreeMap<String, RegistryEntry>> {
        Ok(self.registry.borrow().clone())
    }

    fn registry_set(&self, user: &str, entry: &RegistryEntry) -> Result<()> {
        self.fail("registry_set")?;
        self.registry
            .borrow_mut()
            .insert(user.to_string(), entry.clone());
        self.record(Op::RegistrySet(user.to_string()));
        Ok(())
    }

    fn registry_remove(&self, user: &str) -> Result<()> {
        self.registry.borrow_mut().remove(user);
        self.record(Op::RegistryRemove(user.to_string()));
        Ok(())
    }

    fn internal_get(
        &self,
        namespace: &str,
        path: &str,
        _bearer: &str,
    ) -> Result<Option<(u16, String)>> {
        let asleep = self
            .deployments
            .borrow()
            .get(&(namespace.to_string(), "narsor-server".to_string()))
            .is_some_and(|d| d.replicas == 0);
        if asleep {
            return Ok(None);
        }
        if path.ends_with("/bootstrap-status") {
            return Ok(self
                .statuses
                .borrow()
                .get(namespace)
                .map(|status| (200, serde_json::to_string(status).unwrap())));
        }
        Ok(Some((404, String::new())))
    }

    fn gateway_state(&self, namespace: &str) -> Result<BTreeMap<String, String>> {
        self.fail("gateway_state")?;
        Ok(self
            .gateway
            .borrow()
            .get(namespace)
            .cloned()
            .unwrap_or_default())
    }

    fn delete_task_objects(&self, namespace: &str) -> Result<()> {
        self.record(Op::DeleteTaskObjects(namespace.to_string()));
        Ok(())
    }

    fn delete_created_secrets(&self, namespace: &str) -> Result<()> {
        self.secrets
            .borrow_mut()
            .retain(|(ns, _), (_, _, labels)| ns != namespace || !created_by_narsor_admin(labels));
        self.record(Op::DeleteCreatedSecrets(namespace.to_string()));
        Ok(())
    }

    fn render_chart(&self, _release: &str, values: &Value) -> Result<Vec<Value>> {
        Ok(rendered(values, &self.contract.borrow()))
    }

    fn object(&self, namespace: Option<&str>, kind: &str, name: &str) -> Result<Option<Value>> {
        let Some(namespace) = namespace else {
            return Ok((kind == "storageclass").then(|| {
                json!({"metadata": {"name": name}, "reclaimPolicy": self.contract.borrow().reclaim_policy})
            }));
        };
        if kind == "persistentvolumeclaim" {
            return Ok(self
                .narsor_pvcs(namespace)?
                .into_iter()
                .find(|pvc| pvc.name == name)
                .map(|pvc| json!({"metadata": {"name": pvc.name}})));
        }
        Ok(self
            .installed
            .borrow()
            .get(namespace)
            .into_iter()
            .flatten()
            .find(|object| kind_name(object) == (kind.to_string(), name.to_string()))
            .cloned())
    }

    fn objects(&self, _namespace: &str, kind: &str) -> Result<Vec<Value>> {
        let contract = self.contract.borrow();
        Ok(match kind {
            "networkpolicy" => contract.network_policies.clone(),
            "resourcequota" => contract.quotas.clone(),
            "limitrange" => contract.limit_ranges.clone(),
            _ => Vec::new(),
        })
    }

    fn can_i(&self, _namespace: &str, _verb: &str, _resource: &str, _user: &str) -> Result<bool> {
        self.fail("can_i")?;
        match self.contract.borrow().impersonation_refused {
            Some(message) => Err(AdminError::Cluster(message.to_string())),
            None => Ok(true),
        }
    }

    fn dry_run_create(&self, _namespace: &str, manifest: &Value, _user: &str) -> Result<DryRun> {
        if let Some(message) = self.contract.borrow().impersonation_refused {
            return Ok(DryRun::Refused(message.to_string()));
        }
        Ok(self.admit_task_pod(manifest))
    }

    /// The controller's service account and the owner's subjects are
    /// impersonated under different rights.
    fn dry_run_delete(
        &self,
        namespace: &str,
        kind: &str,
        name: &str,
        identity: &Identity,
    ) -> Result<DryRun> {
        let contract = self.contract.borrow();
        let controller = identity.user.ends_with(":narsor-controller");
        let refused = if controller {
            contract.impersonation_refused
        } else {
            contract.owner_impersonation_refused
        };
        if let Some(message) = refused {
            return Ok(DryRun::Refused(message.to_string()));
        }
        drop(contract);
        self.admit_delete(namespace, kind, name)
    }

    fn create_pod(&self, manifest: &Value) -> Result<()> {
        let key = |field: &str| manifest["metadata"][field].as_str().unwrap().to_string();
        self.record(Op::CreatePod(key("name")));
        if self.contract.borrow().quota_refuses_probe_pod {
            return Err(AdminError::Cluster(
                "pods \"p\" is forbidden: exceeded quota: narsor-quota".to_string(),
            ));
        }
        self.probe_pods
            .borrow_mut()
            .insert((key("namespace"), key("name")), manifest.clone());
        Ok(())
    }

    /// Answers the requests of the probe Pod by the same contract as the
    /// impersonated ones.
    fn finished_pod_log(&self, namespace: &str, name: &str, _timeout: Duration) -> Result<String> {
        if self.contract.borrow().probe_pod_hangs {
            return Err(AdminError::Cluster("ImagePullBackOff".to_string()));
        }
        let pods = self.probe_pods.borrow();
        let env = &pods[&(namespace.to_string(), name.to_string())]["spec"]["containers"][0]["env"];
        let variable = |name: &str| {
            let variables = env.as_array().unwrap();
            let variable = variables.iter().find(|variable| variable["name"] == name);
            variable.unwrap()["value"].as_str().unwrap().to_string()
        };
        let pod = |name: &str| self.admit_task_pod(&serde_json::from_str(&variable(name)).unwrap());
        let state_pvc = variable("PROBE_STATE_PVC");
        Ok([
            ("control", pod("PROBE_CONTROL")),
            ("privileged", pod("PROBE_PRIVILEGED")),
            ("host-path", pod("PROBE_HOST_PATH")),
            ("net-admin", pod("PROBE_NET_ADMIN")),
            ("without-filter", pod("PROBE_WITHOUT_FILTER")),
            (
                "state-pvc",
                self.admit_delete(namespace, "persistentvolumeclaim", &state_pvc)?,
            ),
        ]
        .map(|(name, answer)| match answer {
            DryRun::Accepted => answer_line(name, 201, ""),
            DryRun::Refused(message) => {
                answer_line(name, 403, &json!({"message": message}).to_string())
            }
        })
        .concat())
    }

    fn delete_pod(&self, namespace: &str, name: &str) -> Result<()> {
        self.fail("delete_pod")?;
        self.probe_pods
            .borrow_mut()
            .remove(&(namespace.to_string(), name.to_string()));
        Ok(())
    }

    fn delete_probe_pods(&self, namespace: &str) -> Result<()> {
        self.fail("delete_probe_pods")?;
        self.probe_pods
            .borrow_mut()
            .retain(|(pod_namespace, _), _| pod_namespace != namespace);
        Ok(())
    }
}

/// What the contract's admission answers the controller.
impl FakeCluster {
    fn admit_task_pod(&self, manifest: &Value) -> DryRun {
        self.dry_run_pods.borrow_mut().push(manifest.clone());
        let contract = self.contract.borrow();
        let spec = &manifest["spec"];
        let privileged = spec["containers"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|container| container["securityContext"]["privileged"] == true);
        let volumes = || spec["volumes"].as_array().into_iter().flatten();
        let host_path = volumes().any(|volume| volume.get("hostPath").is_some());
        let init_containers = || spec["initContainers"].as_array().into_iter().flatten();
        let added_capability = spec["containers"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(init_containers().filter(|container| container["name"] != "egress-init"))
            .any(|container| {
                container["securityContext"]["capabilities"]["add"]
                    .as_array()
                    .is_some_and(|added| !added.is_empty())
            });
        let filter = ["egress-init", "egress-filter"]
            .iter()
            .all(|name| init_containers().any(|container| container["name"] == *name));
        let component_files = volumes()
            .filter_map(|volume| volume["projected"]["sources"].as_array())
            .flatten()
            .any(|source| source.get("configMap").is_some());
        if contract.quota_refuses_pods {
            DryRun::Refused(
                "pods \"x\" is forbidden: exceeded quota: narsor-quota, requested: \
                 limits.memory=4Gi"
                    .to_string(),
            )
        } else if (privileged && !contract.privileged_allowed)
            || (host_path && !contract.host_path_allowed)
            || (component_files && contract.component_files_refused)
            || (added_capability && !contract.net_admin_allowed)
            || (!filter && !contract.pod_without_filter_allowed)
        {
            DryRun::Refused(ADMISSION_DENIAL.to_string())
        } else {
            DryRun::Accepted
        }
    }

    fn admit_delete(&self, namespace: &str, kind: &str, name: &str) -> Result<DryRun> {
        let contract = self.contract.borrow();
        let (exists, allowed) = if kind == "networkpolicy" {
            let exists = contract
                .network_policies
                .iter()
                .any(|policy| policy["metadata"]["name"] == name);
            (exists, contract.site_egress_delete_allowed)
        } else {
            let exists = self.object(Some(namespace), kind, name)?.is_some();
            (exists, contract.state_pvc_delete_allowed)
        };
        if !exists {
            return Ok(DryRun::Refused(format!("{kind} \"{name}\" not found")));
        }
        Ok(if allowed {
            DryRun::Accepted
        } else {
            DryRun::Refused(ADMISSION_DENIAL.to_string())
        })
    }
}
