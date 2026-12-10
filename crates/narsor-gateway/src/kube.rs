//! The gateway's few Kubernetes calls, over plain reqwest like the
//! controller's (`narsor_shared::kube_access`): the registry ConfigMap in its
//! own namespace, and per instance the two Deployments (read, and scaled
//! through `deployments/scale` only), the state ConfigMap
//! `narsor-gateway-state` and the Secret `narsor-gateway-secret`.
//!
//! Everything read from an instance namespace is the user's to change:
//! values are parsed defensively and never trusted beyond that instance.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine as _;
use narsor_shared::kube_access::{ClusterAccess, TokenSource};
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};

/// The instance server's Deployment.
pub const SERVER_DEPLOYMENT: &str = "narsor-server";
/// The instance controller's Deployment.
pub const CONTROLLER_DEPLOYMENT: &str = "narsor-controller";
/// The gateway's state of an instance, in the instance namespace.
pub const STATE_CONFIGMAP: &str = "narsor-gateway-state";
/// The Secret the instance's internal routes check.
pub const GATEWAY_SECRET: &str = "narsor-gateway-secret";
/// The key of the secret in [`GATEWAY_SECRET`].
pub const GATEWAY_SECRET_KEY: &str = "secret";
/// State keys.
pub const OWNER_ISS: &str = "owner-iss";
pub const OWNER_SUB: &str = "owner-sub";
pub const WAKE_AT: &str = "wake-at";

/// Longest one API request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// A failed Kubernetes call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KubeError(pub String);

impl fmt::Display for KubeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for KubeError {}

/// The future of a [`KubeApi`] call.
pub type KubeFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, KubeError>> + Send + 'a>>;

/// What the gateway reads of a Deployment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeploymentView {
    /// `spec.replicas`; absent counts as 1 (the Kubernetes default).
    pub replicas: u32,
    /// Pods still up: the larger of `status.readyReplicas` and
    /// `status.availableReplicas` (absent counts as 0).
    pub running: u32,
}

/// The Kubernetes calls the gateway makes.
pub trait KubeApi: Send + Sync {
    /// The registry: user → instance namespace. A missing ConfigMap is an
    /// empty fleet.
    fn registry(&self) -> KubeFuture<'_, BTreeMap<String, String>>;
    /// The Deployment `name` in `namespace`, `None` when it does not exist.
    fn deployment<'a>(
        &'a self,
        namespace: &'a str,
        name: &'a str,
    ) -> KubeFuture<'a, Option<DeploymentView>>;
    /// Sets the replicas of a Deployment through its `scale` subresource.
    fn scale<'a>(&'a self, namespace: &'a str, name: &'a str, replicas: u32) -> KubeFuture<'a, ()>;
    /// The `data` of the instance's state ConfigMap; missing is empty.
    fn state<'a>(&'a self, namespace: &'a str) -> KubeFuture<'a, BTreeMap<String, String>>;
    /// Merges `entries` into the state ConfigMap's `data`; `None` deletes.
    fn write_state<'a>(
        &'a self,
        namespace: &'a str,
        entries: &'a BTreeMap<String, Option<String>>,
    ) -> KubeFuture<'a, ()>;
    /// The instance's gateway secret, `None` when it has none.
    fn gateway_secret<'a>(&'a self, namespace: &'a str) -> KubeFuture<'a, Option<String>>;
}

/// Whether `text` is a DNS label (a namespace or a user name).
pub fn is_dns_label(text: &str) -> bool {
    let bytes = text.as_bytes();
    let alnum = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    !bytes.is_empty()
        && bytes.len() <= 63
        && bytes.first().is_some_and(alnum)
        && bytes.last().is_some_and(alnum)
        && bytes.iter().all(|b| alnum(b) || *b == b'-')
}

/// The usable entries of the registry's `data`: user and namespace both
/// DNS labels; others are logged and left out, so no value can reach a URL
/// path unchecked.
pub fn registry_entries(data: BTreeMap<String, String>) -> BTreeMap<String, String> {
    data.into_iter()
        .filter(|(user, namespace)| {
            let usable = is_dns_label(user) && is_dns_label(namespace);
            if !usable {
                tracing::warn!(user = ?user, namespace = ?namespace, "gateway: registry entry is not a DNS label, ignored");
            }
            usable
        })
        .collect()
}

/// The API server over HTTP.
pub struct HttpKube {
    http: reqwest::Client,
    base: String,
    token: TokenSource,
    namespace: String,
    registry: String,
}

impl fmt::Debug for HttpKube {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpKube")
            .field("base", &self.base)
            .field("namespace", &self.namespace)
            .field("registry", &self.registry)
            .finish_non_exhaustive()
    }
}

impl HttpKube {
    /// A client for `access`; `access.namespace` holds the registry
    /// ConfigMap `registry`.
    pub fn new(access: &ClusterAccess, registry: impl Into<String>) -> Result<Self, String> {
        let http = access.http_client(
            reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none()),
        )?;
        Ok(Self {
            http,
            base: access.api_server.trim_end_matches('/').to_string(),
            token: access.token.clone(),
            namespace: access.namespace.clone(),
            registry: registry.into(),
        })
    }

    /// One call; `Ok(None)` on 404.
    async fn call(
        &self,
        method: Method,
        path: &str,
        patch: Option<&Value>,
    ) -> Result<Option<Value>, KubeError> {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header("Accept", "application/json");
        if let Some(token) = self.token.read().map_err(KubeError)? {
            request = request.bearer_auth(token);
        }
        if let Some(patch) = patch {
            request = request
                .header("Content-Type", "application/merge-patch+json")
                .body(patch.to_string());
        }
        let response = request
            .send()
            .await
            .map_err(|error| KubeError(format!("the Kubernetes API is unreachable: {error}")))?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let bytes = response.bytes().await.map_err(|error| {
            KubeError(format!("the Kubernetes API answer was cut off: {error}"))
        })?;
        if !status.is_success() {
            let message = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|body| {
                    body.get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_default();
            return Err(KubeError(format!("{path}: HTTP {status}: {message:?}")));
        }
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| KubeError(format!("{path}: not JSON: {error}")))
    }

    fn require_namespace(namespace: &str) -> Result<(), KubeError> {
        if is_dns_label(namespace) {
            Ok(())
        } else {
            Err(KubeError(format!("{namespace:?} is not a namespace name")))
        }
    }
}

/// The string entries of a ConfigMap's `data`.
fn string_data(object: Option<Value>) -> BTreeMap<String, String> {
    object
        .as_ref()
        .and_then(|object| object.get("data"))
        .and_then(Value::as_object)
        .map(|data| {
            data.iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

impl KubeApi for HttpKube {
    fn registry(&self) -> KubeFuture<'_, BTreeMap<String, String>> {
        Box::pin(async move {
            let path = format!(
                "/api/v1/namespaces/{}/configmaps/{}",
                self.namespace, self.registry
            );
            Ok(registry_entries(string_data(
                self.call(Method::GET, &path, None).await?,
            )))
        })
    }

    fn deployment<'a>(
        &'a self,
        namespace: &'a str,
        name: &'a str,
    ) -> KubeFuture<'a, Option<DeploymentView>> {
        Box::pin(async move {
            Self::require_namespace(namespace)?;
            let path = format!("/apis/apps/v1/namespaces/{namespace}/deployments/{name}");
            Ok(self.call(Method::GET, &path, None).await?.map(|object| {
                let count = |pointer: &str, absent: u32| {
                    object
                        .pointer(pointer)
                        .and_then(Value::as_u64)
                        .map_or(absent, |n| u32::try_from(n).unwrap_or(u32::MAX))
                };
                DeploymentView {
                    replicas: count("/spec/replicas", 1),
                    running: count("/status/readyReplicas", 0)
                        .max(count("/status/availableReplicas", 0)),
                }
            }))
        })
    }

    fn scale<'a>(&'a self, namespace: &'a str, name: &'a str, replicas: u32) -> KubeFuture<'a, ()> {
        Box::pin(async move {
            Self::require_namespace(namespace)?;
            let path = format!("/apis/apps/v1/namespaces/{namespace}/deployments/{name}/scale");
            let patch = json!({"spec": {"replicas": replicas}});
            match self.call(Method::PATCH, &path, Some(&patch)).await? {
                Some(_) => Ok(()),
                None => Err(KubeError(format!("{path}: not found"))),
            }
        })
    }

    fn state<'a>(&'a self, namespace: &'a str) -> KubeFuture<'a, BTreeMap<String, String>> {
        Box::pin(async move {
            Self::require_namespace(namespace)?;
            let path = format!("/api/v1/namespaces/{namespace}/configmaps/{STATE_CONFIGMAP}");
            Ok(string_data(self.call(Method::GET, &path, None).await?))
        })
    }

    fn write_state<'a>(
        &'a self,
        namespace: &'a str,
        entries: &'a BTreeMap<String, Option<String>>,
    ) -> KubeFuture<'a, ()> {
        Box::pin(async move {
            Self::require_namespace(namespace)?;
            let path = format!("/api/v1/namespaces/{namespace}/configmaps/{STATE_CONFIGMAP}");
            let patch = json!({ "data": entries });
            match self.call(Method::PATCH, &path, Some(&patch)).await? {
                Some(_) => Ok(()),
                None => Err(KubeError(format!("{path}: not found"))),
            }
        })
    }

    fn gateway_secret<'a>(&'a self, namespace: &'a str) -> KubeFuture<'a, Option<String>> {
        Box::pin(async move {
            Self::require_namespace(namespace)?;
            let path = format!("/api/v1/namespaces/{namespace}/secrets/{GATEWAY_SECRET}");
            let Some(object) = self.call(Method::GET, &path, None).await? else {
                return Ok(None);
            };
            let Some(encoded) = object
                .pointer(&format!("/data/{GATEWAY_SECRET_KEY}"))
                .and_then(Value::as_str)
            else {
                return Ok(None);
            };
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|_| KubeError(format!("{path}: the secret is not base64")))?;
            let secret = String::from_utf8(bytes)
                .map_err(|_| KubeError(format!("{path}: the secret is not text")))?;
            Ok(Some(secret.trim().to_string()))
        })
    }
}

/// An in-memory cluster for tests: it keeps what the gateway reads and
/// writes, and records every change in order.
#[derive(Debug, Default)]
pub struct MemoryKube {
    inner: Mutex<MemoryState>,
}

#[derive(Debug, Default)]
struct MemoryState {
    registry: BTreeMap<String, String>,
    deployments: BTreeMap<(String, String), u32>,
    states: BTreeMap<String, BTreeMap<String, String>>,
    secrets: BTreeMap<String, String>,
    secret_reads: BTreeMap<String, usize>,
    calls: Vec<String>,
    fail_scale: bool,
    /// `(namespace, name)` → reads left before a scaled-down Deployment's
    /// Pods are gone, and the lag to apply at the next scale-down.
    stop_lag: BTreeMap<(String, String), (u32, u32)>,
}

impl MemoryKube {
    fn with<T>(&self, f: impl FnOnce(&mut MemoryState) -> T) -> T {
        f(&mut self.inner.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// Registers `user`'s instance in `namespace`.
    pub fn set_registry(&self, user: &str, namespace: &str) {
        self.with(|s| s.registry.insert(user.into(), namespace.into()));
    }

    /// Creates or sets a Deployment.
    pub fn set_deployment(&self, namespace: &str, name: &str, replicas: u32) {
        self.with(|s| {
            s.deployments
                .insert((namespace.into(), name.into()), replicas)
        });
    }

    /// Sets one state key.
    pub fn set_state(&self, namespace: &str, key: &str, value: &str) {
        self.with(|s| {
            s.states
                .entry(namespace.into())
                .or_default()
                .insert(key.into(), value.into())
        });
    }

    /// Sets the gateway secret of `namespace`.
    pub fn set_secret(&self, namespace: &str, secret: &str) {
        self.with(|s| s.secrets.insert(namespace.into(), secret.into()));
    }

    /// After a scale to 0, the Deployment `name` still reports one running
    /// Pod for `reads` reads (its Pod shutting down).
    pub fn set_stop_lag(&self, namespace: &str, name: &str, reads: u32) {
        self.with(|s| {
            s.stop_lag
                .insert((namespace.into(), name.into()), (0, reads))
        });
    }

    /// Every scale call fails from now on (`true`) or works again.
    pub fn fail_scale(&self, fail: bool) {
        self.with(|s| s.fail_scale = fail);
    }

    /// The replicas of a Deployment.
    pub fn replicas(&self, namespace: &str, name: &str) -> Option<u32> {
        self.with(|s| s.deployments.get(&(namespace.into(), name.into())).copied())
    }

    /// The state ConfigMap's data.
    pub fn state_of(&self, namespace: &str) -> BTreeMap<String, String> {
        self.with(|s| s.states.get(namespace).cloned().unwrap_or_default())
    }

    /// How often the gateway secret of `namespace` was read.
    pub fn secret_reads(&self, namespace: &str) -> usize {
        self.with(|s| s.secret_reads.get(namespace).copied().unwrap_or(0))
    }

    /// The changes, in order: `write_state <ns>`, `scale <ns> <name> <n>`.
    pub fn calls(&self) -> Vec<String> {
        self.with(|s| s.calls.clone())
    }

    /// Forgets the recorded changes.
    pub fn clear_calls(&self) {
        self.with(|s| s.calls.clear());
    }
}

impl KubeApi for MemoryKube {
    fn registry(&self) -> KubeFuture<'_, BTreeMap<String, String>> {
        let registry = self.with(|s| s.registry.clone());
        Box::pin(async move { Ok(registry_entries(registry)) })
    }

    fn deployment<'a>(
        &'a self,
        namespace: &'a str,
        name: &'a str,
    ) -> KubeFuture<'a, Option<DeploymentView>> {
        let view = self.with(|s| {
            let key = (namespace.to_string(), name.to_string());
            let replicas = *s.deployments.get(&key)?;
            let mut running = replicas;
            if let Some((left, _)) = s.stop_lag.get_mut(&key) {
                if *left > 0 {
                    *left -= 1;
                    running = 1;
                    if *left == 0 {
                        s.calls.push(format!("gone {namespace} {name}"));
                    }
                }
            }
            Some(DeploymentView { replicas, running })
        });
        Box::pin(async move { Ok(view) })
    }

    fn scale<'a>(&'a self, namespace: &'a str, name: &'a str, replicas: u32) -> KubeFuture<'a, ()> {
        let result = self.with(|s| {
            if s.fail_scale {
                return Err(KubeError("scale refused".into()));
            }
            let key = (namespace.to_string(), name.to_string());
            if !s.deployments.contains_key(&key) {
                return Err(KubeError(format!("{namespace}/{name}: not found")));
            }
            if replicas == 0 {
                if let Some((left, lag)) = s.stop_lag.get_mut(&key) {
                    *left = *lag;
                }
            }
            s.deployments.insert(key, replicas);
            s.calls.push(format!("scale {namespace} {name} {replicas}"));
            Ok(())
        });
        Box::pin(async move { result })
    }

    fn state<'a>(&'a self, namespace: &'a str) -> KubeFuture<'a, BTreeMap<String, String>> {
        let state = self.state_of(namespace);
        Box::pin(async move { Ok(state) })
    }

    fn write_state<'a>(
        &'a self,
        namespace: &'a str,
        entries: &'a BTreeMap<String, Option<String>>,
    ) -> KubeFuture<'a, ()> {
        self.with(|s| {
            let data = s.states.entry(namespace.into()).or_default();
            for (key, value) in entries {
                match value {
                    Some(value) => data.insert(key.clone(), value.clone()),
                    None => data.remove(key),
                };
            }
            s.calls.push(format!("write_state {namespace}"));
        });
        Box::pin(async move { Ok(()) })
    }

    fn gateway_secret<'a>(&'a self, namespace: &'a str) -> KubeFuture<'a, Option<String>> {
        let secret = self.with(|s| {
            *s.secret_reads.entry(namespace.into()).or_default() += 1;
            s.secrets.get(namespace).cloned()
        });
        Box::pin(async move { Ok(secret) })
    }
}
