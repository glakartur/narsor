//! An in-memory [`Cluster`] that records every change it is asked for.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use narsor_protocol::internal::BootstrapStatus;
use serde_json::Value;

use super::{Cluster, Deployment, Pvc, RegistryEntry, Release, CREATED_BY, CREATED_BY_LABEL};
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
    /// `rollout_status`).
    pub fail_once: Cell<Option<&'static str>>,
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
        Ok(self
            .releases
            .borrow()
            .get(release)
            .map(|(_, values)| values.clone())
            .unwrap_or(Value::Null))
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
        let mut deployments = self.deployments.borrow_mut();
        for (name, image) in [("narsor-server", server), ("narsor-controller", controller)] {
            let deployment = deployments
                .entry((namespace.clone(), name.to_string()))
                .or_insert(Deployment {
                    replicas: 1,
                    annotations: BTreeMap::new(),
                    images: Vec::new(),
                });
            // No rendered replicas: an upgrade keeps the count.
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
}
