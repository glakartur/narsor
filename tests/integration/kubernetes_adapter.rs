//! The Kubernetes adapter (U5) without a live cluster.
//!
//! * The backend contract suite of U4, **unchanged**, against an in-process
//!   mock of the Kubernetes API whose kubelet runs the suite's stub runner
//!   from each generated Pod spec (AE2).
//! * Manifest-shape tests: what the generated Pod, PVC and Secret look like
//!   and what is refused before any API call.
//! * Adapter-level scenarios against the mock (deletions, retention,
//!   storage classes, foreign objects) and end-to-end acceptance examples
//!   AE1, AE4, AE5, AE8, AE9 and AE11.
//! * The deployment manifests under `deploy/kubernetes/`: RBAC and the
//!   controller Deployment, parsed and checked; and the cluster contract's
//!   admission policies the kind test cluster enforces (`tests/kind/policies/`).
//!
//! An optional smoke test against a real cluster is `#[ignore]`d and
//! gated by environment variables.

use crate::backend_contract_support;
use crate::kubernetes_support;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use backend_contract_support::{stub_runner, ContractTarget, Harness};
use kubernetes_support::{MockCluster, DELETE_CLASS, NAMESPACE};
use narsor_controller::kubernetes::manifest::{self, KubernetesBackendConfig};
use narsor_controller::kubernetes::{
    automation_worker, launched_under_epoch, names, KubernetesBackend, OwnerPod,
};
use narsor_controller_runtime::backend::{
    BackendErrorKind, ExecutionBackend, ProvisioningFailureCause, Removal, RunnerCredential,
    StorageState, TaskResources, WorkerInstance, WorkerLaunch, WorkerPhase, WorkerSpec,
    WorkloadLaunch, WorkloadPhase,
};
use narsor_controller_runtime::component_start::{ComponentCopy, LaunchStart};
use narsor_engine::domain::{
    GitIdentity, ImageDigest, ImageSource, ResolvedEnvironment, ResolvedImage, ResourceProfile,
    SecretDelivery, SecretReference, TaskId, TaskLaunchSpec, TaskRepository, TaskRepositorySource,
    TaskWorkspace,
};
use narsor_engine::orchestration::{Observation, OwnerCommand, RunnerState};
use narsor_engine::runner::HomeMode;
use narsor_model::domain::task_egress::{
    EgressEntry, EgressServerEndpoint, TaskEgressAllowlistFile, ALLOWLIST_CONFIG_MAP,
    ALLOWLIST_FILE_KEY,
};
use narsor_protocol::controller::{
    ActiveRuntime, CatalogueFile, ComponentStartManifest, ControllerTaskEgress, EgressEntryForm,
    RuntimeKey, RuntimeKind,
};
use serde_json::Value;
use sha2::Digest as _;

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn image(repository: &str, ch: char, source: ImageSource) -> ResolvedImage {
    let digest = ImageDigest::parse(format!("sha256:{}", ch.to_string().repeat(64))).unwrap();
    ResolvedImage {
        reference: format!("{repository}:1"),
        pinned: format!("{repository}@{digest}"),
        digest,
        source,
    }
}

/// An environment the adapter accepts: pinned base image and runtime
/// bundle.
fn environment() -> ResolvedEnvironment {
    let mut environment = ResolvedEnvironment::harness_only("claude-code");
    environment.base_image = Some(image(
        "registry.test/acme/dev",
        'a',
        ImageSource::Repository {
            repository: "acme".into(),
        },
    ));
    environment.runtime_bundle = Some(image(
        "registry.test/narsor/runtime",
        'b',
        ImageSource::RuntimeBundle,
    ));
    environment.sealed()
}

fn spec_with(environment: ResolvedEnvironment, resources: ResourceProfile) -> TaskLaunchSpec {
    let definition = backend_contract_support::workflow();
    TaskLaunchSpec::new(
        definition.id.clone(),
        definition.version,
        serde_json::json!({}),
        TaskWorkspace::none(),
        environment,
        resources,
    )
    .with_definition(&definition)
    .expect("snapshot the definition")
}

fn spec() -> TaskLaunchSpec {
    spec_with(environment(), ResourceProfile::new(1500, 3072))
}

/// The controller as the chart deploys it: with the egress filter images,
/// since the server turns the filter on by default.
fn config() -> KubernetesBackendConfig {
    let mut config = KubernetesBackendConfig::new(DELETE_CLASS);
    config.egress_init_image = Some(EGRESS_INIT_IMAGE.into());
    config.egress_filter_image = Some(EGRESS_FILTER_IMAGE.into());
    config
}

fn launch_of(task: &str, generation: u64, spec: TaskLaunchSpec) -> WorkloadLaunch {
    WorkloadLaunch {
        task_id: TaskId::parse(task).unwrap(),
        generation,
        incarnation: format!(
            "{}-g{generation}-{}",
            names::workload(task),
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ),
        lease_epoch: 7,
        launch_spec: serde_json::to_value(spec).unwrap(),
        control_plane_url: "https://narsor.example".into(),
        credential: RunnerCredential::new("nsr.secret-runner-credential"),
        egress_reporter: None,
        start: LaunchStart::default(),
    }
}

fn github_secret() -> SecretReference {
    SecretReference::new(
        "github-token",
        "gh",
        "narsor-github/token",
        SecretDelivery::Env("GH_TOKEN".into()),
    )
}

fn task_resources(backend: &KubernetesBackend, task: &str) -> TaskResources {
    backend
        .resources(&TaskId::parse(task).unwrap(), task)
        .expect("resource names")
}

fn scratch() -> PathBuf {
    std::env::temp_dir().join(format!("narsor-k8s-{}", uuid::Uuid::new_v4()))
}

/// A mock cluster whose Pods stay Pending, and an adapter on it. Its
/// kubelet is off, so the program it is given never runs.
struct Quiet {
    cluster: Arc<MockCluster>,
    backend: KubernetesBackend,
    dir: PathBuf,
}

impl Quiet {
    fn new() -> Self {
        Self::with(config())
    }

    fn with(config: KubernetesBackendConfig) -> Self {
        let dir = scratch();
        let cluster = MockCluster::start(&dir, dir.join("never-run"), false);
        let backend = cluster.backend(config);
        Self {
            cluster,
            backend,
            dir,
        }
    }
}

impl Drop for Quiet {
    fn drop(&mut self) {
        self.cluster.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn wait_until(what: &str, mut check: impl AsyncFnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !check().await {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ---------------------------------------------------------------------------
// The contract suite (AE2)
// ---------------------------------------------------------------------------

/// The mock cluster with a kubelet running stub runners.
struct KubernetesTarget {
    cluster: Arc<MockCluster>,
}

impl ContractTarget for KubernetesTarget {
    type Backend = KubernetesBackend;

    fn setup(scratch: &Path) -> Option<Self> {
        let program = stub_runner::install(&scratch.join("bin"));
        Some(Self {
            cluster: MockCluster::start(scratch, program, true),
        })
    }

    fn backend(&self) -> KubernetesBackend {
        // A new instance per controller, sharing only the cluster.
        self.cluster.backend(config())
    }

    fn launch_spec(&self) -> TaskLaunchSpec {
        spec()
    }

    fn kill_workload(&self, _backend: &KubernetesBackend, task: &TaskResources) {
        assert!(self.cluster.kill_runner(&task.workload), "a runner to kill");
    }

    fn storage_dir(&self, _backend: &KubernetesBackend, task: &TaskResources) -> Option<PathBuf> {
        self.cluster.volume_dir(&task.storage)
    }

    fn kill_reader(&self, _backend: &KubernetesBackend, task: &TaskResources) -> bool {
        self.cluster.kill_runner(&task.reader)
    }

    fn cleanup(&self, _backend: &KubernetesBackend) {
        self.cluster.shutdown();
    }
}

contract_suite!(kubernetes, crate::kubernetes_adapter::KubernetesTarget);

// ---------------------------------------------------------------------------
// Manifest shape
// ---------------------------------------------------------------------------

fn generated_pod(spec: TaskLaunchSpec) -> (Value, TaskResources, WorkloadLaunch) {
    generated_pod_with(&config(), spec)
}

fn generated_pod_with(
    config: &KubernetesBackendConfig,
    spec: TaskLaunchSpec,
) -> (Value, TaskResources, WorkloadLaunch) {
    let quiet_names = TaskResources {
        task_id: TaskId::parse("Task_1").unwrap(),
        resource_key: "Task_1".into(),
        workload: names::workload("Task_1"),
        reader: names::reader("Task_1"),
        storage: names::storage("Task_1"),
    };
    let launch = launch_of("Task_1", 3, spec);
    let plan = manifest::plan(&launch, config).expect("a valid launch");
    (
        manifest::pod(config, NAMESPACE, &quiet_names, &launch, &plan),
        quiet_names,
        launch,
    )
}

fn runner_args(pod: &Value) -> Vec<String> {
    pod["spec"]["containers"][0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn removal_commands_name_the_namespace_and_the_resource() {
    use narsor_protocol::controller::ResourcePart;
    let quiet = Quiet::new();
    let task = task_resources(&quiet.backend, "t-1");
    let removal = |part| {
        let remaining = quiet.backend.remaining(&task, part);
        (remaining.name, remaining.removal.expect("a command"))
    };

    assert_eq!(
        removal(ResourcePart::Workload),
        (
            format!("Pod {}", task.workload),
            format!(
                "kubectl -n {NAMESPACE} delete pod {} --grace-period=0 --force",
                task.workload
            )
        )
    );
    assert_eq!(
        removal(ResourcePart::Reader),
        (
            format!("Pod {}", task.reader),
            format!(
                "kubectl -n {NAMESPACE} delete pod {} --grace-period=0 --force",
                task.reader
            )
        )
    );
    assert_eq!(
        removal(ResourcePart::Storage),
        (
            format!("PVC {}", task.storage),
            format!("kubectl -n {NAMESPACE} delete pvc {}", task.storage)
        )
    );
}

/// Every Pod's runner gets the private HOME, with or without a Claude
/// profile, and no harness directory of its own.
#[test]
fn every_pod_runner_is_told_to_use_the_private_home() {
    let mut profiled = config();
    profiled.claude_profile_secret = Some("narsor-claude-profile".into());
    for configured in [config(), profiled] {
        let args = runner_args(&generated_pod_with(&configured, spec()).0);
        let at = args.iter().position(|a| a == "--home").expect("--home");
        assert_eq!(args[at + 1], "private");
        for directory in ["--codex-home", "--claude-config-dir"] {
            assert!(!args.iter().any(|a| a == directory), "{directory}");
        }
    }
}

/// R17: a Pod's runner keeps its private HOME on the task's claim. The
/// arguments the Pod passes, read by the runner itself, put HOME below the
/// mount of the task's PersistentVolumeClaim, and the Pod sets no HOME.
#[test]
fn the_private_home_of_a_pod_is_on_the_tasks_claim() {
    use clap::Parser;
    use narsor_runner::runner::cli::{runner_config, RunnerArgs};

    #[derive(Parser)]
    struct Runner {
        #[command(flatten)]
        args: RunnerArgs,
    }

    let (pod, task, _) = generated_pod(spec());
    let argv = std::iter::once("narsor-runner".to_string()).chain(runner_args(&pod));
    let parsed = Runner::try_parse_from(argv).expect("the runner reads the Pod's arguments");
    let config = runner_config(parsed.args).expect("a configuration");
    assert_eq!(config.harness_home.mode, HomeMode::Private);
    let home = narsor_runner::runner::TaskStorage::new(&config.storage).home_dir();

    let container = &pod["spec"]["containers"][0];
    let named = |list: &Value, name: &str| -> Value {
        list.as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("no {name}"))
    };
    let mount = named(&container["volumeMounts"], "task-storage");
    assert!(
        home.starts_with(mount["mountPath"].as_str().unwrap()),
        "{} is not on {mount}",
        home.display()
    );
    assert_ne!(mount["readOnly"], Value::Bool(true));
    let volume = named(&pod["spec"]["volumes"], "task-storage");
    assert_eq!(
        volume["persistentVolumeClaim"]["claimName"].as_str(),
        Some(task.storage.as_str())
    );
    assert!(container["env"]
        .as_array()
        .unwrap()
        .iter()
        .all(|variable| variable["name"] != "HOME"));
}

/// One main runner container, one init container, separate task and PATH
/// volumes, a non-root-compatible security context (U5 scenario 1).
#[test]
fn the_pod_has_one_runner_one_init_container_and_separate_volumes() {
    let (pod, task, launch) = generated_pod(spec());
    let spec = &pod["spec"];
    assert_eq!(container_names(&pod, "containers"), ["runner"]);
    assert_eq!(container_names(&pod, "initContainers"), ["runtime-bundle"]);
    let runner = named(&pod, "containers", "runner");
    let init = named(&pod, "initContainers", "runtime-bundle");

    assert_eq!(runner["name"], "runner");
    assert_eq!(
        runner["image"],
        format!("registry.test/acme/dev@sha256:{}", "a".repeat(64)),
        "the repository's own pinned base image (R21)"
    );
    assert_eq!(
        runner["command"],
        serde_json::json!(["/opt/narsor/bin/narsor-runner"])
    );
    let args: Vec<&str> = runner["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert_eq!(args[0], "--task-id");
    let digest = launch.launch_digest().unwrap();
    for (flag, value) in [
        ("--task-id", "Task_1"),
        ("--task-storage", "/task"),
        ("--incarnation", launch.incarnation.as_str()),
        ("--control-plane", "https://narsor.example"),
        ("--credential-file", "/var/run/narsor/launch/credential"),
        ("--launch-digest", digest.as_str()),
    ] {
        let at = args
            .iter()
            .position(|a| *a == flag)
            .unwrap_or_else(|| panic!("{flag}"));
        assert_eq!(args[at + 1], value, "{flag}");
    }
    assert!(
        !args.contains(&"--secrets-dir"),
        "no secrets, no secrets dir"
    );
    assert!(!args.contains(&"--launch-spec"), "no spec is mounted (R5)");
    assert_eq!(
        pod["metadata"]["annotations"]["narsor.dev/launch-spec-digest"],
        digest.as_str(),
        "the annotation names the digest the runner checks"
    );
    let env = runner["env"].as_array().unwrap();
    assert_eq!(env.len(), 2, "PATH and optional agent args: {env:?}");
    assert_eq!(env[0]["name"], "PATH");
    assert!(env[0]["value"]
        .as_str()
        .unwrap()
        .starts_with("/opt/narsor/bin:"));
    assert_eq!(env[1]["name"], "NARSOR_RUNNER__AGENT_ARGS");
    assert_eq!(
        env[1]["valueFrom"]["configMapKeyRef"],
        serde_json::json!({
            "name": "narsor-controller-config",
            "key": "NARSOR_RUNNER__AGENT_ARGS",
            "optional": true,
        })
    );

    assert_eq!(
        init["image"],
        format!("registry.test/narsor/runtime@sha256:{}", "b".repeat(64))
    );
    assert_eq!(
        init["command"],
        serde_json::json!(manifest::INSTALL_COMMAND)
    );
    assert_eq!(init["volumeMounts"][0]["mountPath"], "/opt/narsor");
    assert_eq!(init["volumeMounts"][0]["name"], "narsor-runtime");

    let mounts: Vec<(&str, &str, bool)> = runner["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["name"].as_str().unwrap(),
                m["mountPath"].as_str().unwrap(),
                m["readOnly"].as_bool().unwrap_or(false),
            )
        })
        .collect();
    assert_eq!(
        mounts,
        vec![
            ("task-storage", "/task", false),
            ("narsor-runtime", "/opt/narsor", true),
            ("narsor-launch", "/var/run/narsor/launch", true),
        ],
        "task storage writable; runtime and launch material read-only and outside it"
    );
    let volumes = spec["volumes"].as_array().unwrap();
    assert_eq!(
        volumes[0]["persistentVolumeClaim"]["claimName"],
        task.storage
    );
    assert!(
        volumes[1]["emptyDir"].is_object(),
        "the PATH volume is its own emptyDir"
    );
    assert_eq!(
        volumes[2]["secret"]["secretName"],
        names::launch_secret(&task.workload, &launch.incarnation)
    );

    let pod_security = &spec["securityContext"];
    assert_eq!(pod_security["runAsNonRoot"], true);
    assert!(pod_security["runAsUser"].as_u64().unwrap() > 0);
    assert_eq!(pod_security["seccompProfile"]["type"], "RuntimeDefault");
    for container in [runner, init] {
        let security = &container["securityContext"];
        assert_eq!(security["allowPrivilegeEscalation"], false);
        assert_eq!(security["privileged"], false);
        assert_eq!(security["capabilities"]["drop"], serde_json::json!(["ALL"]));
        assert_eq!(container["resources"]["limits"]["cpu"], "1500m");
        assert_eq!(container["resources"]["limits"]["memory"], "3072Mi");
        assert_eq!(
            container["resources"]["requests"], container["resources"]["limits"],
            "without configured requests, requests equal limits"
        );
    }

    // Labels carry task, generation and lease epoch (KTD2).
    let labels = &pod["metadata"]["labels"];
    assert_eq!(labels[manifest::TASK_LABEL], names::key_hash("Task_1"));
    assert_eq!(labels[manifest::GENERATION_KEY], "3");
    assert_eq!(launched_under_epoch(&pod), Some(7));
    assert_eq!(
        pod["metadata"]["annotations"][manifest::TASK_ID_ANNOTATION],
        "Task_1"
    );
}

#[test]
fn the_claude_profile_secret_mounts_as_one_read_only_directory() {
    let mut configured = config();
    configured.claude_profile_secret = Some("narsor-claude-profile".into());
    let task = TaskResources {
        task_id: TaskId::parse("Task_1").unwrap(),
        resource_key: "Task_1".into(),
        workload: names::workload("Task_1"),
        reader: names::reader("Task_1"),
        storage: names::storage("Task_1"),
    };
    let launch = launch_of("Task_1", 3, spec());
    let plan = manifest::plan(&launch, &config()).expect("valid plan");
    let pod = manifest::pod(&configured, "narsor-user", &task, &launch, &plan);
    let profile = pod["spec"]["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|volume| volume["name"] == "claude-profile")
        .unwrap();
    assert_eq!(profile["secret"]["secretName"], "narsor-claude-profile");
    assert!(
        profile["secret"].get("items").is_none(),
        "every key is a file of the directory: {profile}"
    );
    let runner = &pod["spec"]["containers"][0];
    let mounts: Vec<&Value> = runner["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|mount| mount["name"] == "claude-profile")
        .collect();
    assert_eq!(
        mounts,
        [&serde_json::json!({
            "name": "claude-profile",
            "mountPath": manifest::CLAUDE_PROFILE_MOUNT,
            "readOnly": true,
        })],
        "one read-only directory, no subPath"
    );
    let args = runner["args"].as_array().unwrap();
    assert!(args
        .windows(2)
        .any(|pair| pair[0] == "--claude-profile-source"
            && pair[1] == "/var/run/narsor/claude-profile"));
}

#[test]
fn the_claude_profile_source_comes_only_from_the_profile_secret() {
    let (pod, _, _) = generated_pod(spec());
    assert!(!runner_args(&pod)
        .iter()
        .any(|arg| arg == "--claude-profile-source"));
}

/// The controller does not refuse a configuration the rules call a problem
/// a root UID still parses, and the Pod still demands a non-root
/// user, so the platform refuses to start it as root.
#[test]
fn a_root_uid_parses_and_the_pod_still_demands_non_root() {
    let yaml = format!("storage_class: {DELETE_CLASS}\nrun_as_user: 0\n");
    let configured = narsor_controller::controller::parse_backend_config(&yaml)
        .expect("the controller parses a root UID");

    let (pod, _, _) = generated_pod_with(&configured, spec());

    assert_eq!(pod["spec"]["securityContext"]["runAsUser"], 0);
    assert_eq!(pod["spec"]["securityContext"]["runAsNonRoot"], true);
}

/// The workload and reader Pods deliver the cluster contract's task-Pod
/// outcomes: never restarted, no service-account token, no host namespace,
/// no hostPath volume, non-root, and no container privileged or able to
/// escalate.
#[test]
fn generated_pods_meet_the_cluster_contract_for_task_pods() {
    let (work, task, launch) = generated_pod(spec());
    let plan = manifest::plan(&launch, &config()).expect("a valid launch");
    let reader = manifest::reader_pod(&config(), NAMESPACE, &task, &launch, &plan);

    for (what, pod) in [("workload", &work), ("reader", &reader)] {
        let spec = &pod["spec"];
        assert_eq!(spec["restartPolicy"], "Never", "{what}");
        assert_eq!(spec["automountServiceAccountToken"], false, "{what}");
        assert_eq!(spec["securityContext"]["runAsNonRoot"], true, "{what}");
        for host in ["hostNetwork", "hostPID", "hostIPC"] {
            assert_ne!(spec[host], true, "{what}: {host}");
        }
        for volume in spec["volumes"].as_array().unwrap() {
            assert!(volume.get("hostPath").is_none(), "{what}: {volume}");
        }
        let containers = spec["containers"].as_array().unwrap();
        let init = spec["initContainers"].as_array().unwrap();
        for container in containers.iter().chain(init) {
            let security = &container["securityContext"];
            assert_eq!(security["privileged"], false, "{what}: {container}");
            assert_eq!(
                security["allowPrivilegeEscalation"], false,
                "{what}: {container}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The egress filter of a task Pod
// ---------------------------------------------------------------------------

const EGRESS_INIT_IMAGE: &str = "registry.test/narsor/egress-init@sha256:1111111111111111111111111111111111111111111111111111111111111111";
const EGRESS_FILTER_IMAGE: &str = "registry.test/narsor/egress-filter@sha256:2222222222222222222222222222222222222222222222222222222222222222";
const REPORTER: &str = "nsf.Task_1.secret-reporter-credential";

/// A launch whose credential came with a filter credential: the filter
/// was on when the server issued it.
fn filtered_launch_of(task: &str) -> WorkloadLaunch {
    let mut launch = launch_of(task, 3, spec());
    launch.egress_reporter = Some(RunnerCredential::new(REPORTER));
    launch
}

/// The workload and the reader Pod of `launch` under `config`.
fn work_and_reader_pods(
    config: &KubernetesBackendConfig,
    launch: &WorkloadLaunch,
) -> [(&'static str, Value); 2] {
    let task = TaskResources {
        task_id: TaskId::parse("Task_1").unwrap(),
        resource_key: "Task_1".into(),
        workload: names::workload("Task_1"),
        reader: names::reader("Task_1"),
        storage: names::storage("Task_1"),
    };
    let plan = manifest::plan(launch, config).expect("a valid launch");
    [
        (
            "workload",
            manifest::pod(config, NAMESPACE, &task, launch, &plan),
        ),
        (
            "reader",
            manifest::reader_pod(config, NAMESPACE, &task, launch, &plan),
        ),
    ]
}

fn container_names(pod: &Value, key: &str) -> Vec<String> {
    pod["spec"][key]
        .as_array()
        .unwrap()
        .iter()
        .map(|container| container["name"].as_str().unwrap().to_string())
        .collect()
}

fn named<'a>(pod: &'a Value, key: &str, name: &str) -> &'a Value {
    pod["spec"][key]
        .as_array()
        .unwrap()
        .iter()
        .find(|container| container["name"] == name)
        .unwrap_or_else(|| panic!("no container {name}"))
}

fn volume<'a>(pod: &'a Value, name: &str) -> &'a Value {
    pod["spec"]["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|volume| volume["name"] == name)
        .unwrap_or_else(|| panic!("no volume {name}"))
}

/// The names of the volumes the container `container` mounts.
fn mounted_volumes(pod: &Value, key: &str, container: &str) -> Vec<String> {
    named(pod, key, container)["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|mount| mount["name"].as_str().unwrap().to_string())
        .collect()
}

/// The filter is ready before any task code runs, and the Pod ends when the
/// runner does: `egress-init` first, then the filter as a native sidecar,
/// then the bundles. The sidecar reads only the allowlist and its own
/// credential, and gets the task and the server it reports to.
#[test]
fn a_pod_with_the_filter_has_egress_init_then_the_sidecar_then_the_runtime_bundle() {
    let launch = filtered_launch_of("Task_1");
    for (what, pod) in work_and_reader_pods(&config(), &launch) {
        assert_eq!(
            container_names(&pod, "initContainers")[..3],
            ["egress-init", "egress-filter", "runtime-bundle"],
            "{what}"
        );
        let init = named(&pod, "initContainers", "egress-init");
        assert_eq!(init["image"], EGRESS_INIT_IMAGE, "{what}");
        assert_eq!(
            init["command"],
            serde_json::json!(["/opt/narsor/bin/narsor-egress-filter", "init"]),
            "{what}"
        );
        assert!(init.get("restartPolicy").is_none(), "{what}: it ends");
        assert!(init.get("volumeMounts").is_none(), "{what}: {init}");

        let filter = named(&pod, "initContainers", "egress-filter");
        assert_eq!(filter["restartPolicy"], "Always", "{what}");
        assert_eq!(filter["image"], EGRESS_FILTER_IMAGE, "{what}");
        assert_eq!(
            filter["command"],
            serde_json::json!(["/opt/narsor/bin/narsor-egress-filter", "run"]),
            "{what}"
        );
        assert_eq!(
            filter["startupProbe"]["exec"]["command"],
            serde_json::json!(["/opt/narsor/bin/narsor-egress-filter", "ready"]),
            "{what}: the next container waits until the filter listens"
        );
        let env: BTreeSet<(String, String)> = filter["env"]
            .as_array()
            .unwrap()
            .iter()
            .map(|variable| {
                (
                    variable["name"].as_str().unwrap().to_string(),
                    variable["value"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        let expected: BTreeSet<(String, String)> = [
            ("NARSOR_TASK_ID", "Task_1"),
            ("NARSOR_CONTROL_PLANE_URL", "https://narsor.example"),
            (
                "NARSOR_EGRESS_ALLOWLIST_FILE",
                "/etc/narsor/egress/allowlist.json",
            ),
            (
                "NARSOR_EGRESS_REPORTER_CREDENTIAL_FILE",
                "/var/run/narsor/egress-reporter/credential",
            ),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
        assert_eq!(env, expected, "{what}");

        let mounts: Vec<(&str, &str, bool, bool)> = filter["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|mount| {
                (
                    mount["name"].as_str().unwrap(),
                    mount["mountPath"].as_str().unwrap(),
                    mount["readOnly"].as_bool().unwrap_or(false),
                    mount.get("subPath").is_some(),
                )
            })
            .collect();
        assert_eq!(
            mounts,
            [
                ("egress-allowlist", "/etc/narsor/egress", true, false),
                (
                    "egress-reporter",
                    "/var/run/narsor/egress-reporter",
                    true,
                    false
                ),
            ],
            "{what}: no subPath, so the kubelet refreshes the allowlist"
        );
        assert_eq!(
            volume(&pod, "egress-allowlist")["projected"]["sources"],
            serde_json::json!([{ "configMap": {
                "name": ALLOWLIST_CONFIG_MAP,
                "items": [{ "key": ALLOWLIST_FILE_KEY, "path": "allowlist.json" }],
            }}]),
            "{what}"
        );
        for container in [init, filter] {
            assert_eq!(
                container["resources"],
                serde_json::json!({
                    "requests": { "cpu": "50m", "memory": "64Mi" },
                    "limits": { "cpu": "200m", "memory": "128Mi" },
                }),
                "{what}: the default egress filter resources"
            );
        }
    }
}

/// With the filter off when the server issued the credential, the
/// next Pod has neither filter container, and its launch Secret only the
/// runner's credential.
#[tokio::test]
async fn a_launch_without_a_filter_credential_has_no_filter_containers() {
    let launch = launch_of("Task_1", 3, spec());
    for (what, pod) in work_and_reader_pods(&config(), &launch) {
        let names = container_names(&pod, "initContainers");
        assert!(
            !names.iter().any(|name| name.starts_with("egress-")),
            "{what}: {names:?}"
        );
        let volumes = pod["spec"]["volumes"].to_string();
        assert!(!volumes.contains("egress"), "{what}: {volumes}");
    }

    let quiet = Quiet::with(config());
    let task = task_resources(&quiet.backend, "task-1");
    quiet
        .backend
        .provision(&task, &launch_of("task-1", 1, spec()))
        .await
        .expect("provision");
    let secret = &quiet.cluster.created_of("Secret")[0];
    let keys: Vec<&String> = secret["stringData"].as_object().unwrap().keys().collect();
    assert_eq!(keys, ["credential"]);
    assert!(
        !quiet
            .cluster
            .config_maps()
            .contains_key(ALLOWLIST_CONFIG_MAP),
        "no filter, no allowlist needed"
    );
}

/// Both example admission policies pin the command of `egress-init` (its
/// image has a shell) to the one the controller gives it, without args, so
/// a change of the command here must change them too.
#[test]
fn the_admission_rules_pin_the_egress_init_command_the_controller_gives() {
    let launch = filtered_launch_of("Task_1");
    let [(_, pod), _] = work_and_reader_pods(&config(), &launch);
    let init = named(&pod, "initContainers", "egress-init");
    assert!(init.get("args").is_none(), "{init}");
    let command: Vec<&str> = init["command"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| part.as_str().unwrap())
        .collect();

    let kyverno = yaml_documents_in(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("deploy/site-profiles/rancher-kyverno/manifests"),
    );
    let rules = of_kind(&kyverno, "Policy")[0]["spec"]["rules"].clone();
    let rule = rules
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "task-pods-add-only-net-admin-in-egress-init")
        .expect("the capability rule");
    // The JMESPath literal of the command, as the deny condition holds it.
    let literal = serde_json::to_string(&command).unwrap().replace(',', ", ");
    let conditions = rule["validate"]["deny"]["conditions"]["any"]
        .as_array()
        .unwrap();
    assert!(
        conditions.iter().any(|c| c["key"]
            .as_str()
            .unwrap()
            .contains(&format!("command != `{literal}`"))),
        "{literal}"
    );

    let documents = kind_policy_documents();
    let policies = of_kind(&documents, "ValidatingAdmissionPolicy");
    let pods = policies
        .iter()
        .find(|p| p["metadata"]["name"] == "narsor-task-pods")
        .expect("the Pod policy");
    let cel = format!("c.command == ['{}'] && !has(c.args)", command.join("', '"));
    assert!(
        pods["spec"]["validations"].to_string().contains(&cel),
        "{cel}"
    );
}

/// Only `egress-init` adds a capability (`NET_ADMIN`) and runs as root;
/// every container drops ALL and none can escalate. The filter runs as its
/// own non-root UID on a read-only root file system; the runner keeps its
/// non-root UID.
#[test]
fn only_egress_init_adds_a_capability() {
    let launch = filtered_launch_of("Task_1");
    for (what, pod) in work_and_reader_pods(&config(), &launch) {
        let spec = &pod["spec"];
        assert_eq!(spec["securityContext"]["runAsNonRoot"], true, "{what}");
        assert_eq!(spec["securityContext"]["runAsUser"], 1000, "{what}");
        let containers = spec["containers"].as_array().unwrap();
        let init = spec["initContainers"].as_array().unwrap();
        for container in containers.iter().chain(init) {
            let name = container["name"].as_str().unwrap();
            let security = &container["securityContext"];
            assert_eq!(
                security["capabilities"]["drop"],
                serde_json::json!(["ALL"]),
                "{what}: {name}"
            );
            assert_eq!(security["privileged"], false, "{what}: {name}");
            assert_eq!(
                security["allowPrivilegeEscalation"], false,
                "{what}: {name}"
            );
            if name == "egress-init" {
                assert_eq!(
                    security["capabilities"]["add"],
                    serde_json::json!(["NET_ADMIN"]),
                    "{what}"
                );
                assert_eq!(security["runAsUser"], 0, "{what}");
                assert_eq!(security["runAsNonRoot"], false, "{what}");
            } else {
                assert!(
                    security["capabilities"].get("add").is_none(),
                    "{what}: {name}"
                );
                assert_eq!(security["runAsNonRoot"], true, "{what}: {name}");
                assert_ne!(security["runAsUser"], 0, "{what}: {name}");
            }
        }
        let filter = &named(&pod, "initContainers", "egress-filter")["securityContext"];
        assert_eq!(filter["runAsUser"], 65532, "{what}");
        assert_eq!(filter["runAsGroup"], 65532, "{what}");
        assert_eq!(filter["readOnlyRootFilesystem"], true, "{what}");
        let runner = &named(&pod, "containers", "runner")["securityContext"];
        assert!(
            runner.get("runAsUser").is_none(),
            "{what}: the runner runs as the Pod's UID"
        );
    }
}

/// The task container gets no copy of the allowlist and no credential
/// that can report for the filter: the launch Secret holds both
/// credentials, and each container's volume projects only its own key.
/// The allowlist ConfigMap exists before the Pod that mounts it.
#[tokio::test]
async fn the_task_container_gets_no_allowlist_and_no_filter_credential() {
    let quiet = Quiet::with(config());
    let task = task_resources(&quiet.backend, "task-1");
    let launch = filtered_launch_of("task-1");

    quiet
        .backend
        .provision(&task, &launch)
        .await
        .expect("provision");

    let pod = quiet.cluster.pod(&task.workload).unwrap();
    let runner = mounted_volumes(&pod, "containers", "runner");
    assert!(
        !runner.iter().any(|name| name.starts_with("egress-")),
        "{runner:?}"
    );
    assert_eq!(
        mounted_volumes(&pod, "initContainers", "egress-filter"),
        ["egress-allowlist", "egress-reporter"]
    );
    let secret_name = names::launch_secret(&task.workload, &launch.incarnation);
    assert_eq!(
        volume(&pod, "narsor-launch")["secret"],
        serde_json::json!({
            "secretName": secret_name,
            "defaultMode": 0o440,
            "items": [{ "key": "credential", "path": "credential" }],
        })
    );
    assert_eq!(
        volume(&pod, "egress-reporter")["secret"],
        serde_json::json!({
            "secretName": secret_name,
            "defaultMode": 0o440,
            "items": [{ "key": "egress-reporter-credential", "path": "credential" }],
        })
    );
    let secret = &quiet.cluster.created_of("Secret")[0];
    assert_eq!(
        secret["stringData"],
        serde_json::json!({
            "credential": "nsr.secret-runner-credential",
            "egress-reporter-credential": REPORTER,
        })
    );
    let creates: Vec<String> = quiet
        .cluster
        .mutations()
        .into_iter()
        .filter(|request| request.method == "POST")
        .map(|request| request.path)
        .collect();
    let at = |kind: &str| creates.iter().position(|path| path.ends_with(kind));
    assert!(
        at("/configmaps").unwrap() < at("/pods").unwrap(),
        "{creates:?}"
    );
    assert!(quiet
        .cluster
        .config_maps()
        .contains_key(ALLOWLIST_CONFIG_MAP));
}

/// A reader runs the task's code read-only, and its egress is filtered the
/// same way, with the reporter key in the reader's own launch Secret.
#[tokio::test]
async fn the_reader_pod_carries_the_filter_too() {
    let quiet = Quiet::with(config());
    let task = task_resources(&quiet.backend, "task-1");
    quiet
        .backend
        .provision(&task, &launch_of("task-1", 1, spec()))
        .await
        .expect("provision");
    quiet.backend.release_compute(&task).await.expect("stopped");
    wait_until("the workload Pod to go", async || {
        quiet.cluster.pod(&task.workload).is_none()
    })
    .await;

    let launch = filtered_launch_of("task-1");
    quiet
        .backend
        .start_reader(&task, &launch)
        .await
        .expect("the reader starts");

    let reader = quiet.cluster.pod(&task.reader).unwrap();
    assert_eq!(
        container_names(&reader, "initContainers"),
        ["egress-init", "egress-filter", "runtime-bundle"]
    );
    assert_eq!(
        volume(&reader, "egress-reporter")["secret"]["secretName"],
        names::launch_secret(&task.reader, &launch.incarnation).as_str()
    );
    let secret = quiet.cluster.created_of("Secret").pop().unwrap();
    assert_eq!(secret["stringData"]["egress-reporter-credential"], REPORTER);
    assert!(quiet
        .cluster
        .config_maps()
        .contains_key(ALLOWLIST_CONFIG_MAP));
}

/// Fail closed: with the filter on, a Pod is never created without it. A
/// missing image or one without a digest refuses the launch, before any
/// API call, naming the value to set.
#[tokio::test]
async fn a_filter_image_without_a_digest_or_a_missing_image_refuses_the_launch() {
    // (init image, filter image, what the refusal names)
    let cases = [
        (None, Some(EGRESS_FILTER_IMAGE), "NARSOR_EGRESS_INIT_IMAGE"),
        (Some(EGRESS_INIT_IMAGE), None, "NARSOR_EGRESS_FILTER_IMAGE"),
        (
            Some("registry.test/narsor/egress-init:1.4.0"),
            Some(EGRESS_FILTER_IMAGE),
            "registry.test/narsor/egress-init:1.4.0",
        ),
        (
            Some(EGRESS_INIT_IMAGE),
            Some("registry.test/narsor/egress-filter:latest"),
            "registry.test/narsor/egress-filter:latest",
        ),
    ];
    for (init, filter, named) in cases {
        let mut config = config();
        config.egress_init_image = init.map(str::to_string);
        config.egress_filter_image = filter.map(str::to_string);
        let quiet = Quiet::with(config);
        let task = task_resources(&quiet.backend, "task-1");

        for result in [
            quiet
                .backend
                .provision(&task, &filtered_launch_of("task-1"))
                .await
                .map(|_| ()),
            quiet
                .backend
                .start_reader(&task, &filtered_launch_of("task-1"))
                .await
                .map(|_| ()),
        ] {
            let refused = result.expect_err("refused");
            assert_eq!(refused.kind, BackendErrorKind::Rejected, "{named}");
            assert!(refused.message.contains(named), "{named}: {refused}");
        }
        assert!(
            quiet.cluster.requests().is_empty(),
            "{named}: {:?}",
            quiet.cluster.requests()
        );
    }
}

/// A Pod whose `egress-init` could not set the rules never runs the task:
/// Kubernetes fails it, and the loss says why. A filter that keeps
/// crashing holds the Pod back, and the wait says why.
#[tokio::test]
async fn a_failed_egress_init_or_a_crashing_filter_is_the_start_problem() {
    let init_failed = serde_json::json!({"phase": "Failed", "initContainerStatuses": [{
        "name": "egress-init",
        "state": {"terminated": {"exitCode": 1, "reason": "Error",
            "message": "the task egress rules are not in place: 'nft' was not found"}},
    }]});
    let filter_crashing = serde_json::json!({"phase": "Pending", "initContainerStatuses": [
        {"name": "egress-init", "state": {"terminated": {"exitCode": 0, "reason": "Completed"}}},
        {"name": "egress-filter", "state": {"waiting": {"reason": "CrashLoopBackOff",
            "message": "back-off 20s restarting failed container=egress-filter"}}},
    ]});
    // (status, phase, what the problem says)
    let cases = [
        (
            init_failed,
            WorkloadPhase::Exited { code: None },
            ["egress-init", "'nft' was not found"],
        ),
        (
            filter_crashing,
            WorkloadPhase::Starting,
            ["egress-filter", "CrashLoopBackOff"],
        ),
    ];
    for (status, phase, said) in cases {
        let quiet = Quiet::with(config());
        let task = task_resources(&quiet.backend, "task-1");
        quiet
            .backend
            .provision(&task, &filtered_launch_of("task-1"))
            .await
            .expect("provision");
        assert!(quiet.cluster.set_pod_status(&task.workload, status));

        let workload = quiet
            .backend
            .observe(&task)
            .await
            .unwrap()
            .workload
            .unwrap();

        assert_eq!(workload.phase, phase);
        let problem = workload.problem.expect("the start problem");
        for text in said {
            assert!(problem.message.contains(text), "{}", problem.message);
        }
    }
}

/// A runner Pod that ended keeps why in its status: the exit code, the
/// reason and the termination message (the last log lines, since the
/// runner container falls back to its logs). They reach the workload state
/// so the loss can carry them before the dead Pod goes (#325).
#[tokio::test]
async fn a_failed_runner_pod_tells_its_exit_reason_and_last_lines() {
    let quiet = Quiet::with(config());
    let task = task_resources(&quiet.backend, "task-1");
    quiet
        .backend
        .provision(&task, &filtered_launch_of("task-1"))
        .await
        .expect("provision");
    let lines = format!(
        "{}secret 'github-token' cannot be delivered\n",
        "earlier output\n".repeat(400)
    );
    assert!(quiet.cluster.set_pod_status(
        &task.workload,
        serde_json::json!({"phase": "Failed", "containerStatuses": [{
            "name": manifest::RUNNER_CONTAINER,
            "state": {"terminated": {"exitCode": 3, "reason": "Error", "message": lines}},
        }]}),
    ));

    let workload = quiet
        .backend
        .observe(&task)
        .await
        .unwrap()
        .workload
        .unwrap();

    assert_eq!(workload.phase, WorkloadPhase::Exited { code: Some(3) });
    let ended = workload.termination.expect("how it ended");
    assert_eq!(ended.exit_code, Some(3));
    assert_eq!(ended.reason.as_deref(), Some("Error"));
    let message = ended.message.expect("the last lines");
    assert!(
        message.ends_with("secret 'github-token' cannot be delivered"),
        "{message}"
    );
    assert!(message.len() <= 2048, "shortened: {}", message.len());
}

/// Tool secrets: one projected file per reference name, the Git clone credential included, no value in the
/// Pod spec, no secret as an environment variable (R19).
#[test]
fn tool_secrets_are_projected_files_never_values() {
    let mut environment = environment();
    environment.secrets = vec![github_secret()];
    let environment = environment.sealed();
    let mut spec = spec_with(environment.clone(), ResourceProfile::new(1000, 2048));
    let repository = |name: &str, credential: &str| {
        TaskRepository::new(
            name,
            TaskRepositorySource::Git(Box::new(GitIdentity {
                repository: Some(name.into()),
                remote_url: format!("https://git.example/{name}.git"),
                commit: "a".repeat(40),
                git_ref: None,
                ref_origin: None,
                credential: Some(SecretReference::new(
                    credential,
                    "git",
                    "narsor-git/credential",
                    SecretDelivery::File(".git-credential".into()),
                )),
            })),
        )
    };
    spec = TaskLaunchSpec::new(
        spec.workflow_id.clone(),
        spec.workflow_version,
        spec.inputs.clone(),
        // The credential of every repository is projected, not only the
        // primary one's.
        TaskWorkspace {
            repositories: vec![
                repository("acme", "git-credential"),
                repository("docs", "git-credential-docs"),
            ],
        },
        environment,
        spec.resources.unwrap(),
    );
    let (pod, _, _) = generated_pod(spec);
    let text = pod.to_string();
    assert!(
        !text.contains("nsr.secret-runner-credential"),
        "the credential is not in the Pod"
    );
    let runner = &pod["spec"]["containers"][0];
    let env = runner["env"].as_array().unwrap();
    assert_eq!(env.len(), 2);
    assert!(
        env.iter().all(|entry| entry["name"] != "GH_TOKEN"),
        "no GH_TOKEN env in the Pod"
    );
    let args = runner["args"].as_array().unwrap();
    assert!(args.iter().any(|a| a == "--secrets-dir"));
    let projected = pod["spec"]["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "tool-secrets")
        .expect("a projected secrets volume");
    let sources = projected["projected"]["sources"].as_array().unwrap();
    let files: BTreeSet<(String, String, String)> = sources
        .iter()
        .flat_map(|source| {
            let name = source["secret"]["name"].as_str().unwrap().to_string();
            source["secret"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(move |item| {
                    (
                        name.clone(),
                        item["key"].as_str().unwrap().to_string(),
                        item["path"].as_str().unwrap().to_string(),
                    )
                })
        })
        .collect();
    assert_eq!(
        files,
        BTreeSet::from([
            (
                "narsor-git".into(),
                "credential".into(),
                "git-credential".into()
            ),
            (
                "narsor-git".into(),
                "credential".into(),
                "git-credential-docs".into()
            ),
            (
                "narsor-github".into(),
                "token".into(),
                "github-token".into()
            ),
        ])
    );
}

/// Tool packages get their own init container and PATH entry.
#[test]
fn tool_bundles_are_materialized_by_init_containers_onto_path() {
    let mut environment = environment();
    environment.tools.insert(
        "gh".into(),
        image(
            "registry.test/narsor/tool-gh",
            'c',
            ImageSource::Tool { tool: "gh".into() },
        ),
    );
    let (pod, _, _) = generated_pod(spec_with(
        environment.sealed(),
        ResourceProfile::new(1000, 1024),
    ));
    let init: Vec<&str> = pod["spec"]["initContainers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(init, ["runtime-bundle", "tool-gh"]);
    let path = pod["spec"]["containers"][0]["env"][0]["value"]
        .as_str()
        .unwrap();
    assert!(
        path.starts_with("/opt/narsor/bin:/opt/narsor-tools/gh/bin:"),
        "{path}"
    );
}

/// Only structural problems are refused, all before any API call: an
/// unpinned image, a missing base image or bundle, a tool name that is not a
/// DNS label, a secret reference name unsafe as a file name, invalid
/// resources, a tampered environment and a non-http(s) control plane URL.
#[tokio::test]
async fn invalid_launches_are_rejected_before_any_api_call() {
    let quiet = Quiet::new();
    let task = task_resources(&quiet.backend, "task-1");

    let unpinned = {
        let mut environment = environment();
        let base = environment.base_image.as_mut().unwrap();
        base.pinned = "registry.test/acme/dev:1".into();
        environment.sealed()
    };
    let no_base = {
        let mut environment = environment();
        environment.base_image = None;
        environment.sealed()
    };
    let no_bundle = {
        let mut environment = environment();
        environment.runtime_bundle = None;
        environment.sealed()
    };
    let bad_tool = {
        let mut environment = environment();
        environment.tools.insert(
            "Not_DNS".into(),
            image(
                "registry.test/narsor/tool",
                'c',
                ImageSource::Tool { tool: "x".into() },
            ),
        );
        environment.sealed()
    };
    let unsafe_secret = {
        let mut environment = environment();
        let mut secret = github_secret();
        secret.name = "../escape".into();
        environment.secrets = vec![secret];
        environment.sealed()
    };
    // Edited after sealing: the identity no longer describes the content.
    let mut tampered = spec_with(environment(), ResourceProfile::new(1000, 1024));
    tampered.environment.as_mut().unwrap().harness = "other".into();
    let cases = [
        (
            "unpinned base image",
            spec_with(unpinned, ResourceProfile::new(1000, 1024)),
            "pinned",
        ),
        (
            "no base image (AE11)",
            spec_with(no_base, ResourceProfile::new(1000, 1024)),
            "no base image",
        ),
        (
            "no runtime bundle",
            spec_with(no_bundle, ResourceProfile::new(1000, 1024)),
            "runtime bundle",
        ),
        (
            "invalid resources",
            spec_with(environment(), ResourceProfile::new(0, 1024)),
            "resource profile",
        ),
        (
            "tool name not a DNS label",
            spec_with(bad_tool, ResourceProfile::new(1000, 1024)),
            "DNS label",
        ),
        (
            "secret name unsafe as a file name",
            spec_with(unsafe_secret, ResourceProfile::new(1000, 1024)),
            "cannot be a file name",
        ),
        ("tampered environment", tampered, "identity"),
    ];
    let mut launches: Vec<(&str, WorkloadLaunch, &str)> = cases
        .into_iter()
        .map(|(what, spec, needle)| (what, launch_of("task-1", 1, spec), needle))
        .collect();
    let mut ftp = launch_of("task-1", 1, spec());
    ftp.control_plane_url = "ftp://narsor.example".into();
    launches.push(("non-http(s) control plane", ftp, "not http(s)"));
    for (what, launch, needle) in launches {
        for resume in [false, true] {
            let result = if resume {
                quiet.backend.resume(&task, &launch).await
            } else {
                quiet.backend.provision(&task, &launch).await
            };
            let error = result.expect_err(what);
            assert_eq!(error.kind, BackendErrorKind::Rejected, "{what}: {error}");
            assert!(error.message.contains(needle), "{what}: {}", error.message);
        }
    }
    assert!(
        quiet.cluster.requests().is_empty(),
        "{:?}",
        quiet.cluster.requests()
    );
}

/// The reader's Pod is a different object under its own name, mounts the
/// task's claim read-only and carries nothing that is for work.
#[test]
fn the_reader_pod_mounts_the_storage_read_only_and_carries_nothing_for_work() {
    let (work, task, launch) = generated_pod(spec());
    let plan = manifest::plan(&launch, &config()).expect("a valid launch");
    let reader = manifest::reader_pod(&config(), NAMESPACE, &task, &launch, &plan);

    assert_eq!(reader["metadata"]["name"], task.reader.as_str());
    assert_ne!(task.reader, task.workload);
    assert_eq!(task.reader, format!("{}-reader", task.workload));
    assert_eq!(
        reader["metadata"]["labels"]["narsor.dev/component"],
        "reader"
    );
    assert_eq!(
        work["metadata"]["labels"]["narsor.dev/component"],
        "workload"
    );
    assert_eq!(reader["spec"]["restartPolicy"], "Never");
    // Its role is told to a person who lists the task's Pods (#325).
    assert_eq!(reader["metadata"]["labels"]["narsor.dev/role"], "reader");
    assert!(work["metadata"]["labels"].get("narsor.dev/role").is_none());
    let role = reader["metadata"]["annotations"]["narsor.dev/role-description"]
        .as_str()
        .expect("the role annotation");
    for part in ["read-only reader", "idle", "before the task starts work"] {
        assert!(role.contains(part), "{part} missing from: {role}");
    }

    let volumes = reader["spec"]["volumes"].as_array().unwrap();
    let claim = volumes
        .iter()
        .find(|v| v["name"] == "task-storage")
        .expect("the storage volume");
    assert_eq!(
        claim["persistentVolumeClaim"]["claimName"],
        task.storage.as_str()
    );
    assert_eq!(claim["persistentVolumeClaim"]["readOnly"], true);
    let container = &reader["spec"]["containers"][0];
    for mount in container["volumeMounts"].as_array().unwrap() {
        assert_eq!(mount["readOnly"], true, "every mount is read-only: {mount}");
    }
    let args: Vec<&str> = container["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert!(args.contains(&"--read-only"), "{args:?}");
    assert!(!args.contains(&"--launch-spec"), "{args:?}");
    for work_only in ["--secrets-dir", "--harness-home", "--claude-profile-source"] {
        assert!(
            !args.contains(&work_only),
            "{work_only} is for work: {args:?}"
        );
    }
    let names: Vec<&str> = volumes
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["task-storage", "narsor-runtime", "narsor-launch"]);
    assert_eq!(
        reader["spec"]["initContainers"].as_array().unwrap().len(),
        1,
        "the runtime bundle only, no tool packages"
    );
    // Its launch Secret is its own, named after the reader.
    assert_eq!(
        volumes[2]["secret"]["secretName"],
        names::launch_secret(&task.reader, &launch.incarnation).as_str()
    );
}

/// The cluster contract's Pod policy lets a `-reader` Pod mount its task's
/// claim only read-only, and the delete guard lets the controller delete it
/// like any task Pod.
#[test]
fn the_admission_policy_admits_a_read_only_reader_pod() {
    let documents = kind_policy_documents();
    let policies = of_kind(&documents, "ValidatingAdmissionPolicy");
    let pods = policies
        .iter()
        .find(|p| p["metadata"]["name"] == "narsor-task-pods")
        .expect("the Pod policy");
    let rules = pods["spec"]["validations"].to_string();
    assert!(rules.contains("-reader"), "{rules}");
    assert!(rules.contains("readOnly"), "{rules}");
    let guard = policies
        .iter()
        .find(|p| p["metadata"]["name"] == "narsor-controller-delete-guard")
        .expect("the delete guard");
    assert!(guard["spec"]["validations"].to_string().contains("reader"));
}

// ---------------------------------------------------------------------------
// The files and start scripts of components
// ---------------------------------------------------------------------------

/// A component whose script copies `agents`, a file in a folder and an
/// executable into HOME.
fn component(name: &str, agents: &str) -> ComponentCopy {
    let script = "cp -r \"$NARSOR_COMPONENT_FILES/.\" \"$HOME/\"\n";
    let mut content = std::collections::HashMap::new();
    let mut add = |text: &str| {
        let digest = sha2::Sha256::digest(text);
        let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        content.insert(digest.clone(), Arc::from(text.as_bytes()));
        digest
    };
    let script = add(script);
    let files = [
        ("AGENTS.md", agents, false),
        ("skills/review/SKILL.md", "review", false),
        ("bin/tool", "#!/bin/sh\necho ran\n", true),
    ]
    .map(|(path, text, executable)| {
        let sha256 = add(text);
        (path.to_string(), CatalogueFile { sha256, executable })
    });
    let manifest = ComponentStartManifest {
        component: name.into(),
        script: Some(script),
        files: files.into(),
    };
    ComponentCopy::new(manifest, &content).unwrap()
}

/// The names of the ConfigMaps that `pod` mounts, in order.
fn mounted_config_maps(pod: &Value) -> Vec<String> {
    let volumes = pod["spec"]["volumes"].as_array().unwrap();
    let sources = volumes
        .iter()
        .filter_map(|volume| volume["projected"]["sources"].as_array())
        .flatten();
    sources
        .filter_map(|source| source["configMap"]["name"].as_str())
        .map(str::to_string)
        .collect()
}

/// Runs the `start` scripts that `pod` is told to run, with its volume as the
/// kubelet shows it, and checks the private HOME they fill.
fn assert_scripts_fill_home(quiet: &Quiet, pod: &Value, agents: &str) {
    let container = &pod["spec"]["containers"][0];
    let mount = container["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|mount| mount["name"] == "component-files")
        .expect("the components are mounted");
    assert_eq!(mount["readOnly"], true);
    let mount_path = mount["mountPath"].as_str().unwrap();
    let volume = quiet
        .cluster
        .project_config_maps(pod, "component-files")
        .expect("every ConfigMap of the Pod exists");
    let args = runner_args(pod);
    let mounts = args
        .windows(2)
        .filter(|pair| pair[0] == "--component-start")
        .map(|pair| volume.join(Path::new(&pair[1]).strip_prefix(mount_path).unwrap()))
        .collect();
    let (home, work_dir) = (volume.join("home"), volume.join("work"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();

    narsor_shared::component_start::StartScripts {
        mounts,
        home: home.clone(),
        work_dir,
        path: std::env::var("PATH").unwrap(),
        masker: Default::default(),
        remedy: String::new(),
        time_limit: Duration::from_secs(20),
    }
    .run()
    .unwrap();

    let read = |path: &str| std::fs::read_to_string(home.join(path)).unwrap();
    assert_eq!(read("AGENTS.md"), agents);
    assert_eq!(read("skills/review/SKILL.md"), "review");
    let ran = std::process::Command::new(home.join("bin/tool"))
        .output()
        .expect("the tool is executable again");
    assert_eq!(ran.stdout, b"ran\n");
}

/// A task Pod and the automation worker's Pod mount the files of their
/// components from immutable ConfigMaps that no object owns, and only with
/// the volume types of the cluster contract. A reader gets none of them.
#[tokio::test]
async fn a_pod_gets_the_files_of_its_components_from_projected_config_maps() {
    let quiet = Quiet::with(worker_config());
    let backend = in_pod(&quiet, "uid-1");
    let task = task_resources(&backend, "task-1");
    let mut launch = launch_of("task-1", 1, spec());
    launch.start.components = vec![component("agent", "task rules")];
    let mut worker = worker_launch("worker-1");
    worker.components = vec![component("agent", "worker rules")];

    backend.provision(&task, &launch).await.unwrap();
    backend
        .create_automation_worker(&owner_runtime(), &worker)
        .await
        .unwrap();

    let work = quiet.cluster.pod(&task.workload).unwrap();
    let automation = quiet.cluster.pod("narsor-automation-worker").unwrap();
    assert_scripts_fill_home(&quiet, &work, "task rules");
    assert_scripts_fill_home(&quiet, &automation, "worker rules");
    let plan = manifest::plan(&launch, &config()).unwrap();
    let reader = manifest::reader_pod(&config(), NAMESPACE, &task, &launch, &plan);
    assert!(mounted_config_maps(&reader).is_empty());
    assert!(!runner_args(&reader).contains(&"--component-start".to_string()));
    for pod in [&work, &automation, &reader] {
        for volume in pod["spec"]["volumes"].as_array().unwrap() {
            let kinds = ["emptyDir", "persistentVolumeClaim", "secret", "projected"];
            assert!(
                kinds.iter().any(|kind| volume.get(kind).is_some()),
                "the cluster contract refuses {volume}"
            );
        }
    }
    for (name, config_map) in quiet.cluster.config_maps() {
        assert!(name.starts_with("narsor-component-"), "{name}");
        assert_eq!(config_map["immutable"], true);
        assert!(config_map["metadata"]["ownerReferences"].is_null());
    }
}

/// The ConfigMap of a component stays while the active version has it, also
/// after its last task is gone, and while a Pod that did not end uses it.
/// The controller leaves every other ConfigMap alone.
#[tokio::test]
async fn a_config_map_of_a_component_stays_until_no_version_and_no_pod_needs_it() {
    let quiet = Quiet::new();
    let backend = &quiet.backend;
    quiet.cluster.seed_config_map("narsor-catalog");
    let (old, new) = (component("agent", "old"), component("agent", "new"));
    let task = task_resources(backend, "task-1");
    let mut launch = launch_of("task-1", 1, spec());
    launch.start.components = vec![old.clone()];
    backend.provision(&task, &launch).await.unwrap();
    let old_name = mounted_config_maps(&quiet.cluster.pod(&task.workload).unwrap()).remove(0);
    let exists = |name: &str| quiet.cluster.config_maps().contains_key(name);

    // Deleted with its task, but still of the active version.
    let short = task_resources(backend, "task-2");
    let mut short_launch = launch_of("task-2", 1, spec());
    short_launch.start.components = vec![new.clone()];
    backend.provision(&short, &short_launch).await.unwrap();
    let new_name = mounted_config_maps(&quiet.cluster.pod(&short.workload).unwrap()).remove(0);
    backend.archive(&short).await.unwrap();
    backend.keep_component_copies(&[new]).await.unwrap();
    assert!(exists(&new_name), "the active version has it");
    assert!(exists(&old_name), "a Pod uses it");

    // A version without the component, then the end of the Pod.
    backend.keep_component_copies(&[]).await.unwrap();
    assert!(!exists(&new_name) && exists(&old_name));
    quiet.cluster.end_pod(&task.workload);
    backend.keep_component_copies(&[]).await.unwrap();
    assert!(!exists(&old_name));
    assert!(exists("narsor-catalog"));
}

// ---------------------------------------------------------------------------
// The task egress allowlist
// ---------------------------------------------------------------------------

fn allowlist(revision: &str, hosts: &[&str]) -> ControllerTaskEgress {
    ControllerTaskEgress {
        entries: hosts
            .iter()
            .map(|host| EgressEntryForm {
                host: Some(host.to_string()),
                ..EgressEntryForm::default()
            })
            .collect(),
        revision: revision.to_string(),
    }
}

/// The file the filters read, as the ConfigMap holds it now.
fn allowlist_file(cluster: &MockCluster) -> TaskEgressAllowlistFile {
    let config_map = &cluster.config_maps()[ALLOWLIST_CONFIG_MAP];
    let text = config_map["data"][ALLOWLIST_FILE_KEY].as_str().unwrap();
    serde_json::from_str(text).unwrap()
}

fn allowlist_writes(cluster: &MockCluster) -> Vec<String> {
    cluster
        .mutations()
        .into_iter()
        .filter(|request| request.path.contains("/configmaps"))
        .map(|request| request.method)
        .collect()
}

/// Running filters see a change of the allowlist without a restart: the
/// controller writes each revision into the one ConfigMap they mount,
/// with the server that the task can always reach.
#[tokio::test]
async fn a_new_allowlist_revision_updates_the_one_allowlist_config_map() {
    let quiet = Quiet::new();
    let backend = &quiet.backend;
    let url = "http://narsor-server.narsor-user.svc:8081";

    backend
        .keep_task_egress(&allowlist("r1", &["api.example.com"]), url)
        .await
        .unwrap();
    backend
        .keep_task_egress(&allowlist("r2", &["api.example.com", "pypi.org"]), url)
        .await
        .unwrap();

    assert_eq!(allowlist_writes(&quiet.cluster), ["POST", "PUT"]);
    let names: Vec<String> = quiet.cluster.config_maps().into_keys().collect();
    assert_eq!(names, [ALLOWLIST_CONFIG_MAP]);
    let file = allowlist_file(&quiet.cluster);
    assert_eq!(file.revision, "r2");
    assert_eq!(
        file.entries,
        ["api.example.com", "pypi.org"].map(|host| EgressEntry::Host {
            host: host.to_string(),
            ports: None,
        })
    );
    assert_eq!(
        file.server,
        EgressServerEndpoint {
            host: "narsor-server.narsor-user.svc".into(),
            port: 8081,
        }
    );
}

/// A Pod with the filter does not start without the ConfigMap it mounts:
/// before one is created, the controller makes sure the ConfigMap exists.
/// One made before the first write holds no entry; one that exists stays.
#[tokio::test]
async fn a_missing_allowlist_config_map_is_made_before_a_pod_needs_it() {
    let quiet = Quiet::new();
    let backend = &quiet.backend;
    let url = "https://narsor.example";

    backend.ensure_task_egress_allowlist(url).await.unwrap();
    let empty = allowlist_file(&quiet.cluster);
    backend
        .keep_task_egress(&allowlist("r1", &["api.example.com"]), url)
        .await
        .unwrap();
    backend.ensure_task_egress_allowlist(url).await.unwrap();

    assert_eq!(empty.entries, []);
    assert_eq!(empty.server.port, 443);
    assert_eq!(allowlist_file(&quiet.cluster).revision, "r1");
}

// ---------------------------------------------------------------------------
// The automation worker
// ---------------------------------------------------------------------------

fn worker_config() -> KubernetesBackendConfig {
    KubernetesBackendConfig {
        runtime_bundle: Some(
            image(
                "registry.test/narsor/runtime",
                'b',
                ImageSource::RuntimeBundle,
            )
            .pinned,
        ),
        ..config()
    }
}

/// `quiet`'s adapter in the controller Pod with the UID `uid`.
fn in_pod(quiet: &Quiet, uid: &str) -> KubernetesBackend {
    quiet.backend.clone().with_own_pod(OwnerPod {
        name: "narsor-controller-x".into(),
        uid: uid.into(),
    })
}

/// The owner's automation runtime.
fn owner_runtime() -> RuntimeKey {
    RuntimeKey::owner(RuntimeKind::Automation)
}

/// What the controller sees of the owner's worker.
async fn owner_worker(backend: &KubernetesBackend) -> WorkerInstance {
    let mut workers = backend.observe_automation_workers().await.unwrap();
    workers
        .remove(&owner_runtime())
        .expect("the owner's worker")
}

fn worker_launch(incarnation: &str) -> WorkerLaunch {
    WorkerLaunch {
        incarnation: incarnation.into(),
        worker: WorkerSpec {
            image: format!(
                "registry.test/narsor-automation-image@sha256:{}",
                "c".repeat(64)
            ),
            reference: format!(
                "registry.test/narsor-automation-image:automation-abc@sha256:{}",
                "c".repeat(64)
            ),
            secrets: vec!["gitlab-token=env:GITLAB_TOKEN".parse().unwrap()],
            start: Vec::new(),
            version: None,
            identity: "sha256:definition".into(),
            visible_secrets: None,
        },
        components: Vec::new(),
        control_plane_url: "http://narsor-server:8081".into(),
        credential: RunnerCredential::new("nsw.worker-credential"),
    }
}

/// The names of every Secret a Pod's volumes mount.
fn mounted_secrets(pod: &Value) -> Vec<String> {
    pod["spec"]["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|volume| {
            let sources = volume["projected"]["sources"].as_array();
            std::iter::once(&volume["secret"]["secretName"]).chain(
                sources
                    .into_iter()
                    .flatten()
                    .map(|source| &source["secret"]["name"]),
            )
        })
        .filter_map(|name| name.as_str().map(str::to_string))
        .collect()
}

#[tokio::test]
async fn an_automation_worker_without_a_digest_is_refused() {
    let quiet = Quiet::with(worker_config());
    let backend = in_pod(&quiet, "uid-1");
    let mut launch = worker_launch("worker-1");
    launch.worker.reference = "registry.test/narsor-automation-image:automation-abc".into();

    let refused = backend
        .create_automation_worker(&owner_runtime(), &launch)
        .await
        .expect_err("a reference without a digest");

    assert!(refused.to_string().contains("automation-abc"), "{refused}");
    assert!(quiet.cluster.pod("narsor-automation-worker").is_none());
}

#[tokio::test]
async fn the_automation_worker_is_one_pod_of_the_published_image_owned_by_the_controllers() {
    let quiet = Quiet::with(worker_config());
    assert!(
        !quiet.backend.runs_automation_worker(),
        "a controller outside the cluster has no Pod to own the worker"
    );
    let backend = in_pod(&quiet, "uid-1");
    assert!(backend.runs_automation_worker());
    let launch = worker_launch("worker-1");

    backend
        .create_automation_worker(&owner_runtime(), &launch)
        .await
        .unwrap();

    let pod = quiet
        .cluster
        .pod("narsor-automation-worker")
        .expect("a Pod");
    let container = &pod["spec"]["containers"][0];
    assert_eq!(container["image"], launch.worker.reference.as_str());
    assert!(launch.worker.reference.contains(":automation-abc@sha256:"));
    assert_eq!(
        pod["metadata"]["annotations"]["narsor.dev/task-image"],
        launch.worker.image.as_str()
    );
    assert_eq!(
        container["command"],
        serde_json::json!(["/opt/narsor/bin/narsor-observer-worker"])
    );
    let args = container["args"].as_array().unwrap();
    assert!(
        args.ends_with(&[
            "--deliver-secret".into(),
            "gitlab-token=env:GITLAB_TOKEN".into()
        ]),
        "{args:?}"
    );
    assert_eq!(pod["spec"]["initContainers"][0]["name"], "runtime-bundle");
    let owner = &pod["metadata"]["ownerReferences"][0];
    assert_eq!(
        (&owner["kind"], &owner["uid"]),
        (&"Pod".into(), &"uid-1".into())
    );
    let credential = names::launch_secret("narsor-automation-worker", "worker-1");
    assert_eq!(
        mounted_secrets(&pod),
        [credential.clone(), "narsor-observer-secrets".into()]
    );
    assert!(
        !pod.to_string().contains("nsw.worker-credential"),
        "only the Secret holds the credential"
    );
    assert_eq!(quiet.cluster.secret_names(), [credential]);
    let seen = owner_worker(&backend).await;
    assert_eq!(seen.incarnation, "worker-1");
    assert_eq!(seen.image, launch.worker.image);
    assert_eq!(seen.identity, launch.worker.identity);
    assert_eq!(seen.phase, WorkerPhase::Starting);

    // A second one cannot exist, and removal waits for the Pod to go.
    assert!(backend
        .create_automation_worker(&owner_runtime(), &worker_launch("worker-2"))
        .await
        .is_err());
    quiet.cluster.hold_pod_deletion(true);
    let removal = backend
        .remove_automation_worker(&owner_runtime())
        .await
        .unwrap();
    assert!(!removal.is_complete());
    let going = owner_worker(&backend).await;
    assert_eq!(going.phase, WorkerPhase::Removing);
}

/// A set's worker is a Pod of its own beside the owner's, with its own
/// launch Secret, and a new controller finds both again by their runtime.
#[tokio::test]
async fn a_set_worker_is_a_pod_of_its_own_that_a_new_controller_finds_again() {
    let quiet = Quiet::with(worker_config());
    let backend = in_pod(&quiet, "uid-1");
    let team = RuntimeKey::of_set("team", RuntimeKind::Automation);

    backend
        .create_automation_worker(&owner_runtime(), &worker_launch("owner-1"))
        .await
        .unwrap();
    backend
        .create_automation_worker(&team, &worker_launch("team-1"))
        .await
        .unwrap();

    let pod = automation_worker::pod_name(&team);
    let worker = quiet.cluster.pod(&pod).expect("the team's Pod");
    assert_eq!(
        worker["metadata"]["labels"]["narsor.dev/component"],
        automation_worker::COMPONENT
    );
    assert_eq!(
        mounted_secrets(&worker)[0],
        names::launch_secret(&pod, "team-1")
    );
    let again = in_pod(&quiet, "uid-1");
    let seen: Vec<(RuntimeKey, String)> = again
        .observe_automation_workers()
        .await
        .unwrap()
        .into_iter()
        .map(|(key, worker)| (key, worker.incarnation))
        .collect();
    assert_eq!(
        seen,
        [
            (owner_runtime(), "owner-1".into()),
            (team.clone(), "team-1".into())
        ]
    );

    // Removing the team's worker leaves the owner's alone.
    again.remove_automation_worker(&team).await.unwrap();
    let phases: Vec<(RuntimeKey, bool)> = again
        .observe_automation_workers()
        .await
        .unwrap()
        .into_iter()
        .map(|(key, worker)| (key, worker.phase == WorkerPhase::Removing))
        .collect();
    assert!(
        phases == [(owner_runtime(), false), (team.clone(), true)]
            || phases == [(owner_runtime(), false)],
        "{phases:?}"
    );
}

#[test]
fn no_task_pod_mounts_the_automations_secrets_or_a_worker_credential() {
    let mut environment = environment();
    environment.secrets.push(github_secret());
    let (work, task, launch) = generated_pod(spec_with(
        environment.sealed(),
        ResourceProfile::new(1500, 3072),
    ));
    let plan = manifest::plan(&launch, &config()).unwrap();
    let reader = manifest::reader_pod(&config(), NAMESPACE, &task, &launch, &plan);
    for pod in [work, reader] {
        for secret in mounted_secrets(&pod) {
            assert!(
                secret != "narsor-observer-secrets"
                    && !secret.starts_with("narsor-automation-worker"),
                "a task Pod mounts a Secret of the automation worker"
            );
        }
    }
}

/// Why a worker does not run reaches the owner in Kubernetes' own words.
#[test]
fn the_end_of_a_worker_pod_is_told_by_the_most_specific_reason() {
    let ended = |code: i32, message: &str| {
        serde_json::json!({"phase": "Failed", "containerStatuses": [{
            "name": "automation-worker",
            "state": {"terminated": {"exitCode": code, "message": message, "reason": "Error"}},
        }]})
    };
    let cases = [
        (ended(3, "Error: 401"), "refused its credential"),
        (ended(1, "starting\nno /bin/sh\n"), "no /bin/sh"),
        (
            serde_json::json!({"phase": "Failed", "reason": "Evicted", "message": "low on memory"}),
            "low on memory",
        ),
        (
            serde_json::json!({"phase": "Pending", "initContainerStatuses": [{
                "name": "runtime-bundle",
                "state": {"waiting": {"reason": "ImagePullBackOff", "message": "no such image"}},
            }], "containerStatuses": [{
                "name": "automation-worker",
                "state": {"waiting": {"reason": "PodInitializing"}},
            }]}),
            "no such image",
        ),
        (
            serde_json::json!({"phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "message": "Insufficient memory",
            }]}),
            "Insufficient memory",
        ),
        (serde_json::json!({"phase": "Pending"}), "within 60 s"),
    ];
    for (status, expected) in cases {
        let pod = serde_json::from_value(serde_json::json!({"status": status})).unwrap();
        let problem = automation_worker::end_of(&pod, 60);
        assert!(problem.contains(expected), "{expected}: {problem}");
    }
}

/// #308: a namespace quota that has no room refuses the Pod with 403; the
/// launch fails as a quota, any other refusal as refused.
#[tokio::test]
async fn a_pod_the_quota_refuses_fails_as_quota_exceeded() {
    let quiet = Quiet::new();
    let task = task_resources(&quiet.backend, "task-1");
    quiet.cluster.refuse_pods_for_quota(true);

    let refused = quiet
        .backend
        .provision(&task, &launch_of("task-1", 1, spec()))
        .await
        .expect_err("the quota refuses the Pod");

    assert_eq!(refused.kind, BackendErrorKind::Rejected);
    assert_eq!(refused.cause, Some(ProvisioningFailureCause::QuotaExceeded));
    assert!(refused.message.contains("exceeded quota"), "{refused}");
}

/// #308: why a task Pod does not start is its start problem, while it waits
/// and after the start timeout made it a loss.
#[tokio::test]
async fn a_task_pod_that_cannot_start_names_its_cause_before_and_after_the_timeout() {
    let image = serde_json::json!({"phase": "Pending", "containerStatuses": [{
        "name": manifest::RUNNER_CONTAINER,
        "state": {"waiting": {"reason": "ImagePullBackOff", "message": "Back-off pulling image"}},
    }]});
    let unschedulable = serde_json::json!({"phase": "Pending", "conditions": [{
        "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
        "message": "0/3 nodes are available: 3 Insufficient memory.",
    }]});
    let cases = [
        (
            image,
            ProvisioningFailureCause::ImageUnavailable,
            "Back-off pulling image",
        ),
        (
            unschedulable,
            ProvisioningFailureCause::Unschedulable,
            "Insufficient memory",
        ),
    ];
    for (status, cause, said) in cases {
        for (timeout, phase) in [
            (3600, WorkloadPhase::Starting),
            (0, WorkloadPhase::Exited { code: None }),
        ] {
            let mut config = config();
            config.start_timeout_secs = timeout;
            let quiet = Quiet::with(config);
            let task = task_resources(&quiet.backend, "task-1");
            quiet
                .backend
                .provision(&task, &launch_of("task-1", 1, spec()))
                .await
                .expect("provision");
            assert!(quiet.cluster.set_pod_status(&task.workload, status.clone()));

            let workload = quiet
                .backend
                .observe(&task)
                .await
                .unwrap()
                .workload
                .unwrap();

            assert_eq!(workload.phase, phase, "{cause:?}");
            let problem = workload.problem.expect("the start problem");
            assert_eq!(problem.cause, cause);
            assert!(problem.message.contains(said), "{}", problem.message);
        }
    }
}

/// Admission is the second barrier: only the Pods of the workers' names —
/// the owner's and each set's — are automation workers, mount their Secrets
/// and may be deleted as one.
#[test]
fn the_admission_policies_know_the_automation_workers_by_their_names() {
    let documents = kind_policy_documents();
    let policies = of_kind(&documents, "ValidatingAdmissionPolicy");
    for name in ["narsor-task-pods", "narsor-controller-delete-guard"] {
        let policy = policies
            .iter()
            .find(|p| p["metadata"]["name"] == name)
            .unwrap_or_else(|| panic!("the {name} policy"));
        let rules = policy["spec"]["validations"].to_string();
        assert!(rules.contains(automation_worker::COMPONENT), "{name}");
        assert!(rules.contains(automation_worker::POD), "{name}");
        assert!(rules.contains(automation_worker::SET_POD_START), "{name}");
        if name == "narsor-task-pods" {
            assert!(rules.contains(automation_worker::SECRETS), "{name}");
        }
    }
    let kyverno = yaml_documents_in(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("deploy/site-profiles/rancher-kyverno/manifests"),
    );
    let rules = of_kind(&kyverno, "Policy")[0]["spec"]["rules"].to_string();
    assert!(rules.contains(&format!("{}*-w", automation_worker::SET_POD_START)));
}

/// The adapter starts, observes and stops the reader as a Pod of its own:
/// the workload and the storage are never touched by it, and it needs the
/// storage to exist.
#[tokio::test]
async fn the_reader_is_a_pod_of_its_own_on_the_same_claim() {
    let quiet = Quiet::new();
    let task = task_resources(&quiet.backend, "task-1");
    let launch = launch_of("task-1", 1, spec());

    // No storage, nothing to read.
    let refused = quiet
        .backend
        .start_reader(&task, &launch)
        .await
        .expect_err("no storage");
    assert_eq!(
        refused.kind,
        narsor_controller_runtime::backend::BackendErrorKind::StorageMissing
    );
    assert!(quiet.cluster.pod_names().is_empty());

    quiet
        .backend
        .provision(&task, &launch)
        .await
        .expect("provision");
    quiet.backend.release_compute(&task).await.expect("stopped");
    wait_until("the workload Pod to go", async || {
        quiet
            .backend
            .observe(&task)
            .await
            .unwrap()
            .workload
            .is_none()
    })
    .await;
    assert!(quiet.backend.observe_reader(&task).await.unwrap().is_none());

    let reader_launch = launch_of("task-1", 1, spec());
    let started = quiet
        .backend
        .start_reader(&task, &reader_launch)
        .await
        .expect("start the reader");
    assert!(started.created);
    assert_eq!(started.workload.incarnation, reader_launch.incarnation);
    let again = quiet
        .backend
        .start_reader(&task, &launch_of("task-1", 1, spec()))
        .await
        .expect("reconcile");
    assert!(!again.created);
    assert_eq!(again.workload.uid, started.workload.uid);

    assert_eq!(
        quiet.cluster.pod_names(),
        std::slice::from_ref(&task.reader)
    );
    let pod = quiet.cluster.pod(&task.reader).expect("the reader Pod");
    assert_eq!(
        pod["spec"]["volumes"][0]["persistentVolumeClaim"]["readOnly"],
        true
    );
    let observed = quiet.backend.observe(&task).await.unwrap();
    assert!(
        observed.workload.is_none(),
        "the reader is not the workload"
    );
    assert!(observed.storage.exists());

    let removed = quiet.backend.stop_reader(&task).await.expect("stop");
    assert!(removed.issued(), "{removed:?}");
    wait_until("the reader to go", async || {
        quiet.backend.observe_reader(&task).await.unwrap().is_none()
    })
    .await;
    assert!(quiet.cluster.pvc(&task.storage).is_some(), "storage stays");
    assert!(quiet
        .backend
        .stop_reader(&task)
        .await
        .unwrap()
        .is_complete());
}

/// The resource names are DNS-1123 labels and stay apart for task ids that
/// differ only in case or punctuation.
#[test]
fn resource_names_are_dns_safe_and_injective() {
    let dir = scratch();
    let backend = KubernetesBackend::new(
        &narsor_controller::kubernetes::client::ClusterAccess::explicit(
            "http://127.0.0.1:1",
            NAMESPACE,
        ),
        config(),
    )
    .unwrap();
    let mut seen = BTreeSet::new();
    for key in [
        "Task_1",
        "task-1",
        "task.1",
        "TASK.1",
        "t",
        &"Z".repeat(128),
    ] {
        let task = task_resources(&backend, key);
        assert!(names::is_dns_label(&task.workload), "{}", task.workload);
        assert!(names::is_dns_label(&task.storage), "{}", task.storage);
        assert!(names::is_dns_label(&task.reader), "{}", task.reader);
        assert_ne!(task.reader, task.workload);
        assert_eq!(task.storage, format!("{}-storage", task.workload));
        assert!(seen.insert(task.workload.clone()), "{key} collides");
        assert_eq!(task_resources(&backend, key), task, "deterministic");
    }
    assert!(backend
        .resources(&TaskId::parse("x").unwrap(), "../evil")
        .is_err());
    let _ = std::fs::remove_dir_all(dir);
}

// ---------------------------------------------------------------------------
// The adapter against the mock API
// ---------------------------------------------------------------------------

/// Provision creates the PVC, the Pod and its launch Secret (owned by the
/// Pod); repeating it returns the existing Pod instead of a second one.
#[tokio::test]
async fn provision_creates_once_and_reconciles_by_name() {
    let quiet = Quiet::new();
    let task = task_resources(&quiet.backend, "task-1");
    let launch = launch_of("task-1", 1, spec());

    let first = quiet
        .backend
        .provision(&task, &launch)
        .await
        .expect("provision");
    assert!(first.created_workload && first.created_storage);
    assert_eq!(first.workload.phase, WorkloadPhase::Starting);
    assert_eq!(first.workload.incarnation, launch.incarnation);
    assert_eq!(first.workload.launch_generation, 1);

    let again = launch_of("task-1", 1, spec());
    let second = quiet
        .backend
        .provision(&task, &again)
        .await
        .expect("reconcile");
    assert!(!second.created_workload && !second.created_storage);
    assert_eq!(second.workload.uid, first.workload.uid);
    assert_eq!(
        second.workload.incarnation, launch.incarnation,
        "the existing Pod, unchanged"
    );

    assert_eq!(
        quiet.cluster.pod_names(),
        std::slice::from_ref(&task.workload)
    );
    let secrets = quiet.cluster.created_of("Secret");
    assert_eq!(
        secrets.len(),
        1,
        "no launch Secret for a Pod that was not created"
    );
    let secret = &secrets[0];
    assert_eq!(secret["immutable"], true);
    assert_eq!(secret["metadata"]["ownerReferences"][0]["kind"], "Pod");
    assert_eq!(
        secret["metadata"]["ownerReferences"][0]["uid"],
        first.workload.uid.as_str()
    );
    assert_eq!(
        secret["stringData"]["credential"],
        "nsr.secret-runner-credential"
    );
    assert_eq!(
        secret["stringData"].as_object().unwrap().len(),
        1,
        "the credential only; the runner fetches the spec (R5)"
    );

    let pvc = quiet.cluster.pvc(&task.storage).expect("the PVC");
    assert!(
        pvc["metadata"]["ownerReferences"].is_null(),
        "the PVC outlives every Pod"
    );
    assert_eq!(pvc["spec"]["storageClassName"], DELETE_CLASS);
    assert_eq!(
        pvc["spec"]["accessModes"],
        serde_json::json!(["ReadWriteOnce"])
    );
    // Never a read of a Secret: the controller holds no such permission.
    assert!(quiet
        .cluster
        .requests()
        .iter()
        .all(|r| !(r.path.contains("/secrets") && r.method != "POST")));
}

/// Pause preserves the PVC while removing the Pod; the Pod's launch Secret
/// goes with it; resume creates one Pod on the same PVC (U5 scenario 4).
#[tokio::test]
async fn release_keeps_the_storage_and_resume_reuses_it() {
    let quiet = Quiet::new();
    let task = task_resources(&quiet.backend, "task-1");
    let first = quiet
        .backend
        .provision(&task, &launch_of("task-1", 1, spec()))
        .await
        .unwrap();
    let pvc_uid = quiet.cluster.pvc(&task.storage).unwrap()["metadata"]["uid"].clone();

    quiet.cluster.hold_pod_deletion(true);
    assert_eq!(
        quiet.backend.release_compute(&task).await.unwrap(),
        Removal::Initiated
    );
    let workload = quiet.backend.observe(&task).await.unwrap().workload;
    let workload = workload.expect("the Pod is still terminating");
    assert_eq!(workload.phase, WorkloadPhase::Deleting);
    assert!(workload.resource_generation > first.workload.resource_generation);
    assert_eq!(
        quiet.backend.release_compute(&task).await.unwrap(),
        Removal::InProgress
    );
    quiet.cluster.hold_pod_deletion(false);
    assert!(quiet
        .backend
        .observe(&task)
        .await
        .unwrap()
        .workload
        .is_none());
    assert_eq!(
        quiet.backend.release_compute(&task).await.unwrap(),
        Removal::AlreadyAbsent
    );
    assert!(
        quiet.cluster.secret_names().is_empty(),
        "the launch Secret went with its Pod"
    );
    assert_eq!(
        quiet.backend.observe(&task).await.unwrap().storage,
        StorageState::Present
    );

    let resumed = quiet
        .backend
        .resume(&task, &launch_of("task-1", 2, spec()))
        .await
        .unwrap();
    assert!(resumed.created_workload && !resumed.created_storage);
    assert_ne!(resumed.workload.uid, first.workload.uid);
    assert_eq!(
        quiet.cluster.pvc(&task.storage).unwrap()["metadata"]["uid"],
        pvc_uid,
        "the same PVC"
    );
    let pods = quiet.cluster.created_of("Pod");
    assert_eq!(pods.len(), 2);
    assert!(pods.iter().all(
        |pod| pod["spec"]["volumes"][0]["persistentVolumeClaim"]["claimName"]
            == task.storage.as_str()
    ));
    assert_eq!(quiet.cluster.created_of("PersistentVolumeClaim").len(), 1);
}

/// A relaunch never recreates storage: a missing PVC is `StorageMissing`,
/// a PVC being deleted (an archive under way) is waited out — so a
/// tombstoned task is never brought back (U5 race scenario).
#[tokio::test]
async fn relaunch_never_recreates_or_races_deleted_storage() {
    let quiet = Quiet::new();
    let task = task_resources(&quiet.backend, "task-1");
    let error = quiet
        .backend
        .resume(&task, &launch_of("task-1", 2, spec()))
        .await
        .expect_err("no storage");
    assert_eq!(error.kind, BackendErrorKind::StorageMissing);
    assert!(quiet.cluster.mutations().is_empty());

    quiet
        .backend
        .provision(&task, &launch_of("task-1", 1, spec()))
        .await
        .unwrap();
    quiet.cluster.hold_pvc_deletion(true);
    let archive = quiet.backend.archive(&task).await.unwrap();
    assert!(!archive.is_complete());
    let backend = quiet.backend.clone();
    let probe = task.clone();
    wait_until("the PVC deletion to start", async || {
        backend.archive(&probe).await.unwrap();
        backend.observe(&probe).await.unwrap().storage == StorageState::Deleting
    })
    .await;
    assert_eq!(
        quiet.backend.observe(&task).await.unwrap().storage,
        StorageState::Deleting
    );

    let pods_before = quiet.cluster.created_of("Pod").len();
    for resume in [false, true] {
        let launch = launch_of("task-1", 3, spec());
        let error = if resume {
            quiet.backend.resume(&task, &launch).await
        } else {
            quiet.backend.provision(&task, &launch).await
        }
        .expect_err("storage being deleted");
        assert_eq!(error.kind, BackendErrorKind::Transient, "{error}");
    }
    assert_eq!(
        quiet.cluster.created_of("Pod").len(),
        pods_before,
        "no Pod over a dying PVC"
    );

    // Archive reports success only after both deletions are observed.
    assert!(!quiet.backend.archive(&task).await.unwrap().is_complete());
    quiet.cluster.hold_pvc_deletion(false);
    let backend = quiet.backend.clone();
    let probe = task.clone();
    wait_until("the archive to complete", async || {
        backend.archive(&probe).await.unwrap().is_complete()
    })
    .await;
    assert!(quiet.cluster.pod(&task.workload).is_none());
    assert!(quiet.cluster.pvc(&task.storage).is_none());
    let progress = quiet.backend.archive(&task).await.unwrap();
    assert_eq!(progress.workload, Removal::AlreadyAbsent);
    assert_eq!(progress.storage, Removal::AlreadyAbsent);
}

/// Provisioning and archiving never read a StorageClass: the controller
/// holds no permission for it, and the claim is deleted whatever its class.
#[tokio::test]
async fn archive_deletes_the_task_storage_without_reading_storage_classes() {
    let quiet = Quiet::new();
    let task = task_resources(&quiet.backend, "task-1");
    quiet
        .backend
        .provision(&task, &launch_of("task-1", 1, spec()))
        .await
        .unwrap();
    let backend = quiet.backend.clone();
    let probe = task.clone();
    wait_until("the archive to complete", async || {
        backend.archive(&probe).await.unwrap().is_complete()
    })
    .await;

    assert!(quiet.cluster.pvc(&task.storage).is_none());
    let requests = quiet.cluster.requests();
    assert!(
        requests
            .iter()
            .any(|request| request.method == "DELETE" && request.path.contains(&task.storage)),
        "the claim was deleted"
    );
    assert!(
        requests
            .iter()
            .all(|request| !request.path.contains("storageclasses")),
        "{requests:?}"
    );
}

/// Observation maps Pod phases, exit codes and deletion onto the neutral
/// phases with a monotonic resource generation, and refuses an object of
/// that name that is not the task's.
#[tokio::test]
async fn observation_is_normalized_and_foreign_objects_are_refused() {
    let quiet = Quiet::new();
    let task = task_resources(&quiet.backend, "task-1");
    assert!(quiet
        .backend
        .observe(&task)
        .await
        .unwrap()
        .workload
        .is_none());
    let provisioned = quiet
        .backend
        .provision(&task, &launch_of("task-1", 4, spec()))
        .await
        .unwrap();
    let starting = provisioned.workload;
    assert_eq!(starting.phase, WorkloadPhase::Starting);

    // The kubelet is off here: the test plays it.
    quiet.cluster.fail_requests(1);
    let error = quiet.backend.observe(&task).await.expect_err("API down");
    assert_eq!(error.kind, BackendErrorKind::Transient);

    let observed = quiet.backend.observe(&task).await.unwrap();
    assert_eq!(observed.workload.as_ref().unwrap().uid, starting.uid);
    assert!(quiet.cluster.evict(&task.workload));
    let deleting = quiet.backend.observe(&task).await.unwrap().workload;
    if let Some(deleting) = deleting {
        assert_eq!(deleting.phase, WorkloadPhase::Deleting);
        assert!(deleting.resource_generation > starting.resource_generation);
    }

    // An object under the task's name that someone else made.
    let other = task_resources(&quiet.backend, "task-2");
    let mut foreign = task.clone();
    foreign.workload = other.workload.clone();
    foreign.storage = other.storage.clone();
    quiet
        .backend
        .provision(&other, &launch_of("task-2", 1, spec()))
        .await
        .unwrap();
    let error = quiet.backend.observe(&foreign).await.expect_err("not ours");
    assert_eq!(error.kind, BackendErrorKind::Rejected);
    assert!(
        quiet.backend.release_compute(&foreign).await.is_err(),
        "never deleted"
    );
    assert!(quiet.cluster.pod(&other.workload).is_some());
}

// ---------------------------------------------------------------------------
// The Pod watch that wakes the controller (R4)
// ---------------------------------------------------------------------------

/// A provisioned task, with the adapter already following its Pods
/// (nothing changed since it listed them). The watch tests run on paused
/// tokio time: a wait for a wake that does not come ends only once the
/// follower has nothing left to do, so "not woken" is not a race.
async fn watched(quiet: &Quiet) -> TaskResources {
    let task = task_resources(&quiet.backend, "task-1");
    quiet
        .backend
        .provision(&task, &launch_of("task-1", 1, spec()))
        .await
        .unwrap();
    let woken = tokio::time::timeout(Duration::from_millis(50), quiet.backend.changed()).await;
    assert!(woken.is_err(), "nothing changed since the list");
    wait_until("the Pod watch", async || quiet.cluster.pod_watches() == 1).await;
    task
}

/// A Pod whose runner fails wakes the controller at once, and its
/// observation then sees the exit.
#[tokio::test(start_paused = true)]
async fn a_pod_that_fails_wakes_the_controller_whose_observation_sees_it() {
    let quiet = Quiet::new();
    let task = watched(&quiet).await;

    assert!(quiet.cluster.fail_pod(&task.workload, 137));

    tokio::time::timeout(Duration::from_secs(5), quiet.backend.changed())
        .await
        .expect("woken by the failure");
    let observed = quiet.backend.observe(&task).await.unwrap().workload;
    assert_eq!(
        observed.unwrap().phase,
        WorkloadPhase::Exited { code: Some(137) }
    );
}

/// A change made while the watch ended and its version expired (410 Gone)
/// reaches no watch: the adapter lists again and wakes the controller
/// anyway, then follows the Pods from the new list.
#[tokio::test(start_paused = true)]
async fn an_expired_pod_watch_lists_again_without_missing_a_wake() {
    let quiet = Quiet::new();
    let task = watched(&quiet).await;

    assert!(quiet.cluster.evict_unwatched(&task.workload));

    tokio::time::timeout(Duration::from_secs(5), quiet.backend.changed())
        .await
        .expect("woken after listing again");
    assert_eq!(quiet.cluster.pod_lists(), 2, "listed again");
    let other = task_resources(&quiet.backend, "task-2");
    quiet
        .backend
        .provision(&other, &launch_of("task-2", 1, spec()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), quiet.backend.changed())
        .await
        .expect("woken by a new Pod through the renewed watch");
}

/// With a Role from before the watch (no list or watch on pods) nothing
/// wakes the controller and the adapter keeps working: the follower retries
/// with a growing pause instead of hammering the API server.
#[tokio::test(start_paused = true)]
async fn a_role_without_the_pod_watch_leaves_the_controller_at_its_periodic_pace() {
    let quiet = Quiet::new();
    quiet.cluster.forbid_pod_watch(true);
    let task = task_resources(&quiet.backend, "task-1");
    quiet
        .backend
        .provision(&task, &launch_of("task-1", 1, spec()))
        .await
        .unwrap();

    let woken = tokio::time::timeout(Duration::from_secs(60), quiet.backend.changed()).await;

    assert!(woken.is_err(), "nothing wakes it");
    let lists = quiet.cluster.pod_list_times();
    let pauses: Vec<Duration> = lists.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(pauses.len() >= 2, "retried: {pauses:?}");
    assert!(
        pauses.windows(2).all(|pair| pair[0] <= pair[1]) && pauses[0] < pauses[pauses.len() - 1],
        "a growing pause, not a loop: {pauses:?}"
    );
    let observed = quiet.backend.observe(&task).await.unwrap().workload;
    assert_eq!(observed.unwrap().phase, WorkloadPhase::Starting);
}

/// A watch the server closes after a healthy round (its `timeoutSeconds`
/// on a quiet namespace) is opened again at once; one the server closes
/// right after opening it is opened again only after a pause, like a
/// failure, so a server that keeps doing so is not hammered.
#[tokio::test(start_paused = true)]
async fn a_watch_ended_after_a_long_quiet_round_is_reopened_at_once_and_a_quick_end_after_a_pause()
{
    for (open_for, at_once) in [(Duration::from_secs(60), true), (Duration::ZERO, false)] {
        let quiet = Quiet::new();
        watched(&quiet).await;
        tokio::time::sleep(open_for).await;

        let ended = tokio::time::Instant::now();
        quiet.cluster.end_pod_watches();
        wait_until("the watch opened again", async || {
            quiet.cluster.pod_watches() == 2
        })
        .await;

        let reopened_after = quiet.cluster.pod_watch_times()[1] - ended;
        assert_eq!(
            reopened_after.is_zero(),
            at_once,
            "open for {open_for:?}: reopened after {reopened_after:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// End to end through the controller
// ---------------------------------------------------------------------------

/// AE1 + AE5: two tasks of one repository run side by side on the same
/// pinned base image and runtime bundle, without building any image, each
/// with its own PVC and limits; pausing one leaves the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_tasks_share_pinned_images_but_nothing_writable() {
    let Some(mut h) = Harness::<KubernetesTarget>::new().await else {
        return;
    };
    h.start_controller();
    h.create("task-a");
    h.create("task-b");
    h.wait_runner_state("task-a", RunnerState::Running).await;
    h.wait_runner_state("task-b", RunnerState::Running).await;
    let cluster = Arc::clone(&h.target.cluster);
    let (a, b) = (h.resources("task-a"), h.resources("task-b"));

    let pods = cluster.created_of("Pod");
    assert_eq!(pods.len(), 2);
    let images = |pod: &Value| -> Vec<String> {
        ["initContainers", "containers"]
            .iter()
            .flat_map(|key| pod["spec"][key].as_array().unwrap().clone())
            .map(|c| c["image"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        images(&pods[0]),
        images(&pods[1]),
        "the same pinned images (AE5)"
    );
    // The instance's one task egress allowlist is no object of a task.
    let kinds: BTreeSet<String> = cluster
        .created()
        .iter()
        .filter(|o| o["metadata"]["name"] != ALLOWLIST_CONFIG_MAP)
        .map(|o| o["kind"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        kinds,
        BTreeSet::from([
            "Pod".into(),
            "PersistentVolumeClaim".into(),
            "Secret".into()
        ]),
        "no image build, no other object"
    );
    for pod in &pods {
        assert_eq!(
            pod["spec"]["containers"][0]["resources"]["limits"]["memory"],
            "3072Mi"
        );
    }
    let claims: BTreeSet<&str> = pods
        .iter()
        .map(|p| {
            p["spec"]["volumes"][0]["persistentVolumeClaim"]["claimName"]
                .as_str()
                .unwrap()
        })
        .collect();
    assert_eq!(
        claims,
        BTreeSet::from([a.storage.as_str(), b.storage.as_str()])
    );

    // Each runner works on its own claim, as the Pod mounts it.
    h.wait_for("work on both claims", |_| {
        [&a, &b].iter().all(|task| {
            cluster
                .volume_dir(&task.storage)
                .is_some_and(|dir| dir.join("stub-runner").is_dir())
        })
    })
    .await;
    assert_ne!(
        cluster.volume_dir(&a.storage),
        cluster.volume_dir(&b.storage)
    );

    h.must("task-a", OwnerCommand::Pause, "pause-a");
    h.wait_runner_state("task-a", RunnerState::Stopped).await;
    assert!(cluster.pod(&a.workload).is_none());
    assert!(
        cluster.pvc(&a.storage).is_some(),
        "storage kept through the pause"
    );
    assert!(cluster.pod(&b.workload).is_some());
    assert_eq!(h.runner_state("task-b"), RunnerState::Running);

    // Resume: one new Pod on the same claim.
    let work = cluster.volume_dir(&a.storage).unwrap();
    h.must("task-a", OwnerCommand::Resume, "resume-a");
    h.wait_runner_state("task-a", RunnerState::Running).await;
    assert_eq!(cluster.volume_dir(&a.storage).unwrap(), work);
    assert_eq!(cluster.created_of("PersistentVolumeClaim").len(), 2);
    assert_eq!(cluster.created_of("Pod").len(), 3);
}

/// AE4: a Pod deleted behind the controller's back (an eviction) makes the
/// task Interrupted; the resume policy replaces it without the owner, and
/// the resumed runner continues on the same storage.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_evicted_pod_is_replaced_automatically() {
    let Some(mut h) = Harness::<KubernetesTarget>::new().await else {
        return;
    };
    h.start_controller();
    h.running("task-1").await;
    let cluster = Arc::clone(&h.target.cluster);
    let task = h.resources("task-1");
    assert!(cluster.evict(&task.workload));
    h.wait_for("the replacement Pod", |h| {
        cluster.created_of("Pod").len() == 2 && h.runner_state("task-1") == RunnerState::Running
    })
    .await;
    assert_eq!(cluster.created_of("PersistentVolumeClaim").len(), 1);
    assert!(h
        .reported("task-1")
        .contains(&Observation::WorkloadLost { state_known: true }));
    assert_eq!(
        backend_contract_support::auto_resumes(&h.events("task-1")),
        vec![(1, 5)]
    );
}

/// Without the resume policy an evicted Pod waits for the owner (R13).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_evicted_pod_waits_for_the_owner_without_the_policy() {
    let Some(mut h) = Harness::<KubernetesTarget>::without_auto_resume().await else {
        return;
    };
    h.start_controller();
    h.running("task-1").await;
    let cluster = Arc::clone(&h.target.cluster);
    let task = h.resources("task-1");
    assert!(cluster.evict(&task.workload));
    h.wait_runner_state("task-1", RunnerState::Interrupted)
        .await;
    h.settle().await;
    cluster.tick();
    assert_eq!(h.runner_state("task-1"), RunnerState::Interrupted);
    assert!(
        cluster.pod(&task.workload).is_none(),
        "no replacement without the policy"
    );
    assert_eq!(cluster.created_of("Pod").len(), 1);

    h.must("task-1", OwnerCommand::Resume, "resume-1");
    h.wait_runner_state("task-1", RunnerState::Running).await;
    assert_eq!(cluster.created_of("Pod").len(), 2);
    assert_eq!(cluster.created_of("PersistentVolumeClaim").len(), 1);
}

/// A Pod whose node stops reporting (phase `Unknown`) makes the task
/// Unknown and keeps it there — it may still run behind the partition.
/// Once the node reports the runner failed, the loss is confirmed and the
/// resume policy starts one new Pod on the same claim (R1, R3).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_partitioned_pod_waits_until_its_failure_is_reported() {
    let Some(mut h) = Harness::<KubernetesTarget>::new().await else {
        return;
    };
    h.start_controller();
    h.running("task-1").await;
    let first = h.record("task-1").runner.unwrap().incarnation;
    let cluster = Arc::clone(&h.target.cluster);
    let task = h.resources("task-1");

    assert!(cluster.partition(&task.workload));
    h.wait_runner_state("task-1", RunnerState::Unknown).await;
    h.observed_again(3).await;
    assert_eq!(
        h.runner_state("task-1"),
        RunnerState::Unknown,
        "a Pod in phase Unknown is no confirmed loss"
    );
    assert_eq!(cluster.created_of("Pod").len(), 1);
    assert!(!h.reported("task-1").contains(&Observation::LossConfirmed));

    assert!(cluster.kill_runner(&task.workload));
    h.wait_for("the resumed runner", |h| {
        let record = h.record("task-1");
        record.runner_state == RunnerState::Running
            && record
                .runner
                .as_ref()
                .is_some_and(|runner| runner.incarnation != first)
    })
    .await;
    assert!(h.reported("task-1").contains(&Observation::LossConfirmed));
    assert_eq!(
        backend_contract_support::auto_resumes(&h.events("task-1")),
        vec![(1, 5)]
    );
    assert_eq!(cluster.created_of("Pod").len(), 2);
    assert_eq!(cluster.created_of("PersistentVolumeClaim").len(), 1);
}

/// An Unknown task whose Pod is then deleted is a confirmed loss: without
/// the resume policy it waits Interrupted for the owner (R3, R13).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deleted_pod_confirms_the_loss_of_an_unknown_task() {
    let Some(mut h) = Harness::<KubernetesTarget>::without_auto_resume().await else {
        return;
    };
    h.start_controller();
    h.running("task-1").await;
    let cluster = Arc::clone(&h.target.cluster);
    let task = h.resources("task-1");

    assert!(cluster.partition(&task.workload));
    h.wait_runner_state("task-1", RunnerState::Unknown).await;
    assert!(cluster.evict(&task.workload));
    h.wait_runner_state("task-1", RunnerState::Interrupted)
        .await;
    assert!(h.reported("task-1").contains(&Observation::LossConfirmed));
    h.settle().await;
    assert_eq!(h.runner_state("task-1"), RunnerState::Interrupted);
    assert_eq!(cluster.created_of("Pod").len(), 1, "nothing replaced it");
    assert!(cluster.pvc(&task.storage).is_some());
}

/// AE8 + AE9 specifics on Kubernetes: a severed controller leaves the Pod
/// running; a finished task keeps its PVC until archive, which then
/// removes Pod, PVC and (by garbage collection) every launch Secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn archive_leaves_nothing_of_the_task_behind() {
    let Some(mut h) = Harness::<KubernetesTarget>::new().await else {
        return;
    };
    let index = h.start_controller();
    h.running("task-1").await;
    let cluster = Arc::clone(&h.target.cluster);
    let task = h.resources("task-1");
    h.sever(index);
    h.settle().await;
    assert!(
        cluster.pod(&task.workload).is_some(),
        "the Pod runs on (AE8)"
    );
    h.restore(index);
    h.finish("task-1").await;
    h.settle().await;
    assert!(
        cluster.pvc(&task.storage).is_some(),
        "kept until archive (AE9)"
    );

    h.must("task-1", OwnerCommand::Archive, "archive-1");
    h.wait_runner_state("task-1", RunnerState::Archived).await;
    assert!(cluster.pod_names().is_empty());
    assert!(cluster.pvc(&task.storage).is_none());
    assert!(cluster.secret_names().is_empty());
    assert_eq!(cluster.created_of("Pod").len(), 1, "exactly one Pod ever");
}

/// `narsor-controller` enrolls once with a one-time code, persists the
/// credential `0600`, and loads it on every later start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_controller_command_enrolls_once_and_then_loads_its_credential() {
    use narsor_engine::controller_protocol::CreateEnrollmentRequest;
    use narsor_engine::controller_runtime::load_or_enroll;
    use std::os::unix::fs::PermissionsExt;

    let Some(h) = Harness::<KubernetesTarget>::new().await else {
        return;
    };
    let dir = scratch();
    let file = dir.join("state/controller.credential");
    assert!(
        load_or_enroll(&h.url, &file, None).await.is_err(),
        "no file, no code"
    );

    let code = h
        .service
        .create_enrollment(CreateEnrollmentRequest::default())
        .unwrap()
        .enrollment_code;
    let client = load_or_enroll(&h.url, &file, Some(&code))
        .await
        .expect("enroll");
    client.heartbeat().await.expect("the new identity works");
    let stored = std::fs::read_to_string(&file).unwrap();
    assert!(stored.starts_with("nsk."));
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // A restart with the spent code still around: the file wins.
    let again = load_or_enroll(&h.url, &file, Some(&code))
        .await
        .expect("load");
    again.heartbeat().await.expect("the same identity");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), stored);
    let _ = std::fs::remove_dir_all(dir);
}

// ---------------------------------------------------------------------------
// Deployment manifests
// ---------------------------------------------------------------------------

fn deploy_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("deploy/kubernetes")
}

/// Every YAML document under `deploy/kubernetes/`, as JSON.
fn deploy_documents() -> Vec<Value> {
    yaml_documents_in(&deploy_dir())
}

/// The cluster contract's admission policies the kind test cluster
/// enforces (`tests/kind/policies/`), as JSON.
fn kind_policy_documents() -> Vec<Value> {
    yaml_documents_in(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/kind/policies"))
}

/// Every YAML document of the `.yaml` files directly in `dir`, as JSON.
fn yaml_documents_in(dir: &Path) -> Vec<Value> {
    let mut documents = Vec::new();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "yaml"))
        .collect();
    files.sort();
    assert!(!files.is_empty());
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for document in serde_yaml::Deserializer::from_str(&text) {
            let value: serde_yaml::Value = serde::Deserialize::deserialize(document)
                .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
            if value.is_null() {
                continue;
            }
            documents.push(serde_json::to_value(value).unwrap());
        }
    }
    documents
}

fn of_kind<'a>(documents: &'a [Value], kind: &str) -> Vec<&'a Value> {
    documents.iter().filter(|d| d["kind"] == kind).collect()
}

/// The controller's RBAC stays inside its user's namespace, grants only what
/// the adapter uses, and never exec, attach, port-forward or ephemeral
/// containers; the task service account has no permissions at all.
#[test]
fn controller_rbac_is_namespaced_and_minimal() {
    let documents = deploy_documents();
    let roles = of_kind(&documents, "Role");
    let role = roles
        .iter()
        .find(|r| r["metadata"]["name"] == "narsor-controller")
        .expect("the controller Role");
    assert_eq!(role["metadata"]["namespace"], NAMESPACE);
    let mut granted: BTreeSet<(String, String)> = BTreeSet::new();
    for rule in role["rules"].as_array().unwrap() {
        for resource in rule["resources"].as_array().unwrap() {
            for verb in rule["verbs"].as_array().unwrap() {
                granted.insert((
                    resource.as_str().unwrap().to_string(),
                    verb.as_str().unwrap().to_string(),
                ));
            }
        }
        assert!(rule["resourceNames"].is_null() || rule["resourceNames"].is_array());
    }
    for forbidden in [
        "pods/exec",
        "pods/attach",
        "pods/portforward",
        "pods/ephemeralcontainers",
        "*",
    ] {
        assert!(
            !granted.iter().any(|(r, _)| r == forbidden),
            "{forbidden} granted"
        );
    }
    assert!(!granted.iter().any(|(_, v)| v == "*"
        || v == "deletecollection"
        || v == "escalate"
        || v == "bind"
        || v == "impersonate"));
    let secrets: BTreeSet<&str> = granted
        .iter()
        .filter(|(r, _)| r == "secrets")
        .map(|(_, v)| v.as_str())
        .collect();
    assert_eq!(
        secrets,
        BTreeSet::from(["create", "patch"]),
        "launch Secret creation and the patch of the two store Secrets only: no Secret, \
         the profile Secret included, is read, updated or deleted"
    );
    for rule in role["rules"].as_array().unwrap() {
        if rule["resources"] == serde_json::json!(["secrets"])
            && rule["verbs"] == serde_json::json!(["patch"])
        {
            assert_eq!(
                rule["resourceNames"],
                serde_json::json!(["narsor-task-secrets", "narsor-observer-secrets"]),
                "the patch goes to the two store Secrets by name"
            );
        }
    }
    let used = [
        ("pods", "get"),
        // The Pod watch that wakes the controller (R4).
        ("pods", "list"),
        ("pods", "watch"),
        ("pods", "create"),
        ("pods", "delete"),
        ("persistentvolumeclaims", "get"),
        ("persistentvolumeclaims", "create"),
        ("persistentvolumeclaims", "delete"),
        ("secrets", "create"),
        // One key of the task Secret or of the observer Secret, by name.
        ("secrets", "patch"),
        // The copies of the component files.
        ("configmaps", "list"),
        ("configmaps", "create"),
        ("configmaps", "delete"),
        // The task egress allowlist, by its name only.
        ("configmaps", "get"),
        ("configmaps", "update"),
        ("configmaps", "patch"),
    ];
    assert_eq!(
        granted,
        used.map(|(resource, verb)| (resource.to_string(), verb.to_string()))
            .into(),
        "exactly what the adapter calls"
    );

    // No cluster-wide grant at all.
    for kind in ["ClusterRole", "ClusterRoleBinding"] {
        assert!(of_kind(&documents, kind).is_empty(), "a {kind} is shipped");
    }
    for binding in of_kind(&documents, "RoleBinding") {
        assert_eq!(binding["metadata"]["namespace"], NAMESPACE);
        assert_eq!(
            binding["roleRef"]["kind"], "Role",
            "never a ClusterRole in the namespace"
        );
    }

    // The task service account: no token, bound to nothing.
    let accounts = of_kind(&documents, "ServiceAccount");
    let task = accounts
        .iter()
        .find(|a| a["metadata"]["name"] == "narsor-task")
        .expect("the workload service account");
    assert_eq!(task["automountServiceAccountToken"], false);
    let bound: Vec<&Value> = of_kind(&documents, "RoleBinding")
        .into_iter()
        .filter(|b| {
            b["subjects"]
                .as_array()
                .is_some_and(|s| s.iter().any(|s| s["name"] == "narsor-task"))
        })
        .collect();
    assert!(bound.is_empty(), "the task account has zero RBAC");
}

/// The cluster contract's admission policies reject every Pod shape but
/// the generated one: unpinned images, privilege and host fields, a foreign
/// service account, unapproved volumes and claims. Task storage is pinned to
/// the task StorageClass, and the controller may delete only task objects,
/// judged by the old object. Each policy matches only requests
/// authenticated as the requesting namespace's Narsor controller, so a
/// compromised controller cannot evade it by dropping its labels, and each
/// binding denies within the namespaces labelled for Narsor.
#[test]
fn the_admission_policy_covers_the_pod_contract() {
    let documents = kind_policy_documents();
    let policies = of_kind(&documents, "ValidatingAdmissionPolicy");
    let policy = |name: &str| {
        *policies
            .iter()
            .find(|p| p["metadata"]["name"] == name)
            .unwrap_or_else(|| panic!("the {name} policy"))
    };
    let pod_policy = policy("narsor-task-pods");
    assert_eq!(pod_policy["spec"]["failurePolicy"], "Fail");
    let rules = pod_policy["spec"]["matchConstraints"]["resourceRules"].to_string();
    for needle in ["\"pods\"", "pods/ephemeralcontainers", "CREATE", "UPDATE"] {
        assert!(
            rules.contains(needle),
            "the Pod policy does not match {needle}"
        );
    }
    let expressions: String = ["variables", "validations"]
        .iter()
        .flat_map(|key| pod_policy["spec"][key].as_array().unwrap().iter())
        .map(|v| v["expression"].as_str().unwrap().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    for needle in [
        "serviceAccountName",
        "automountServiceAccountToken",
        "hostNetwork",
        "hostPID",
        "hostIPC",
        "restartPolicy",
        "ephemeralContainers",
        "@sha256:",
        "privileged",
        "allowPrivilegeEscalation",
        "capabilities",
        "hostPort",
        "runAsNonRoot",
        "hostPath",
        "persistentVolumeClaim",
        "-storage",
        "valueFrom",
        "app.kubernetes.io/managed-by",
        "narsor.dev/component",
    ] {
        assert!(expressions.contains(needle), "no rule mentions {needle}");
    }

    let storage = policy("narsor-task-storage")["spec"]["validations"].to_string();
    assert!(storage.contains("storageClassName"), "{storage}");
    let delete_guard = policy("narsor-controller-delete-guard");
    assert!(delete_guard["spec"]["matchConstraints"]["resourceRules"]
        .to_string()
        .contains("DELETE"));
    let delete_rules = delete_guard["spec"]["validations"].to_string();
    for needle in ["oldObject", "workload", "storage"] {
        assert!(
            delete_rules.contains(needle),
            "delete guard misses {needle}"
        );
    }

    let bindings = of_kind(&documents, "ValidatingAdmissionPolicyBinding");
    for name in [
        "narsor-task-pods",
        "narsor-task-storage",
        "narsor-component-files",
        "narsor-launch-secrets",
        "narsor-controller-delete-guard",
    ] {
        let conditions = policy(name)["spec"]["matchConditions"]
            .as_array()
            .unwrap_or_else(|| panic!("{name}: no controller identity match condition"));
        assert!(conditions.iter().any(|condition| {
            condition["expression"].as_str().is_some_and(|expression| {
                expression.contains("request.userInfo.username")
                    && expression.contains("request.namespace")
                    && expression.contains("narsor-controller")
            })
        }));
        let binding = bindings
            .iter()
            .find(|b| b["spec"]["policyName"] == name)
            .unwrap_or_else(|| panic!("a binding of {name}"));
        assert_eq!(
            binding["spec"]["validationActions"],
            serde_json::json!(["Deny"])
        );
        assert_eq!(
            binding["spec"]["matchResources"],
            serde_json::json!({
                "namespaceSelector": {"matchLabels": {"narsor.dev/policy": "enforce"}}
            })
        );
    }
}

/// RBAC cannot limit the controller to its own ConfigMaps, so the admission
/// rules do: both examples let the ConfigMaps that the controller makes
/// through, under the names and the labels the controller gives them: the
/// component files for a create, a delete and a mount, the task egress
/// allowlist for a create, an update and a mount.
#[tokio::test]
async fn the_admission_rules_limit_the_controller_to_the_config_maps_it_makes() {
    use narsor_controller::kubernetes::component_copies::{COMPONENT, NAME_PREFIX};

    let quiet = Quiet::new();
    let task = task_resources(&quiet.backend, "task-1");
    let mut launch = launch_of("task-1", 1, spec());
    launch.start.components = vec![component("agent", "rules")];
    quiet.backend.provision(&task, &launch).await.unwrap();
    let made = quiet.cluster.config_maps().into_values().next().unwrap();
    quiet
        .backend
        .keep_task_egress(
            &allowlist("r1", &["api.example.com"]),
            "http://narsor-server.narsor-user.svc:8081",
        )
        .await
        .unwrap();
    let allowlist_made = quiet.cluster.config_maps()[ALLOWLIST_CONFIG_MAP].clone();

    let kyverno = yaml_documents_in(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("deploy/site-profiles/rancher-kyverno/manifests"),
    );
    let rules = &of_kind(&kyverno, "Policy")[0]["spec"]["rules"];
    let rule = |name: &str| {
        let found = rules.as_array().unwrap().iter().find(|r| r["name"] == name);
        found.unwrap_or_else(|| panic!("the rule {name}"))["validate"].clone()
    };
    let patterns = &rule("controller-creates-only-component-files")["anyPattern"];
    let pattern = &patterns[0];
    assert_eq!(pattern["metadata"]["name"], format!("{NAME_PREFIX}*"));
    assert_eq!(pattern["metadata"]["labels"], made["metadata"]["labels"]);
    assert_eq!(pattern["immutable"], made["immutable"]);
    assert_eq!(patterns[1]["metadata"]["name"], ALLOWLIST_CONFIG_MAP);
    assert_eq!(
        patterns[1]["metadata"]["labels"],
        allowlist_made["metadata"]["labels"]
    );
    assert_eq!(patterns.as_array().unwrap().len(), 2);
    let secret = &rule("controller-creates-only-opaque-secrets")["pattern"];
    assert_eq!(*secret, serde_json::json!({ "type": "Opaque" }));
    let conditions = |name: &str| rule(name)["deny"]["conditions"]["any"].clone();
    let own = serde_json::json!([format!("{NAME_PREFIX}*")]);
    let mounts = conditions("pods-mount-only-component-files");
    let deletes = conditions("controller-deletes-only-component-files");
    for condition in [&mounts[0], &deletes[0]] {
        assert_eq!(condition["operator"], "AnyNotIn");
        assert_eq!(condition["value"], own);
    }
    assert_eq!(mounts[1]["operator"], "AnyNotIn");
    assert_eq!(
        mounts[1]["value"],
        serde_json::json!([format!("{NAME_PREFIX}*"), ALLOWLIST_CONFIG_MAP])
    );
    assert_eq!(deletes[2]["value"], COMPONENT);

    let documents = kind_policy_documents();
    let policies = of_kind(&documents, "ValidatingAdmissionPolicy");
    for (policy, rule) in [
        ("narsor-task-pods", "s.configMap.name.startsWith"),
        ("narsor-component-files", "object.metadata.name.startsWith"),
        (
            "narsor-controller-delete-guard",
            "oldObject.metadata.name.startsWith",
        ),
    ] {
        let found = policies.iter().find(|p| p["metadata"]["name"] == policy);
        let rules = found.unwrap()["spec"]["validations"].to_string();
        assert!(
            rules.contains(&format!("{rule}('{NAME_PREFIX}')")),
            "{policy}"
        );
        let spec = found.unwrap()["spec"].to_string();
        assert_eq!(
            spec.contains(&format!("'{ALLOWLIST_CONFIG_MAP}'")),
            policy != "narsor-controller-delete-guard",
            "{policy}"
        );
    }
}

/// Only the Pod policy takes a parameter: the ConfigMap narsor-task-egress
/// of the Pod's namespace, which the narsor-instance chart renders. A
/// missing one refuses the Pod (fail closed), never admits it.
#[test]
fn only_the_pod_policy_reads_the_task_egress_config_map() {
    let documents = kind_policy_documents();
    assert!(!documents.is_empty());
    for document in &documents {
        let name = document["metadata"]["name"].as_str().unwrap();
        let pods = name == "narsor-task-pods";
        let spec = &document["spec"];
        match document["kind"].as_str().unwrap() {
            "ValidatingAdmissionPolicy" if pods => assert_eq!(
                spec["paramKind"],
                serde_json::json!({ "apiVersion": "v1", "kind": "ConfigMap" })
            ),
            "ValidatingAdmissionPolicyBinding" if pods => assert_eq!(
                spec["paramRef"],
                serde_json::json!({
                    "name": "narsor-task-egress",
                    "parameterNotFoundAction": "Deny",
                })
            ),
            _ => {
                assert!(spec["paramKind"].is_null(), "{name} declares paramKind");
                assert!(spec["paramRef"].is_null(), "{name} declares paramRef");
            }
        }
    }
}

/// The controller Deployment runs the controller as a non-root, single
/// replica, with its credential on its own small volume, and its
/// configuration is one the controller accepts.
#[test]
fn the_controller_deployment_is_locked_down() {
    let documents = deploy_documents();
    let deployment = of_kind(&documents, "Deployment")
        .into_iter()
        .find(|d| d["metadata"]["name"] == "narsor-controller")
        .expect("the controller Deployment");
    let spec = &deployment["spec"];
    assert_eq!(spec["replicas"], 1);
    assert_eq!(spec["strategy"]["type"], "Recreate");
    let pod = &spec["template"]["spec"];
    assert_eq!(pod["serviceAccountName"], "narsor-controller");
    assert_eq!(pod["securityContext"]["runAsNonRoot"], true);
    let container = &pod["containers"][0];
    assert_eq!(container["command"][0], "/opt/narsor/bin/narsor-controller");
    assert_eq!(container["command"][1], "kubernetes");
    assert!(container.get("args").is_none());
    assert_eq!(
        container["securityContext"]["allowPrivilegeEscalation"],
        false
    );
    assert_eq!(container["securityContext"]["readOnlyRootFilesystem"], true);
    assert!(container["image"].as_str().unwrap().contains("@sha256:"));

    let config_map = of_kind(&documents, "ConfigMap")
        .into_iter()
        .find(|c| c["metadata"]["name"] == "narsor-controller-config")
        .expect("the controller configuration");
    let config: KubernetesBackendConfig =
        serde_yaml::from_str(config_map["data"]["backend.yaml"].as_str().unwrap()).unwrap();
    assert!(config.problems().is_empty(), "{:?}", config.problems());
}

// ---------------------------------------------------------------------------
// Optional live-cluster smoke test
// ---------------------------------------------------------------------------

/// Against a disposable namespace of a real cluster: reachability and the
/// storage-class check only, nothing is created.
///
/// `NARSOR_K8S_SMOKE_API_SERVER`, `NARSOR_K8S_SMOKE_NAMESPACE`,
/// `NARSOR_K8S_SMOKE_TOKEN_FILE`, `NARSOR_K8S_SMOKE_CA_FILE` and
/// `NARSOR_K8S_SMOKE_STORAGE_CLASS` select it.
#[tokio::test]
#[ignore = "needs a live cluster (NARSOR_K8S_SMOKE_*)"]
async fn live_cluster_smoke() {
    use narsor_controller::kubernetes::client::{ClusterAccess, TokenSource};
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let mut access = ClusterAccess::explicit(
        var("NARSOR_K8S_SMOKE_API_SERVER"),
        var("NARSOR_K8S_SMOKE_NAMESPACE"),
    );
    access.token = TokenSource::File(var("NARSOR_K8S_SMOKE_TOKEN_FILE").into());
    access.ca_pem = Some(std::fs::read(var("NARSOR_K8S_SMOKE_CA_FILE")).unwrap());
    let backend = KubernetesBackend::new(
        &access,
        KubernetesBackendConfig::new(var("NARSOR_K8S_SMOKE_STORAGE_CLASS")),
    )
    .unwrap();
    let task = task_resources(&backend, "narsor-smoke");
    let observed = backend.observe(&task).await.expect("observe");
    assert!(observed.workload.is_none());
}

// ---------------------------------------------------------------------------
// The environment the Kubernetes controller assembles (U7) and old specs (R25)
// ---------------------------------------------------------------------------

/// The configuration of a controller that knows its runtime bundle.
fn assembling_config() -> KubernetesBackendConfig {
    KubernetesBackendConfig {
        runtime_bundle: Some(format!("registry.test/runtime@sha256:{}", "b".repeat(64))),
        ..config()
    }
}

/// What the server answers for the default profile, with the registry image
/// `image` published for the Pod user.
fn active_runtime(image: &str) -> ActiveRuntime {
    let config = config();
    serde_json::from_value(serde_json::json!({
        "profile": "version: 1\nsecrets:\n  - { name: github-token, env: GH_TOKEN, tool: gh }\n",
        "image": {
            "generation": 1,
            "published_at": "2026-12-23T10:00:00Z",
            "record": {
                "version": 1,
                "image": {"kind": "registry", "reference": image},
                "user": format!("{}:{}", config.run_as_user, config.run_as_group),
                "base": {"reference": "debian:trixie-slim"},
                "definition_hash": "e".repeat(64),
            },
        },
    }))
    .unwrap()
}

fn controller_spec() -> TaskLaunchSpec {
    TaskLaunchSpec::for_controller(
        "wf",
        1,
        serde_json::json!({}),
        TaskWorkspace::none(),
        narsor_engine::domain::EnvironmentRequest {
            default_harness: Some("claude-code".to_string()),
            ..Default::default()
        },
    )
}

fn config_of(extra: &str) -> KubernetesBackendConfig {
    serde_yaml::from_str(&format!("storage_class: {DELETE_CLASS}\n{extra}")).unwrap()
}

/// Requests and limits of every container and init container of `pod`.
fn container_resources(pod: &Value) -> Vec<(String, Value)> {
    let spec = &pod["spec"];
    ["initContainers", "containers"]
        .iter()
        .flat_map(|kind| spec[kind].as_array().cloned().unwrap_or_default())
        .map(|container| {
            (
                container["name"].as_str().unwrap().to_string(),
                container["resources"].clone(),
            )
        })
        .collect()
}

fn assert_all_resources(pod: &Value, requests: (&str, &str), limits: (&str, &str)) {
    let all = container_resources(pod);
    assert!(all.len() >= 2, "{all:?}");
    for (name, resources) in all {
        let got = |side: &str| {
            (
                resources[side]["cpu"].as_str().unwrap().to_string(),
                resources[side]["memory"].as_str().unwrap().to_string(),
            )
        };
        assert_eq!(
            got("requests"),
            (requests.0.into(), requests.1.into()),
            "{name}"
        );
        assert_eq!(got("limits"), (limits.0.into(), limits.1.into()), "{name}");
    }
}

#[test]
fn the_reader_pod_takes_reader_resources_or_its_fixed_size() {
    // (configuration, requests, limits)
    let cases = [
        (
            "reader_resources: { cpu_millicores: 100, memory_mib: 128 }\n",
            ("100m", "128Mi"),
            ("100m", "128Mi"),
        ),
        ("", ("250m", "512Mi"), ("250m", "512Mi")),
    ];
    for (extra, requests, limits) in cases {
        let config = config_of(extra);
        let (_, task, launch) = generated_pod_with(&config, spec());
        let plan = manifest::plan(&launch, &config).expect("a valid launch");
        let reader = manifest::reader_pod(&config, NAMESPACE, &task, &launch, &plan);
        assert_all_resources(&reader, requests, limits);
    }
}

#[test]
fn a_task_pod_requests_the_default_request_capped_at_its_limit() {
    let config = KubernetesBackendConfig {
        runtime_bundle: Some(format!("registry.test/runtime@sha256:{}", "b".repeat(64))),
        ..config_of(
            "default_task_resources:\n  limits: { cpu_millicores: 1000, memory_mib: 2048 }\n  requests: { cpu_millicores: 250, memory_mib: 1024 }\nmax_task_resources: { cpu_millicores: 2000, memory_mib: 4096 }\n",
        )
    };
    // (what the task asks for, requests, limits)
    let cases = [
        (None, ("250m", "1024Mi"), ("1000m", "2048Mi")),
        (
            Some(ResourceProfile::new(200, 3000)),
            ("200m", "1024Mi"),
            ("200m", "3000Mi"),
        ),
    ];
    for (asked, requests, limits) in cases {
        let mut spec = controller_spec();
        spec.resources = asked;
        let environment = narsor_controller_runtime::environment::assemble(
            &spec,
            &manifest::environment_config(&config),
            &manifest::image_capability(&config),
            &active_runtime(&format!("registry.test/base@sha256:{}", "a".repeat(64))),
        )
        .expect("assembled from the answer");
        let (pod, _, _) = generated_pod_with(&config, spec.with_environment(environment));
        assert_all_resources(&pod, requests, limits);
    }
}

#[test]
fn a_profile_secret_mounts_only_its_key_of_the_task_secret_as_an_optional_item() {
    let config = assembling_config();
    let spec = controller_spec();
    let environment = narsor_controller_runtime::environment::assemble(
        &spec,
        &manifest::environment_config(&config),
        &manifest::image_capability(&config),
        &active_runtime(&format!("registry.test/base@sha256:{}", "a".repeat(64))),
    )
    .expect("assembled from the answer");
    let pinned = spec.clone().with_environment(environment.clone());

    let (pod, _, launch) = generated_pod_with(&config, pinned);

    let sources = pod["spec"]["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|volume| volume["name"] == "tool-secrets")
        .expect("the secrets volume")["projected"]["sources"]
        .clone();
    assert_eq!(
        sources,
        serde_json::json!([{ "secret": {
            "name": config.task_secret,
            "items": [{ "key": "github-token", "path": "github-token" }],
            "optional": true,
        }}])
    );
    let args: Vec<&str> = pod["spec"]["containers"][0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    let after = |flag: &str| args[args.iter().position(|arg| *arg == flag).unwrap() + 1];
    assert_eq!(after("--launch-digest"), spec.digest);
    assert_eq!(after("--environment-digest"), environment.identity);
    assert_eq!(
        launch.environment_digest().unwrap(),
        Some(environment.identity)
    );
    let resources = &pod["spec"]["containers"][0]["resources"]["limits"];
    assert_eq!(
        (&resources["cpu"], &resources["memory"]),
        (&"1000m".into(), &"2048Mi".into())
    );
}

#[test]
fn a_task_pod_pulls_the_published_tagged_base_image_and_refuses_a_foreign_digest() {
    let tagged = |digest_of_reference: char| {
        let mut base = image(
            "registry.test/acme/narsor-runner-image",
            'a',
            ImageSource::PublishedTaskImage,
        );
        base.reference = format!(
            "registry.test/acme/narsor-runner-image:runner-abc@sha256:{}",
            digest_of_reference.to_string().repeat(64)
        );
        let mut environment = ResolvedEnvironment::harness_only("claude-code");
        environment.base_image = Some(base);
        environment.runtime_bundle = Some(image(
            "registry.test/narsor/runtime",
            'b',
            ImageSource::RuntimeBundle,
        ));
        spec_with(environment.sealed(), ResourceProfile::new(1500, 3072))
    };
    let plan = manifest::plan(&launch_of("task-a", 1, tagged('a')), &config()).unwrap();
    assert_eq!(
        plan.base_image,
        format!(
            "registry.test/acme/narsor-runner-image:runner-abc@sha256:{}",
            "a".repeat(64)
        )
    );
    // A reference of another digest falls back to the pinned form.
    let plan = manifest::plan(&launch_of("task-a", 1, tagged('c')), &config()).unwrap();
    assert_eq!(
        plan.base_image,
        format!(
            "registry.test/acme/narsor-runner-image@sha256:{}",
            "a".repeat(64)
        )
    );
}

#[test]
fn an_image_without_a_digest_is_an_environment_problem_naming_it() {
    let problem = narsor_controller_runtime::environment::assemble(
        &controller_spec(),
        &manifest::environment_config(&assembling_config()),
        &manifest::image_capability(&assembling_config()),
        &active_runtime("debian:trixie-slim"),
    )
    .expect_err("a tag is not pinned");

    assert!(
        problem.to_string().contains("debian:trixie-slim"),
        "{problem}"
    );
}

#[test]
fn an_old_spec_starts_with_one_digest_and_its_stored_secret_references() {
    let stored: TaskLaunchSpec = serde_json::from_str(include_str!(
        "../fixtures/persisted/launch_spec_kubernetes_two_secrets_before_backend_removal.json"
    ))
    .expect("the stored spec loads");
    assert!(!stored.is_controller_environment());

    let (pod, _, launch) = generated_pod(stored.clone());

    let args: Vec<&str> = pod["spec"]["containers"][0]["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    assert!(!args.contains(&"--environment-digest"), "{args:?}");
    let at = args
        .iter()
        .position(|arg| *arg == "--launch-digest")
        .unwrap();
    assert_eq!(args[at + 1], stored.digest);
    assert_eq!(launch.environment_digest().unwrap(), None);
    let secrets: BTreeSet<String> = pod["spec"]["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|volume| volume["name"] == "tool-secrets")
        .expect("the secrets volume")["projected"]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| source["secret"]["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        secrets,
        BTreeSet::from(["narsor-anthropic".to_string(), "narsor-github".to_string()])
    );
}
