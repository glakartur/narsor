//! An in-memory stand-in for the Kubernetes API the adapter uses, with a
//! "kubelet" that runs a runner program for every Pod (U5, AE2).
//!
//! It sits at the adapter's boundary with the infrastructure: it implements
//! [`KubeTransport`], the one HTTP exchange, so the adapter's own client
//! code (paths, bodies, status categorization) runs for real while no
//! socket, server or timer exists.
//!
//! # The API
//!
//! Exactly the endpoints and verbs the controller's RBAC grants
//! (`deploy/kubernetes/controller-rbac.yaml`): Pods and PVCs get, create
//! and delete, Pods also list and watch; Secrets create, and patch of the
//! task Secret and `narsor-observer-secrets` by name (a read, a delete or
//! a patch of another Secret answers 403, as RBAC would); ConfigMaps list, create
//! and delete, and get and update of the task egress allowlist by its name
//! only. Creates answer 409
//! `AlreadyExists` for a taken name, deletes honour a UID precondition
//! (409 on mismatch), and a missing object is a 404 `Status`. Every request
//! and every created object is recorded for the tests to inspect.
//!
//! # The Pod watch
//!
//! Every change of a Pod — created, marked for deletion, started, ended,
//! gone — gets a new `resourceVersion` and an event in the mock's history,
//! which every open watch delivers from the version it started at (filtered
//! by its label selector). A test can end the open watches, make the
//! history too old for them (410 Gone, sent as an `ERROR` event as API
//! servers do), or refuse list and watch as an RBAC without them would; it
//! sees how often the Pods were listed and watched.
//!
//! # The kubelet
//!
//! It does what a node would, but deterministically: it advances once at
//! the start of every API request (and on [`MockCluster::tick`]), never on
//! a timer, so what a test observes depends only on the calls it makes.
//!
//! * a Pending Pod whose volumes all exist is "started": its volumes are
//!   materialized as directories (the PVC as a per-claim directory, the
//!   launch Secret, projected secrets and projected ConfigMaps as files,
//!   `emptyDir`s empty), the
//!   main container's command and arguments are taken *from the Pod spec*
//!   with every mount path rewritten to its directory, and the program the
//!   mock was started with runs them (the contract suite's stub runner). So
//!   the contract suite exercises the generated Pod, not a parallel
//!   description of it. Init containers are not run — the program stands
//!   in for the runtime bundle;
//! * a runner that exits makes its Pod `Succeeded` or `Failed` with the
//!   exit code (128 + signal when killed, like a container runtime);
//! * a Pod with a `deletionTimestamp` has its runner killed and disappears
//!   (unless a test holds it),
//!   taking the Secrets it owns with it (garbage collection);
//! * a PVC with a `deletionTimestamp` disappears once no Pod mounts it
//!   (`kubernetes.io/pvc-protection`) — or not at all while a test holds
//!   it, to model a slow deprovisioner.

#![allow(dead_code)]

use base64::Engine as _;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::Notify;

use narsor_controller::kubernetes::client::{
    BodyType, KubeTransport, Method, StatusCode, TransportFuture, WatchAnswer, WatchStream,
};
use narsor_controller::kubernetes::manifest::RUNNER_CONTAINER;
use narsor_controller::kubernetes::{KubernetesBackend, KubernetesBackendConfig};
use narsor_controller_runtime::backend::BackendResult;
use narsor_model::domain::task_egress::ALLOWLIST_CONFIG_MAP;

/// Namespace of the mock cluster.
pub const NAMESPACE: &str = "narsor-user";

/// Storage class the tests configure; the mock cluster does not model classes.
pub const DELETE_CLASS: &str = "narsor-delete";

/// One patch sent, as sent.
#[derive(Debug, Clone, PartialEq)]
pub struct Patch {
    pub path: String,
    pub content_type: String,
    pub body: Value,
}

/// The Secrets whose patch the Role allows by name, unless a test names
/// others.
pub const PATCHABLE_SECRETS: [&str; 2] = ["narsor-task-secrets", "narsor-observer-secrets"];

/// One recorded API request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// HTTP method.
    pub method: String,
    /// Path.
    pub path: String,
    /// Response status.
    pub status: u16,
}

#[derive(Default)]
struct ClusterState {
    pods: BTreeMap<String, Value>,
    pvcs: BTreeMap<String, Value>,
    secrets: BTreeMap<String, Value>,
    config_maps: BTreeMap<String, Value>,
    runners: HashMap<String, Runner>,
    requests: Vec<Request>,
    created: Vec<Value>,
    next_version: u64,
    hold_pvc_deletion: bool,
    hold_pod_deletion: bool,
    kubelet: bool,
    fail_requests: u32,
    refuse_pods_for_quota: bool,
    /// Every Pod change as a watch event, by its resourceVersion.
    pod_events: Vec<(u64, Value)>,
    /// A watch from a version below this one is answered 410 Gone.
    watch_floor: u64,
    /// Bumped to end every open watch.
    watch_ends: u64,
    forbid_pod_watch: bool,
    /// When the Pods were listed, on the tokio clock (paused in a test
    /// that drives time).
    pod_lists: Vec<tokio::time::Instant>,
    /// When a Pod watch was opened, on the tokio clock.
    pod_watches: Vec<tokio::time::Instant>,
    /// Every patch sent.
    patches: Vec<Patch>,
    /// The Secrets the Role lets the controller patch; empty is
    /// [`PATCHABLE_SECRETS`].
    patchable_secrets: Vec<String>,
    /// A patch of a Secret is refused as an RBAC without the right would.
    refuse_secret_patch: bool,
    /// A write of a Secret is refused by an admission webhook with this
    /// message.
    secret_admission_refusal: Option<String>,
}

struct Runner {
    uid: String,
    child: Child,
}

impl ClusterState {
    fn may_patch_secret(&self, name: &str) -> bool {
        if self.refuse_secret_patch {
            return false;
        }
        if self.patchable_secrets.is_empty() {
            PATCHABLE_SECRETS.contains(&name)
        } else {
            self.patchable_secrets.iter().any(|allowed| allowed == name)
        }
    }
}

/// The mock cluster: API server plus kubelet.
pub struct MockCluster {
    state: Mutex<ClusterState>,
    /// Tells the open watches that the history grew or they must end.
    watch_notify: Notify,
    scratch: PathBuf,
    program: PathBuf,
}

impl std::fmt::Debug for MockCluster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MockCluster")
    }
}

impl KubeTransport for MockCluster {
    fn send<'a>(
        &'a self,
        method: Method,
        path: &'a str,
        body: Option<&'a Value>,
        body_type: BodyType,
    ) -> TransportFuture<'a, BackendResult<(StatusCode, Value)>> {
        if method == Method::PATCH {
            self.lock().patches.push(Patch {
                path: path.to_string(),
                content_type: body_type.content_type().to_string(),
                body: body.cloned().unwrap_or(Value::Null),
            });
        }
        let answer = self.handle(method, path, body.cloned());
        Box::pin(async move { Ok(answer) })
    }

    fn watch<'a>(
        &'a self,
        path: &'a str,
        _timeout: Duration,
    ) -> TransportFuture<'a, BackendResult<WatchAnswer<'a>>> {
        let answer = self.open_watch(path);
        Box::pin(async move { Ok(answer) })
    }
}

/// One open watch of the mock's Pods.
struct MockWatch<'a> {
    cluster: &'a MockCluster,
    /// The last version delivered.
    cursor: u64,
    /// The `watch_ends` it started under.
    ends: u64,
    selector: Vec<(String, String)>,
    /// Answers 410 Gone first, then ends.
    expired: bool,
    done: bool,
}

impl MockWatch<'_> {
    async fn next(&mut self) -> BackendResult<Option<Value>> {
        loop {
            let notified = self.cluster.watch_notify.notified();
            let mut notified = std::pin::pin!(notified);
            notified.as_mut().enable();
            {
                let state = self.cluster.lock();
                if self.done || state.watch_ends != self.ends {
                    return Ok(None);
                }
                if self.expired {
                    self.done = true;
                    let (_, gone) = status(StatusCode::GONE, "Expired", "too old resource version");
                    return Ok(Some(json!({ "type": "ERROR", "object": gone })));
                }
                let next = state.pod_events.iter().find(|(version, event)| {
                    *version > self.cursor && selects(&self.selector, &event["object"])
                });
                if let Some((version, event)) = next {
                    self.cursor = *version;
                    return Ok(Some(event.clone()));
                }
            }
            notified.await;
        }
    }
}

impl WatchStream for MockWatch<'_> {
    fn next_event(&mut self) -> TransportFuture<'_, BackendResult<Option<Value>>> {
        Box::pin(self.next())
    }
}

impl MockCluster {
    /// A mock cluster. With `kubelet`, Pods run `program …`; without, they
    /// stay Pending.
    pub fn start(scratch: &Path, program: impl Into<PathBuf>, kubelet: bool) -> Arc<Self> {
        fs::create_dir_all(scratch).expect("scratch");
        let state = ClusterState {
            kubelet,
            ..ClusterState::default()
        };
        Arc::new(Self {
            state: Mutex::new(state),
            watch_notify: Notify::new(),
            scratch: scratch.to_path_buf(),
            program: program.into(),
        })
    }

    /// An adapter working against this cluster.
    pub fn backend(self: &Arc<Self>, config: KubernetesBackendConfig) -> KubernetesBackend {
        KubernetesBackend::with_transport(
            Arc::clone(self) as Arc<dyn KubeTransport>,
            NAMESPACE,
            config,
        )
        .expect("adapter")
    }

    /// Lets the kubelet act once, as it does before every request.
    pub fn tick(&self) {
        self.tick_locked(&mut self.lock());
        self.watch_notify.notify_waiters();
    }

    fn lock(&self) -> MutexGuard<'_, ClusterState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // -- inspection and control ---------------------------------------------

    /// Every request so far.
    pub fn requests(&self) -> Vec<Request> {
        self.lock().requests.clone()
    }

    /// Requests that would change the cluster.
    pub fn mutations(&self) -> Vec<Request> {
        self.requests()
            .into_iter()
            .filter(|request| request.method != "GET")
            .collect()
    }

    /// Every object a create was accepted for, as sent.
    pub fn created(&self) -> Vec<Value> {
        self.lock().created.clone()
    }

    /// Created objects of one kind.
    pub fn created_of(&self, kind: &str) -> Vec<Value> {
        self.created()
            .into_iter()
            .filter(|object| object["kind"] == kind)
            .collect()
    }

    /// The current Pod of that name.
    pub fn pod(&self, name: &str) -> Option<Value> {
        self.lock().pods.get(name).cloned()
    }

    /// The current PVC of that name.
    pub fn pvc(&self, name: &str) -> Option<Value> {
        self.lock().pvcs.get(name).cloned()
    }

    /// Names of the current Secrets.
    pub fn secret_names(&self) -> Vec<String> {
        self.lock().secrets.keys().cloned().collect()
    }

    /// The current Secret of that name.
    pub fn secret(&self, name: &str) -> Option<Value> {
        self.lock().secrets.get(name).cloned()
    }

    /// Adds an Opaque Secret that no controller made, with `data` (base64
    /// values).
    pub fn seed_secret_data(&self, name: &str, data: Value) {
        self.lock().secrets.insert(
            name.to_string(),
            json!({
                "apiVersion": "v1",
                "kind": "Secret",
                "type": "Opaque",
                "metadata": { "name": name, "uid": uuid::Uuid::new_v4().to_string() },
                "data": data,
            }),
        );
    }

    /// Every patch sent so far.
    pub fn patches(&self) -> Vec<Patch> {
        self.lock().patches.clone()
    }

    /// The Secrets the Role lets the controller patch, instead of
    /// [`PATCHABLE_SECRETS`].
    pub fn allow_secret_patches(&self, names: &[&str]) {
        self.lock().patchable_secrets = names.iter().map(|name| name.to_string()).collect();
    }

    /// Refuses every patch of a Secret as an RBAC without the right would.
    pub fn refuse_secret_patch(&self) {
        self.lock().refuse_secret_patch = true;
    }

    /// Refuses every write of a Secret as an admission webhook would, with
    /// `message`.
    pub fn refuse_secret_writes_by_admission(&self, message: &str) {
        self.lock().secret_admission_refusal = Some(message.to_string());
    }

    /// The current ConfigMaps by their names.
    pub fn config_maps(&self) -> BTreeMap<String, Value> {
        self.lock().config_maps.clone()
    }

    /// Adds a ConfigMap that no controller of Narsor made.
    pub fn seed_config_map(&self, name: &str) {
        self.lock().config_maps.insert(
            name.to_string(),
            json!({ "metadata": { "name": name, "uid": uuid::Uuid::new_v4().to_string() } }),
        );
    }

    /// The node reports that the program of the Pod ended with success.
    pub fn end_pod(&self, name: &str) {
        let mut state = self.lock();
        let pod = state.pods.get_mut(name).expect("the Pod");
        pod["status"]["phase"] = "Succeeded".into();
        pod_changed(&mut state, "MODIFIED", name);
        drop(state);
        self.watch_notify.notify_waiters();
    }

    /// The directory with the ConfigMaps of the projected volume `volume` of
    /// `pod`, as a kubelet makes it; `None` while one of them is missing.
    pub fn project_config_maps(&self, pod: &Value, volume: &str) -> Option<PathBuf> {
        let state = self.lock();
        let volumes = pod["spec"]["volumes"].as_array()?;
        let volume = volumes.iter().find(|found| found["name"] == volume)?;
        let path = self.scratch.join(uuid::Uuid::new_v4().to_string());
        for source in volume["projected"]["sources"].as_array()? {
            for (file, bytes) in config_map_files(&state, &source["configMap"])? {
                write_file(&path.join(file), &bytes).expect("write the volume");
            }
        }
        Some(path)
    }

    /// Names of the current Pods.
    pub fn pod_names(&self) -> Vec<String> {
        self.lock().pods.keys().cloned().collect()
    }

    /// Adds a Secret of the trust namespace (a tool credential).
    pub fn seed_secret(&self, name: &str, data: &[(&str, &str)]) {
        let data: serde_json::Map<String, Value> = data
            .iter()
            .map(|(key, value)| (key.to_string(), Value::String(value.to_string())))
            .collect();
        self.lock().secrets.insert(
            name.to_string(),
            json!({ "metadata": { "name": name, "uid": uuid::Uuid::new_v4().to_string() }, "stringData": data }),
        );
    }

    /// While held, deleted PVCs stay Terminating.
    pub fn hold_pvc_deletion(&self, hold: bool) {
        self.lock().hold_pvc_deletion = hold;
    }

    /// While held, deleted Pods stay Terminating (a slow shutdown).
    pub fn hold_pod_deletion(&self, hold: bool) {
        self.lock().hold_pod_deletion = hold;
    }

    /// The next `count` API requests fail with HTTP 503.
    pub fn fail_requests(&self, count: u32) {
        self.lock().fail_requests = count;
    }

    /// Deletes a Pod behind the controller's back (an eviction, an operator
    /// with kubectl).
    pub fn evict(&self, name: &str) -> bool {
        let mut state = self.lock();
        let Some(pod) = state.pods.get_mut(name) else {
            return false;
        };
        pod["metadata"]["deletionTimestamp"] = Value::String(now());
        pod_changed(&mut state, "MODIFIED", name);
        drop(state);
        self.watch_notify.notify_waiters();
        true
    }

    /// The node reports the Pod's runner ended with `code` (128 + 9 for a
    /// kill), without the kubelet running anything.
    pub fn fail_pod(&self, name: &str, code: i32) -> bool {
        let mut state = self.lock();
        let Some(pod) = state.pods.get_mut(name) else {
            return false;
        };
        pod["status"] = json!({
            "phase": "Failed",
            "containerStatuses": [{
                "name": RUNNER_CONTAINER,
                "state": { "terminated": { "exitCode": code } },
            }],
        });
        pod_changed(&mut state, "MODIFIED", name);
        drop(state);
        self.watch_notify.notify_waiters();
        true
    }

    /// Sets the `status` of a Pod, as its node and the scheduler report it.
    pub fn set_pod_status(&self, name: &str, pod_status: Value) -> bool {
        let mut state = self.lock();
        let Some(pod) = state.pods.get_mut(name) else {
            return false;
        };
        pod["status"] = pod_status;
        pod_changed(&mut state, "MODIFIED", name);
        drop(state);
        self.watch_notify.notify_waiters();
        true
    }

    /// While set, a Pod create is refused as a namespace ResourceQuota
    /// without room refuses it.
    pub fn refuse_pods_for_quota(&self, refuse: bool) {
        self.lock().refuse_pods_for_quota = refuse;
    }

    /// Ends every open Pod watch, as an API server restart would.
    pub fn end_pod_watches(&self) {
        self.lock().watch_ends += 1;
        self.watch_notify.notify_waiters();
    }

    /// Deletes a Pod while the open watches end and every version seen so
    /// far becomes too old (410 Gone): no watch delivers the change.
    pub fn evict_unwatched(&self, name: &str) -> bool {
        let mut state = self.lock();
        let Some(pod) = state.pods.get_mut(name) else {
            return false;
        };
        pod["metadata"]["deletionTimestamp"] = Value::String(now());
        pod_changed(&mut state, "MODIFIED", name);
        state.watch_ends += 1;
        state.watch_floor = state.next_version;
        drop(state);
        self.watch_notify.notify_waiters();
        true
    }

    /// While set, listing and watching Pods answer 403, as a Role without
    /// those verbs would.
    pub fn forbid_pod_watch(&self, forbid: bool) {
        self.lock().forbid_pod_watch = forbid;
    }

    /// How often the Pods were listed.
    pub fn pod_lists(&self) -> usize {
        self.lock().pod_lists.len()
    }

    /// When the Pods were listed, in order.
    pub fn pod_list_times(&self) -> Vec<tokio::time::Instant> {
        self.lock().pod_lists.clone()
    }

    /// How often a Pod watch was opened.
    pub fn pod_watches(&self) -> usize {
        self.lock().pod_watches.len()
    }

    /// When a Pod watch was opened, in order.
    pub fn pod_watch_times(&self) -> Vec<tokio::time::Instant> {
        self.lock().pod_watches.clone()
    }

    /// The Pod's node stops reporting (a partition): the Pod's phase turns
    /// `Unknown` while its runner keeps running. The runner's end, should
    /// it come, is still reported.
    pub fn partition(&self, name: &str) -> bool {
        let mut state = self.lock();
        let Some(pod) = state.pods.get_mut(name) else {
            return false;
        };
        pod["status"]["phase"] = Value::String("Unknown".into());
        pod_changed(&mut state, "MODIFIED", name);
        drop(state);
        self.watch_notify.notify_waiters();
        true
    }

    /// Kills the runner of a Pod (an OOM kill, a crash).
    pub fn kill_runner(&self, name: &str) -> bool {
        let state = self.lock();
        let Some(runner) = state.runners.get(name) else {
            return false;
        };
        // SAFETY: signalling the process group the kubelet created.
        unsafe {
            libc::kill(-(runner.child.id() as libc::pid_t), libc::SIGKILL);
        }
        true
    }

    /// Kills every runner.
    pub fn shutdown(&self) {
        let mut state = self.lock();
        for runner in state.runners.values_mut() {
            // SAFETY: as above.
            unsafe {
                libc::kill(-(runner.child.id() as libc::pid_t), libc::SIGKILL);
            }
            let _ = runner.child.wait();
        }
        state.runners.clear();
    }

    /// The local directory standing in for a PVC.
    pub fn volume_dir(&self, claim: &str) -> Option<PathBuf> {
        let uid = self.pvc(claim)?["metadata"]["uid"].as_str()?.to_string();
        Some(self.scratch.join("volumes").join(uid))
    }

    // -- the API -------------------------------------------------------------

    fn record(&self, state: &mut ClusterState, method: &Method, path: &str, status: StatusCode) {
        state.requests.push(Request {
            method: method.to_string(),
            path: path.to_string(),
            status: status.as_u16(),
        });
    }

    fn handle(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut state = self.lock();
        self.tick_locked(&mut state);
        let (status, answer) = self.answer(&mut state, &method, path, body);
        self.record(&mut state, &method, path, status);
        drop(state);
        self.watch_notify.notify_waiters();
        (status, answer)
    }

    fn open_watch(&self, path: &str) -> WatchAnswer<'_> {
        let mut state = self.lock();
        state.pod_watches.push(tokio::time::Instant::now());
        let forbidden = state.forbid_pod_watch
            || parse(path).map(|(_, plural, name)| (plural, name)) != Some(("pods", None))
            || query(path, "watch").as_deref() != Some("true");
        if forbidden {
            let (code, body) = status(StatusCode::FORBIDDEN, "Forbidden", "RBAC: not granted");
            self.record(&mut state, &Method::GET, path, code);
            return WatchAnswer::Refused(code, body);
        }
        self.record(&mut state, &Method::GET, path, StatusCode::OK);
        let from = query(path, "resourceVersion")
            .and_then(|version| version.parse::<u64>().ok())
            .unwrap_or(0);
        WatchAnswer::Events(Box::new(MockWatch {
            cluster: self,
            cursor: from,
            ends: state.watch_ends,
            selector: selector(path),
            expired: from < state.watch_floor,
            done: false,
        }))
    }

    fn answer(
        &self,
        state: &mut ClusterState,
        method: &Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let Some((namespace, plural, name)) = parse(path) else {
            return status(StatusCode::NOT_FOUND, "NotFound", "no such endpoint");
        };
        if state.fail_requests > 0 {
            state.fail_requests -= 1;
            return status(
                StatusCode::SERVICE_UNAVAILABLE,
                "ServiceUnavailable",
                "injected",
            );
        }
        if namespace.is_some_and(|namespace| namespace != NAMESPACE) {
            return status(StatusCode::FORBIDDEN, "Forbidden", "outside the namespace");
        }
        let forbidden = || status(StatusCode::FORBIDDEN, "Forbidden", "RBAC: not granted");
        match (plural, method.clone(), name) {
            ("pods", Method::GET, None) => {
                state.pod_lists.push(tokio::time::Instant::now());
                if state.forbid_pod_watch {
                    return forbidden();
                }
                let selector = selector(path);
                let items: Vec<Value> = state
                    .pods
                    .values()
                    .filter(|pod| selects(&selector, pod))
                    .cloned()
                    .collect();
                (
                    StatusCode::OK,
                    json!({
                        "kind": "PodList",
                        "apiVersion": "v1",
                        "metadata": { "resourceVersion": state.next_version.to_string() },
                        "items": items,
                    }),
                )
            }
            // Listed by their labels, made and removed.
            ("configmaps", Method::GET, None) => {
                let selector = selector(path);
                let items: Vec<&Value> = state
                    .config_maps
                    .values()
                    .filter(|config_map| selects(&selector, config_map))
                    .collect();
                let list = json!({ "kind": "ConfigMapList", "apiVersion": "v1", "items": items });
                (StatusCode::OK, list)
            }
            // Read and replaced by name: only the task egress allowlist, as
            // the Role's resourceNames allow.
            ("configmaps", Method::GET, Some(name)) if name == ALLOWLIST_CONFIG_MAP => {
                match state.config_maps.get(name) {
                    Some(object) => (StatusCode::OK, object.clone()),
                    None => not_found(name),
                }
            }
            ("configmaps", Method::PUT, Some(name)) if name == ALLOWLIST_CONFIG_MAP => {
                let Some(mut object) = body else {
                    return status(StatusCode::BAD_REQUEST, "BadRequest", "no body");
                };
                let Some(current) = state.config_maps.get(name) else {
                    return not_found(name);
                };
                let version = &object["metadata"]["resourceVersion"];
                if !version.is_null() && *version != current["metadata"]["resourceVersion"] {
                    return status(StatusCode::CONFLICT, "Conflict", "the object has changed");
                }
                state.next_version += 1;
                object["metadata"]["uid"] = current["metadata"]["uid"].clone();
                object["metadata"]["resourceVersion"] = state.next_version.to_string().into();
                state.config_maps.insert(name.to_string(), object.clone());
                (StatusCode::OK, object)
            }
            ("configmaps", Method::DELETE, Some(name)) => {
                let Some(object) = state.config_maps.get(name) else {
                    return not_found(name);
                };
                let uid = body
                    .as_ref()
                    .and_then(|body| body.pointer("/preconditions/uid"));
                if uid.is_some_and(|uid| *uid != object["metadata"]["uid"]) {
                    return status(StatusCode::CONFLICT, "Conflict", "uid precondition failed");
                }
                (
                    StatusCode::OK,
                    state.config_maps.remove(name).unwrap_or_default(),
                )
            }
            ("secrets", Method::POST, None) => {
                if let Some(message) = &state.secret_admission_refusal {
                    let message = format!("admission webhook \"narsor\" denied the request: {message}");
                    return status(StatusCode::FORBIDDEN, "Forbidden", &message);
                }
                self.create(state, "secrets", body)
            }
            // The controller may patch, by name, the task Secret and the
            // automations' Secret (its Role): one key with a JSON merge patch.
            ("secrets", Method::PATCH, Some(name)) if state.may_patch_secret(name) => {
                self.patch_secret(state, name, body)
            }
            // It never reads, lists, watches, updates or deletes one, the
            // profile Secret included.
            ("secrets", Method::PATCH, Some(name)) => status(
                StatusCode::FORBIDDEN,
                "Forbidden",
                &format!(
                    "secrets \"{name}\" is forbidden: User \"system:serviceaccount:{NAMESPACE}:narsor-controller\" cannot patch resource \"secrets\" in API group \"\" in the namespace \"{NAMESPACE}\""
                ),
            ),
            ("secrets", _, _) => forbidden(),
            ("pods", Method::POST, None) if state.refuse_pods_for_quota => status(
                StatusCode::FORBIDDEN,
                "Forbidden",
                "pods \"task-1\" is forbidden: exceeded quota: narsor-quota, requested: \
                 limits.memory=512Mi, used: limits.memory=1792Mi, limited: limits.memory=2Gi",
            ),
            ("pods" | "persistentvolumeclaims" | "configmaps", Method::POST, None) => {
                self.create(state, plural, body)
            }
            ("pods" | "persistentvolumeclaims", Method::GET, Some(name)) => {
                match objects(state, plural).get(name) {
                    Some(object) => (StatusCode::OK, object.clone()),
                    None => not_found(name),
                }
            }
            ("pods" | "persistentvolumeclaims", Method::DELETE, Some(name)) => {
                let precondition = body
                    .as_ref()
                    .and_then(|body| body.pointer("/preconditions/uid"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let Some(object) = objects(state, plural).get_mut(name) else {
                    return not_found(name);
                };
                if precondition.is_some_and(|uid| object["metadata"]["uid"] != uid.as_str()) {
                    return status(StatusCode::CONFLICT, "Conflict", "uid precondition failed");
                }
                if object["metadata"]["deletionTimestamp"].is_null() {
                    object["metadata"]["deletionTimestamp"] = Value::String(now());
                    if plural == "pods" {
                        pod_changed(state, "MODIFIED", name);
                    }
                }
                let object = objects(state, plural)[name].clone();
                (StatusCode::OK, object)
            }
            _ => forbidden(),
        }
    }

    /// A JSON merge patch of the `data` of Secret `name`: a key set to
    /// `null` goes, any other is set.
    fn patch_secret(
        &self,
        state: &mut ClusterState,
        name: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        if let Some(message) = &state.secret_admission_refusal {
            let message = format!("admission webhook \"narsor\" denied the request: {message}");
            return status(StatusCode::FORBIDDEN, "Forbidden", &message);
        }
        let Some(patch) = body else {
            return status(StatusCode::BAD_REQUEST, "BadRequest", "no body");
        };
        state.next_version += 1;
        let version = state.next_version.to_string();
        let Some(secret) = state.secrets.get_mut(name) else {
            return not_found(name);
        };
        if let Some(changes) = patch.get("data").and_then(Value::as_object) {
            if !secret["data"].is_object() {
                secret["data"] = json!({});
            }
            let data = secret["data"].as_object_mut().expect("an object");
            for (key, value) in changes {
                if value.is_null() {
                    data.remove(key);
                } else {
                    data.insert(key.clone(), value.clone());
                }
            }
        }
        secret["metadata"]["resourceVersion"] = version.into();
        (StatusCode::OK, secret.clone())
    }

    fn create(
        &self,
        state: &mut ClusterState,
        plural: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let Some(mut object) = body else {
            return status(StatusCode::BAD_REQUEST, "BadRequest", "no body");
        };
        let Some(name) = object["metadata"]["name"].as_str().map(str::to_string) else {
            return status(StatusCode::UNPROCESSABLE_ENTITY, "Invalid", "no name");
        };
        if objects(state, plural).contains_key(&name) {
            return status(StatusCode::CONFLICT, "AlreadyExists", "already exists");
        }
        state.created.push(object.clone());
        state.next_version += 1;
        let uid = uuid::Uuid::new_v4().to_string();
        object["metadata"]["uid"] = Value::String(uid.clone());
        object["metadata"]["resourceVersion"] = Value::String(state.next_version.to_string());
        object["metadata"]["creationTimestamp"] = Value::String(now());
        match plural {
            "pods" => object["status"] = json!({ "phase": "Pending" }),
            "persistentvolumeclaims" => {
                object["status"] = json!({ "phase": "Bound" });
                let _ = fs::create_dir_all(self.scratch.join("volumes").join(&uid));
            }
            _ => {}
        }
        objects(state, plural).insert(name.clone(), object.clone());
        if plural == "pods" {
            pod_changed(state, "ADDED", &name);
        }
        (StatusCode::CREATED, object)
    }

    // -- the kubelet ---------------------------------------------------------

    fn tick_locked(&self, state: &mut ClusterState) {
        // Exits.
        let mut exited = Vec::new();
        for (name, runner) in state.runners.iter_mut() {
            if let Ok(Some(status)) = runner.child.try_wait() {
                use std::os::unix::process::ExitStatusExt;
                let code = status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(9));
                exited.push((name.clone(), runner.uid.clone(), code));
            }
        }
        for (name, uid, code) in exited {
            state.runners.remove(&name);
            if let Some(pod) = state.pods.get_mut(&name) {
                if pod["metadata"]["uid"] == uid.as_str() {
                    pod["status"] = json!({
                        "phase": if code == 0 { "Succeeded" } else { "Failed" },
                        "containerStatuses": [{
                            "name": RUNNER_CONTAINER,
                            "state": { "terminated": { "exitCode": code } },
                        }],
                    });
                    pod_changed(state, "MODIFIED", &name);
                }
            }
        }

        // Deletions.
        let deleting: Vec<(String, String)> = state
            .pods
            .iter()
            .filter(|(_, pod)| !pod["metadata"]["deletionTimestamp"].is_null())
            .map(|(name, pod)| {
                (
                    name.clone(),
                    pod["metadata"]["uid"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                )
            })
            .collect();
        for (name, uid) in deleting {
            if state.hold_pod_deletion {
                break;
            }
            if let Some(runner) = state.runners.get_mut(&name) {
                // SAFETY: the process group the kubelet created.
                unsafe {
                    libc::kill(-(runner.child.id() as libc::pid_t), libc::SIGKILL);
                }
                let _ = runner.child.wait();
                state.runners.remove(&name);
            }
            if let Some(pod) = state.pods.remove(&name) {
                state.next_version += 1;
                let version = state.next_version;
                state
                    .pod_events
                    .push((version, json!({ "type": "DELETED", "object": pod })));
            }
            state.secrets.retain(|_, secret| {
                !secret["metadata"]["ownerReferences"]
                    .as_array()
                    .is_some_and(|owners| owners.iter().any(|owner| owner["uid"] == uid.as_str()))
            });
        }
        if !state.hold_pvc_deletion {
            let mounted: Vec<String> = state.pods.values().flat_map(claims).collect();
            let gone: Vec<String> = state
                .pvcs
                .iter()
                .filter(|(name, pvc)| {
                    !pvc["metadata"]["deletionTimestamp"].is_null() && !mounted.contains(name)
                })
                .map(|(name, _)| name.clone())
                .collect();
            for name in gone {
                if let Some(pvc) = state.pvcs.remove(&name) {
                    if let Some(uid) = pvc["metadata"]["uid"].as_str() {
                        let _ = fs::remove_dir_all(self.scratch.join("volumes").join(uid));
                    }
                }
            }
        }

        // Starts.
        if !state.kubelet {
            return;
        }
        let pending: Vec<String> = state
            .pods
            .iter()
            .filter(|(name, pod)| {
                pod["status"]["phase"] == "Pending"
                    && pod["metadata"]["deletionTimestamp"].is_null()
                    && !state.runners.contains_key(*name)
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in pending {
            let pod = state.pods[&name].clone();
            match self.start_runner(state, &pod) {
                Ok(Some(child)) => {
                    let uid = pod["metadata"]["uid"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    state.runners.insert(name.clone(), Runner { uid, child });
                    state.pods.get_mut(&name).unwrap()["status"] = json!({
                        "phase": "Running",
                        "containerStatuses": [{ "name": RUNNER_CONTAINER, "state": { "running": {} } }],
                    });
                    pod_changed(state, "MODIFIED", &name);
                }
                // A volume is not there yet: try again next tick.
                Ok(None) => {}
                Err(error) => {
                    eprintln!("mock kubelet: cannot start {name}: {error}");
                    state.pods.get_mut(&name).unwrap()["status"] = json!({
                        "phase": "Failed",
                        "containerStatuses": [{
                            "name": RUNNER_CONTAINER,
                            "state": { "terminated": { "exitCode": 128 } },
                        }],
                    });
                    pod_changed(state, "MODIFIED", &name);
                }
            }
        }
    }

    /// Materializes the Pod's volumes and runs its main container's command
    /// with the mock's program; `None` while a volume source is missing.
    fn start_runner(&self, state: &ClusterState, pod: &Value) -> Result<Option<Child>, String> {
        use std::os::unix::process::CommandExt;

        let uid = pod["metadata"]["uid"].as_str().unwrap_or_default();
        let dir = self.scratch.join("pods").join(uid);
        let mut volumes: HashMap<String, PathBuf> = HashMap::new();
        for volume in pod["spec"]["volumes"].as_array().into_iter().flatten() {
            let name = volume["name"].as_str().unwrap_or_default().to_string();
            let path = dir.join(&name);
            if let Some(claim) = volume.pointer("/persistentVolumeClaim/claimName") {
                let Some(pvc) = state.pvcs.get(claim.as_str().unwrap_or_default()) else {
                    return Ok(None);
                };
                let claim_uid = pvc["metadata"]["uid"].as_str().unwrap_or_default();
                volumes.insert(name, self.scratch.join("volumes").join(claim_uid));
                continue;
            }
            let mut files: Vec<(String, Vec<u8>)> = Vec::new();
            if let Some(secret) = volume.pointer("/secret/secretName") {
                let Some(secret) = state.secrets.get(secret.as_str().unwrap_or_default()) else {
                    return Ok(None);
                };
                for (key, value) in secret["stringData"].as_object().into_iter().flatten() {
                    files.push((key.clone(), value.as_str().unwrap_or_default().into()));
                }
            }
            for source in volume
                .pointer("/projected/sources")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if source["configMap"].is_object() {
                    let Some(found) = config_map_files(state, &source["configMap"]) else {
                        return Ok(None);
                    };
                    files.extend(found);
                    continue;
                }
                let secret_name = source["secret"]["name"].as_str().unwrap_or_default();
                let Some(secret) = state.secrets.get(secret_name) else {
                    return Ok(None);
                };
                for item in source["secret"]["items"].as_array().into_iter().flatten() {
                    let key = item["key"].as_str().unwrap_or_default();
                    let Some(value) = secret["stringData"][key].as_str() else {
                        return Ok(None);
                    };
                    files.push((
                        item["path"].as_str().unwrap_or_default().to_string(),
                        value.into(),
                    ));
                }
            }
            fs::create_dir_all(&path).map_err(|e| e.to_string())?;
            for (file, value) in files {
                write_file(&path.join(file), &value).map_err(|e| e.to_string())?;
            }
            volumes.insert(name, path);
        }

        let container = pod["spec"]["containers"]
            .as_array()
            .and_then(|containers| containers.iter().find(|c| c["name"] == RUNNER_CONTAINER))
            .ok_or("no runner container")?;
        let mut mounts: Vec<(String, PathBuf)> = Vec::new();
        for mount in container["volumeMounts"].as_array().into_iter().flatten() {
            let volume = mount["name"].as_str().unwrap_or_default();
            let local = volumes
                .get(volume)
                .ok_or_else(|| format!("mount of unknown volume {volume}"))?;
            mounts.push((
                mount["mountPath"].as_str().unwrap_or_default().to_string(),
                local.clone(),
            ));
        }
        // Longest mount path first, so nested mounts win.
        mounts.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
        let rewrite = |arg: &str| -> String {
            for (mount, local) in &mounts {
                if arg == mount {
                    return local.display().to_string();
                }
                if let Some(rest) = arg.strip_prefix(&format!("{mount}/")) {
                    return local.join(rest).display().to_string();
                }
            }
            arg.to_string()
        };
        let command = container["command"][0].as_str().unwrap_or_default();
        if command != "/opt/narsor/bin/narsor-runner" {
            return Err(format!("unexpected command {command}"));
        }
        let args: Vec<String> = container["args"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|arg| rewrite(arg.as_str().unwrap_or_default()))
            .collect();
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let log = fs::File::create(dir.join("runner.log")).map_err(|e| e.to_string())?;
        let log_err = log.try_clone().map_err(|e| e.to_string())?;
        Command::new(&self.program)
            .args(&args)
            .env("RUST_LOG", "narsor=info")
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(log_err)
            .process_group(0)
            .spawn()
            .map(Some)
            .map_err(|e| e.to_string())
    }
}

/// The files that `source`, a ConfigMap source of a projected volume, puts
/// into the volume; `None` while the ConfigMap or one of its keys is missing.
fn config_map_files(state: &ClusterState, source: &Value) -> Option<Vec<(String, Vec<u8>)>> {
    let config_map = state.config_maps.get(source["name"].as_str()?)?;
    let items = source["items"].as_array()?.iter();
    items
        .map(|item| {
            let key = item["key"].as_str()?;
            let bytes = match config_map["data"][key].as_str() {
                Some(text) => text.as_bytes().to_vec(),
                None => base64::engine::general_purpose::STANDARD
                    .decode(config_map["binaryData"][key].as_str()?)
                    .ok()?,
            };
            Some((item["path"].as_str()?.to_string(), bytes))
        })
        .collect()
}

fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    fs::create_dir_all(path.parent().expect("a file has a directory"))?;
    fs::write(path, bytes)
}

fn objects<'a>(state: &'a mut ClusterState, plural: &str) -> &'a mut BTreeMap<String, Value> {
    match plural {
        "pods" => &mut state.pods,
        "persistentvolumeclaims" => &mut state.pvcs,
        "configmaps" => &mut state.config_maps,
        _ => &mut state.secrets,
    }
}

/// Gives the Pod a new `resourceVersion` and records the change for the
/// watches.
fn pod_changed(state: &mut ClusterState, kind: &str, name: &str) {
    state.next_version += 1;
    let version = state.next_version;
    if let Some(pod) = state.pods.get_mut(name) {
        pod["metadata"]["resourceVersion"] = Value::String(version.to_string());
        let event = json!({ "type": kind, "object": pod.clone() });
        state.pod_events.push((version, event));
    }
}

/// A query parameter of `path`, percent-decoded.
fn query(path: &str, key: &str) -> Option<String> {
    let (_, query) = path.split_once('?')?;
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then(|| decode(value))
    })
}

fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&value[i + 1..i + 3], 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The `key=value` terms of the path's label selector.
fn selector(path: &str) -> Vec<(String, String)> {
    let selector = query(path, "labelSelector").unwrap_or_default();
    let terms = selector.split(',').filter_map(|term| term.split_once('='));
    terms
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

fn selects(selector: &[(String, String)], object: &Value) -> bool {
    selector.iter().all(|(key, value)| {
        object["metadata"]["labels"][key.as_str()].as_str() == Some(value.as_str())
    })
}

fn claims(pod: &Value) -> Vec<String> {
    pod["spec"]["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|volume| volume.pointer("/persistentVolumeClaim/claimName"))
        .filter_map(|claim| claim.as_str().map(str::to_string))
        .collect()
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn status(code: StatusCode, reason: &str, message: &str) -> (StatusCode, Value) {
    (
        code,
        json!({
            "kind": "Status",
            "apiVersion": "v1",
            "status": "Failure",
            "reason": reason,
            "message": message,
            "code": code.as_u16(),
        }),
    )
}

fn not_found(name: &str) -> (StatusCode, Value) {
    status(
        StatusCode::NOT_FOUND,
        "NotFound",
        &format!("{name} not found"),
    )
}

/// `(namespace, plural, name)` of an API path.
fn parse(path: &str) -> Option<(Option<&str>, &str, Option<&str>)> {
    let path = path.split_once('?').map_or(path, |(path, _)| path);
    let mut parts = path.trim_start_matches('/').split('/');
    match (parts.next()?, parts.next()?, parts.next()?) {
        ("api", "v1", "namespaces") => {
            let namespace = parts.next()?;
            let plural = parts.next()?;
            Some((Some(namespace), plural, parts.next()))
        }
        _ => None,
    }
}
