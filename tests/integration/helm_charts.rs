//! The Helm charts under `deploy/helm`, rendered with `helm template` and
//! checked object by object. The chart tests need `helm` on `PATH` and are
//! ignored by default; CI runs them with `--ignored`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{json, Value};

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn chart_dir(chart: &str) -> PathBuf {
    root().join("deploy/helm").join(chart)
}

/// The documents `helm template` renders for `chart` in `release_namespace`
/// with `sets` (as strings), or helm's stderr when it refuses. The instance
/// chart also gets `tests/fixtures/helm/instance-values.yaml`.
fn helm_template(
    chart: &str,
    release_namespace: &str,
    sets: &[(&str, &str)],
) -> Result<Vec<Value>, String> {
    let mut command = Command::new("helm");
    command
        .current_dir(root())
        .args(["template", "t"])
        .arg(format!("deploy/helm/{chart}"))
        .args(["-n", release_namespace]);
    if chart == "narsor-instance" {
        command.args(["-f", "tests/fixtures/helm/instance-values.yaml"]);
    }
    for (key, value) in sets {
        command.arg("--set-string").arg(format!("{key}={value}"));
    }
    run_helm(command)
}

/// Like [`helm_template`], with `--set` (typed values, `null` included).
fn helm_template_typed(
    chart: &str,
    release_namespace: &str,
    sets: &[(&str, &str)],
) -> Result<Vec<Value>, String> {
    let mut command = Command::new("helm");
    command
        .current_dir(root())
        .args(["template", "t"])
        .arg(format!("deploy/helm/{chart}"))
        .args(["-n", release_namespace]);
    if chart == "narsor-instance" {
        command.args(["-f", "tests/fixtures/helm/instance-values.yaml"]);
    }
    for (key, value) in sets {
        command.arg("--set").arg(format!("{key}={value}"));
    }
    run_helm(command)
}

fn run_helm(mut command: Command) -> Result<Vec<Value>, String> {
    let output = command.output().expect("helm runs (is it on PATH?)");
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    let text = String::from_utf8(output.stdout).unwrap();
    Ok(serde_yaml::Deserializer::from_str(&text)
        .map(|document| {
            let value: serde_yaml::Value = serde::Deserialize::deserialize(document).unwrap();
            serde_json::to_value(value).unwrap()
        })
        .filter(|document| !document.is_null())
        .collect())
}

fn of_kind<'a>(documents: &'a [Value], kind: &str) -> Vec<&'a Value> {
    documents.iter().filter(|d| d["kind"] == kind).collect()
}

fn named<'a>(documents: &'a [Value], kind: &str, name: &str) -> Option<&'a Value> {
    documents
        .iter()
        .find(|d| d["kind"] == kind && d["metadata"]["name"] == name)
}

fn platform(sets: &[(&str, &str)]) -> Vec<Value> {
    helm_template("narsor-platform", "narsor-system", sets).expect("the chart renders")
}

#[test]
#[ignore = "needs helm on PATH; CI runs it"]
fn the_platform_chart_binds_every_namespace_with_one_binding_per_policy() {
    let documents = platform(&[("storageClass.provisioner", "rancher.io/local-path")]);

    let kinds: BTreeSet<&str> = documents
        .iter()
        .map(|d| d["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        BTreeSet::from([
            "ClusterRole",
            "ClusterRoleBinding",
            "StorageClass",
            "ValidatingAdmissionPolicy",
            "ValidatingAdmissionPolicyBinding",
        ])
    );
    assert!(documents
        .iter()
        .all(|d| d["metadata"]["namespace"].is_null()));

    let bindings = of_kind(&documents, "ValidatingAdmissionPolicyBinding");
    assert_eq!(bindings.len(), 3);
    for policy in [
        "narsor-task-pods",
        "narsor-task-storage",
        "narsor-controller-delete-guard",
    ] {
        let binding = named(&documents, "ValidatingAdmissionPolicyBinding", policy)
            .unwrap_or_else(|| panic!("the binding {policy}"));
        assert_eq!(binding["spec"]["policyName"], policy);
        assert_eq!(binding["spec"]["validationActions"], json!(["Deny"]));
        if policy == "narsor-controller-delete-guard" {
            assert!(binding["spec"]["paramRef"].is_null());
            assert!(binding["spec"]["matchResources"].is_null());
        } else {
            assert_eq!(
                binding["spec"]["paramRef"],
                json!({"name": "narsor-admission", "parameterNotFoundAction": "Deny"})
            );
            assert_eq!(
                binding["spec"]["matchResources"],
                json!({"namespaceSelector": {"matchLabels": {"narsor.dev/admission": "enforce"}}})
            );
        }
    }

    let classes = of_kind(&documents, "StorageClass");
    assert_eq!(classes.len(), 1);
    assert_eq!(classes[0]["metadata"]["name"], "narsor-delete");
    assert_eq!(classes[0]["reclaimPolicy"], "Delete");
    assert_eq!(classes[0]["provisioner"], "rancher.io/local-path");

    let role = named(
        &documents,
        "ClusterRole",
        "narsor-controller-storageclasses",
    )
    .unwrap();
    assert_eq!(
        role["rules"],
        json!([{"apiGroups": ["storage.k8s.io"], "resources": ["storageclasses"],
                "resourceNames": ["narsor-delete"], "verbs": ["get"]}])
    );
    let binding = named(
        &documents,
        "ClusterRoleBinding",
        "narsor-controller-storageclasses",
    )
    .unwrap();
    assert_eq!(
        binding["roleRef"]["name"],
        "narsor-controller-storageclasses"
    );
    assert_eq!(
        binding["subjects"],
        json!([{"kind": "Group", "name": "system:serviceaccounts", "apiGroup": "rbac.authorization.k8s.io"}])
    );
}

#[test]
#[ignore = "needs helm on PATH; CI runs it"]
fn the_platform_storage_class_follows_its_values() {
    let without = helm_template_typed(
        "narsor-platform",
        "narsor-system",
        &[
            ("storageClass.create", "false"),
            ("storageClass.name", "existing-delete"),
        ],
    )
    .expect("the chart renders");
    assert!(of_kind(&without, "StorageClass").is_empty());
    // The controllers may read only the task storage class, also when it
    // is one the cluster already had.
    assert_eq!(
        named(&without, "ClusterRole", "narsor-controller-storageclasses").unwrap()["rules"][0]
            ["resourceNames"],
        json!(["existing-delete"])
    );
    assert_eq!(
        of_kind(&without, "ValidatingAdmissionPolicyBinding").len(),
        3
    );

    let error = helm_template_typed(
        "narsor-platform",
        "narsor-system",
        &[("storageClass.create", "true")],
    )
    .expect_err("no provisioner");
    assert!(error.contains("storageClass.provisioner"), "{error}");
}

#[test]
#[ignore = "needs helm on PATH; CI runs it"]
fn both_charts_pass_helm_lint() {
    for args in [
        vec![
            "lint",
            "deploy/helm/narsor-platform",
            "--set",
            "storageClass.provisioner=x",
        ],
        vec![
            "lint",
            "deploy/helm/narsor-instance",
            "-f",
            "tests/fixtures/helm/instance-values.yaml",
        ],
        vec![
            "lint",
            "deploy/helm/narsor-gateway",
            "--set",
            GATEWAY_IMAGE_SET,
            "--set",
            "oidc.issuer=https://issuer.example",
            "--set",
            "oidc.audience=narsor",
        ],
    ] {
        let output = Command::new("helm")
            .current_dir(root())
            .args(&args)
            .output()
            .expect("helm runs");
        assert!(
            output.status.success(),
            "{args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert!(chart_dir("narsor-platform").join("Chart.yaml").exists());
}

// ---- narsor-instance -------------------------------------------------

const NS: &str = "narsor-u-alice";

fn instance(sets: &[(&str, &str)]) -> Vec<Value> {
    helm_template("narsor-instance", "narsor-system", sets).expect("the chart renders")
}

fn instance_typed(sets: &[(&str, &str)]) -> Vec<Value> {
    helm_template_typed("narsor-instance", "narsor-system", sets).expect("the chart renders")
}

fn container<'a>(deployment: &'a Value, name: &str) -> &'a Value {
    deployment["spec"]["template"]["spec"]["containers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("the container {name}"))
}

fn env<'a>(container: &'a Value, name: &str) -> &'a Value {
    container["env"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == name)
        .unwrap_or_else(|| panic!("the variable {name}"))
}

fn all_containers(documents: &[Value]) -> Vec<&Value> {
    of_kind(documents, "Deployment")
        .into_iter()
        .flat_map(|d| {
            let spec = &d["spec"]["template"]["spec"];
            ["initContainers", "containers"]
                .into_iter()
                .filter_map(move |key| spec[key].as_array())
                .flatten()
        })
        .collect()
}

#[test]
#[ignore = "needs helm on PATH; CI runs it"]
fn the_instance_chart_renders_one_locked_down_instance() {
    let documents = instance(&[]);

    // One namespace, and everything else inside it.
    for document in &documents {
        if document["kind"] == "Namespace" {
            continue;
        }
        assert_eq!(
            document["metadata"]["namespace"], NS,
            "{} {}",
            document["kind"], document["metadata"]["name"]
        );
    }
    let namespaces = of_kind(&documents, "Namespace");
    assert_eq!(namespaces.len(), 1);
    let namespace = namespaces[0];
    assert_eq!(namespace["metadata"]["name"], NS);
    let labels = &namespace["metadata"]["labels"];
    assert_eq!(labels["pod-security.kubernetes.io/enforce"], "restricted");
    assert_eq!(labels["narsor.dev/admission"], "enforce");
    assert_eq!(
        namespace["metadata"]["annotations"]["helm.sh/resource-policy"],
        "keep"
    );

    let service = named(&documents, "Service", "narsor-server").unwrap();
    let ports: BTreeSet<(String, u64)> = service["spec"]["ports"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["name"].as_str().unwrap().to_string(),
                p["port"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        ports,
        BTreeSet::from([("internal".to_string(), 8081), ("public".to_string(), 8080)])
    );

    // Plans C and F scale these Deployments; a rendered count would make
    // every upgrade wake a sleeping instance.
    for name in ["narsor-server", "narsor-controller"] {
        let deployment = named(&documents, "Deployment", name).unwrap();
        assert!(
            deployment["spec"]["replicas"].is_null(),
            "{name} renders replicas"
        );
    }

    let controller = container(
        named(&documents, "Deployment", "narsor-controller").unwrap(),
        "controller",
    );
    assert_eq!(
        env(controller, "NARSOR_CONTROL_PLANE")["value"],
        "http://narsor-server.narsor-u-alice.svc:8081"
    );
    assert_eq!(
        env(controller, "NARSOR_ENROLLMENT_CODE")["valueFrom"]["secretKeyRef"],
        json!({"name": "narsor-bootstrap-enrollment", "key": "code", "optional": true})
    );

    let server_config = named(&documents, "ConfigMap", "narsor-server-config").unwrap();
    let config: serde_yaml::Value =
        serde_yaml::from_str(server_config["data"]["config.yaml"].as_str().unwrap()).unwrap();
    let config = serde_json::to_value(config).unwrap();
    assert_eq!(config["server"]["internal"]["bind"], "0.0.0.0:8081");
    assert_eq!(config["server"]["observer"]["insecure_same_user"], true);
    assert!(config["server"]["observer"]["server_url"].is_null());

    let server = named(&documents, "Deployment", "narsor-server").unwrap();
    let probe = &container(server, "server")["readinessProbe"]["httpGet"];
    assert_eq!(probe["path"], "/internal/v1/ready");
    assert_eq!(probe["port"], "internal");

    for container in all_containers(&documents) {
        let name = container["name"].as_str().unwrap();
        assert_ne!(name, "proxy");
        assert!(
            container["image"].as_str().unwrap().contains("@sha256:"),
            "{name}"
        );
        let security = &container["securityContext"];
        assert_eq!(security["allowPrivilegeEscalation"], false, "{name}");
        assert_eq!(security["capabilities"]["drop"], json!(["ALL"]), "{name}");
    }

    let owner = named(&documents, "RoleBinding", "narsor-owner").unwrap();
    assert_eq!(
        owner["roleRef"],
        json!({"apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": "admin"})
    );
    assert_eq!(
        owner["subjects"],
        json!([{"kind": "User", "name": "alice@example.com", "apiGroup": "rbac.authorization.k8s.io"}])
    );

    // The controller may only create Secrets: it never reads or updates
    // one, the harness profile Secret included (the user edits that one).
    let controller = named(&documents, "Role", "narsor-controller").unwrap();
    let secret_rules: Vec<&Value> = controller["rules"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|rule| {
            rule["resources"]
                .as_array()
                .unwrap()
                .contains(&json!("secrets"))
        })
        .collect();
    assert_eq!(
        secret_rules,
        [&json!({"apiGroups": [""], "resources": ["secrets"], "verbs": ["create"]})]
    );

    let gateway = named(&documents, "Role", "narsor-gateway").unwrap();
    let deployments = json!(["narsor-server", "narsor-controller"]);
    assert_eq!(
        gateway["rules"],
        json!([
            {"apiGroups": ["apps"], "resources": ["deployments/scale"],
             "resourceNames": deployments, "verbs": ["get", "patch", "update"]},
            {"apiGroups": ["apps"], "resources": ["deployments"],
             "resourceNames": deployments, "verbs": ["get"]},
            {"apiGroups": [""], "resources": ["configmaps"],
             "resourceNames": ["narsor-gateway-state"], "verbs": ["get", "patch", "update"]},
            {"apiGroups": [""], "resources": ["secrets"],
             "resourceNames": ["narsor-gateway-secret"], "verbs": ["get"]},
        ])
    );
    let gateway_binding = named(&documents, "RoleBinding", "narsor-gateway").unwrap();
    assert_eq!(
        gateway_binding["subjects"],
        json!([{"kind": "ServiceAccount", "name": "narsor-gateway", "namespace": "narsor-system"}])
    );

    for binding in of_kind(&documents, "RoleBinding") {
        if binding["metadata"]["name"] != "narsor-owner" {
            assert_eq!(binding["roleRef"]["kind"], "Role");
        }
        assert!(
            !binding["subjects"].to_string().contains("narsor-task"),
            "the task account has zero RBAC"
        );
    }
    let task = named(&documents, "ServiceAccount", "narsor-task").unwrap();
    assert_eq!(task["automountServiceAccountToken"], false);

    // `helm uninstall` keeps the data volumes, as it keeps the namespace.
    for name in ["narsor-server-data", "narsor-controller-state"] {
        let claim = named(&documents, "PersistentVolumeClaim", name).unwrap();
        assert_eq!(
            claim["metadata"]["annotations"]["helm.sh/resource-policy"], "keep",
            "{name}"
        );
    }
}

/// The seeded catalogue, written to a directory by the chart's own copy
/// script.
fn seeded_catalog(documents: &[Value]) -> (TempDir, PathBuf) {
    let catalog = named(documents, "ConfigMap", "narsor-catalog").expect("the seed catalogue");
    let dir = TempDir::new("seeded");
    let seed = dir.0.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    for (key, value) in catalog["data"].as_object().unwrap() {
        std::fs::write(seed.join(key), value.as_str().unwrap()).unwrap();
    }
    run_catalog_init(&dir.0);
    let root = dir.0.join("root/catalog");
    (dir, root)
}

#[test]
#[ignore = "needs helm on PATH; CI runs it"]
fn the_seeded_admission_parameters_agree_with_the_controller_configuration() {
    use narsor_controller::kubernetes::manifest::KubernetesBackendConfig;
    use narsor_engine::environment::EnvironmentCatalog;

    let documents = instance(&[]);
    let params = named(&documents, "ConfigMap", "narsor-admission").unwrap();
    let config_map = named(&documents, "ConfigMap", "narsor-controller-config").unwrap();
    let config: KubernetesBackendConfig =
        serde_yaml::from_str(config_map["data"]["backend.yaml"].as_str().unwrap()).unwrap();
    assert!(config.problems().is_empty(), "{:?}", config.problems());
    assert_eq!(config.namespace.as_deref(), Some(NS));
    assert_eq!(
        params["data"]["workloadServiceAccount"],
        config.workload_service_account.as_str()
    );
    assert_eq!(config.workload_service_account, "narsor-task");
    assert_eq!(
        params["data"]["storageClass"],
        config.storage_class.as_str()
    );
    let list = |key: &str| -> Vec<String> {
        params["data"][key]
            .as_str()
            .unwrap()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    assert_eq!(list("allowedRegistries"), config.allowed_registries);
    assert_eq!(list("allowedSecrets"), config.allowed_secrets);
    // The images of the instance pass admission without any value set.
    assert_eq!(config.allowed_registries, ["registry.example/narsor/"]);

    // An empty extra registry never becomes an allow-everything prefix.
    let with_empty = helm_template_typed(
        "narsor-instance",
        "narsor-system",
        &[("backend.allowedRegistries", "{,ghcr.io/acme/}")],
    )
    .expect("the chart renders");
    let params = named(&with_empty, "ConfigMap", "narsor-admission").unwrap();
    assert_eq!(
        params["data"]["allowedRegistries"],
        "registry.example/narsor/,ghcr.io/acme/"
    );

    // The seeded catalogue is one the server can use.
    let (_dir, root) = seeded_catalog(&documents);
    let catalog = EnvironmentCatalog::new(&root);
    let backend = catalog.backend("k8s").unwrap().expect("the backend k8s");
    assert!(backend.problems().is_empty(), "{:?}", backend.problems());
    let profile = catalog
        .profile("default")
        .unwrap()
        .expect("the default profile");
    assert!(profile.problems().is_empty(), "{:?}", profile.problems());
    let runtime = catalog
        .runtime()
        .unwrap()
        .expect("the runtime catalogue")
        .catalog;
    assert!(runtime.problems().is_empty(), "{:?}", runtime.problems());
    let runtime_text = std::fs::read_to_string(root.join("runtime/runtime.yaml")).unwrap();
    assert!(runtime_text.contains("registry.example/narsor/runtime@sha256:"));
    assert!(runtime_text.contains("registry.example/narsor/task-base@sha256:"));
}

#[test]
#[ignore = "needs helm on PATH; CI runs it"]
fn user_owned_objects_are_seeded_once_and_kept() {
    let user_owned = [
        "narsor-catalog",
        "narsor-admission",
        "narsor-controller-config",
    ];
    for (seed, rendered) in [("true", true), ("false", false)] {
        let documents = instance_typed(&[("seed", seed)]);
        for name in user_owned {
            let config_map = named(&documents, "ConfigMap", name);
            assert_eq!(config_map.is_some(), rendered, "seed={seed}: {name}");
            if let Some(config_map) = config_map {
                assert_eq!(
                    config_map["metadata"]["annotations"]["helm.sh/resource-policy"], "keep",
                    "{name}"
                );
            }
        }
        assert!(named(&documents, "ConfigMap", "narsor-server-config").is_some());
        // The gateway cannot create its state, so it never depends on seed.
        let state = named(&documents, "ConfigMap", "narsor-gateway-state")
            .unwrap_or_else(|| panic!("seed={seed}: narsor-gateway-state"));
        assert_eq!(
            state["metadata"]["annotations"]["helm.sh/resource-policy"],
            "keep"
        );
        assert!(named(&documents, "Deployment", "narsor-server").is_some());
        assert!(named(&documents, "Deployment", "narsor-controller").is_some());
    }
}

#[test]
#[ignore = "needs helm on PATH; CI runs it"]
fn optional_objects_follow_their_switches() {
    for (switch, kind, name) in [
        ("quota.enabled", "ResourceQuota", "narsor-quota"),
        ("limitRange.enabled", "LimitRange", "narsor-limits"),
        (
            "networkPolicies.enabled",
            "NetworkPolicy",
            "narsor-task-egress",
        ),
    ] {
        assert!(
            named(&instance(&[]), kind, name).is_some(),
            "{kind} by default"
        );
        let documents = instance_typed(&[(switch, "false")]);
        assert!(of_kind(&documents, kind).is_empty(), "{switch}=false");
    }
    let documents = instance_typed(&[("owner.kubeSubjects", "null")]);
    assert!(named(&documents, "RoleBinding", "narsor-owner").is_none());

    let gateway_peer = json!({
        "namespaceSelector": {"matchLabels": {"kubernetes.io/metadata.name": "narsor-system"}},
        "podSelector": {"matchLabels": {"app.kubernetes.io/name": "narsor-gateway"}},
    });
    let from = |documents: &[Value], policy: &str| -> Value {
        named(documents, "NetworkPolicy", policy).unwrap()["spec"]["ingress"][0]["from"].clone()
    };
    let defaults = instance(&[]);
    assert_eq!(
        from(&defaults, "narsor-server-public"),
        json!([gateway_peer])
    );
    assert_eq!(
        from(&defaults, "narsor-server-internal"),
        json!([{"podSelector": {}}, gateway_peer])
    );
    let egress = named(&defaults, "NetworkPolicy", "narsor-task-egress")
        .unwrap()
        .to_string();
    assert!(egress.contains("10.0.0.0/8"), "{egress}");
    // The fixed ranges stay blocked whatever blockedCidrs says.
    let except = |documents: &[Value]| -> Value {
        named(documents, "NetworkPolicy", "narsor-task-egress").unwrap()["spec"]["egress"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|rule| {
                let block = &rule["to"][0]["ipBlock"];
                (block["cidr"] == "0.0.0.0/0").then(|| block["except"].clone())
            })
            .expect("the internet rule")
    };
    let open = instance_typed(&[("networkPolicies.taskEgress.blockedCidrs", "null")]);
    assert_eq!(
        except(&open),
        json!(["169.254.0.0/16", "127.0.0.0/8", "0.0.0.0/8", "224.0.0.0/4"])
    );
    let defaults_except = except(&defaults).to_string();
    for cidr in ["169.254.0.0/16", "10.0.0.0/8", "100.64.0.0/10"] {
        assert!(defaults_except.contains(cidr), "{cidr}: {defaults_except}");
    }

    let replaced = instance(&[(
        "networkPolicies.publicFrom[0].namespaceSelector.matchLabels.x",
        "y",
    )]);
    assert_eq!(
        from(&replaced, "narsor-server-public"),
        json!([{"namespaceSelector": {"matchLabels": {"x": "y"}}}])
    );
    assert_eq!(
        from(&replaced, "narsor-server-internal"),
        json!([{"podSelector": {}}, gateway_peer])
    );
}

#[test]
#[ignore = "needs helm on PATH; CI runs it"]
fn the_instance_chart_refuses_what_it_cannot_install() {
    let long = "a".repeat(55);
    let bare_runtime = format!("busybox@sha256:{}", "a".repeat(64));
    // (typed --set, release namespace, the value the error names)
    for (sets, release_namespace, named_value) in [
        (
            vec![("images.server", "registry.example/narsor/server:1.0")],
            "narsor-system",
            "images.server",
        ),
        // Without a registry, the prefix would be empty and allow every
        // image.
        (
            vec![("images.runtime", &bare_runtime)],
            "narsor-system",
            "images.runtime",
        ),
        (vec![("user", "Alice")], "narsor-system", "user"),
        (vec![("user", long.as_str())], "narsor-system", "user"),
        (vec![("oidc.issuer", "")], "narsor-system", "oidc.issuer"),
        (
            vec![("server.trustedProxies", "null")],
            "narsor-system",
            "server.trustedProxies",
        ),
        (vec![], NS, "namespace"),
    ] {
        let error = helm_template_typed("narsor-instance", release_namespace, &sets)
            .expect_err(named_value);
        assert!(error.contains(named_value), "{sets:?}: {error}");
    }
}

// ---- the catalogue copy -----------------------------------------------

/// A temporary directory that deletes itself.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("narsor-helm-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs the chart's init script on `<dir>/seed`, into `<dir>/root`.
fn run_catalog_init(dir: &Path) {
    let output = Command::new("sh")
        .arg(chart_dir("narsor-instance").join("files/catalog-init.sh"))
        .env("NARSOR_SEED", dir.join("seed"))
        .env("NARSOR_ROOT", dir.join("root"))
        .env("NARSOR_SEED_SECRETS", dir.join("seed-secrets"))
        .env("NARSOR_SECRETS_DIR", dir.join("secrets"))
        .output()
        .expect("sh runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn the_catalog_copy_maps_every_key_and_leaves_the_repositories_alone() {
    let dir = TempDir::new("catalog");
    let seed = dir.0.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    for key in [
        "backend-k8s.yaml",
        "profile-default.yaml",
        "workflow-w.yaml",
        "automation-a--b--check.sh",
        "queue-q.yaml",
        "runtime.yaml",
        "notes.txt",
    ] {
        std::fs::write(seed.join(key), key).unwrap();
    }
    let catalog = dir.0.join("root/catalog");
    for old in [
        "automations/old/automation.yaml",
        "queues/old.yaml",
        "repositories/api.yaml",
    ] {
        let path = catalog.join(old);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "old").unwrap();
    }

    run_catalog_init(&dir.0);

    for (file, from) in [
        ("backends/k8s.yaml", "backend-k8s.yaml"),
        ("profiles/default.yaml", "profile-default.yaml"),
        ("workflows/w.yaml", "workflow-w.yaml"),
        ("automations/a--b/check.sh", "automation-a--b--check.sh"),
        ("queues/q.yaml", "queue-q.yaml"),
        ("runtime/runtime.yaml", "runtime.yaml"),
        ("notes.txt", "notes.txt"),
    ] {
        assert_eq!(
            std::fs::read_to_string(catalog.join(file)).ok().as_deref(),
            Some(from),
            "{file}"
        );
    }
    assert!(!catalog.join("automations/old").exists());
    assert!(!catalog.join("queues/old.yaml").exists());
    assert_eq!(
        std::fs::read_to_string(catalog.join("repositories/api.yaml")).unwrap(),
        "old"
    );
    assert!(dir.0.join("root/state").is_dir());
    assert!(dir.0.join("root/work").is_dir());
}

#[test]
#[ignore = "needs helm on PATH; CI runs it"]
fn the_instance_chart_hands_the_bootstrap_code_to_server_and_controller() {
    let documents = instance(&[("bootstrapEnrollment.secretName", "boot")]);
    let server_deployment = named(&documents, "Deployment", "narsor-server").expect("server");
    let server = container(server_deployment, "server");
    for (variable, value) in [
        ("NARSOR_SERVER__BOOTSTRAP_ENROLLMENT__BACKEND", "k8s"),
        (
            "NARSOR_SERVER__BOOTSTRAP_ENROLLMENT__NAME",
            "narsor-controller",
        ),
        (
            "NARSOR_SERVER__BOOTSTRAP_ENROLLMENT__CODE_FILE",
            "/var/run/narsor/bootstrap/code",
        ),
        (
            "NARSOR_SERVER__GATEWAY_SECRET_FILE",
            "/var/run/narsor/gateway/secret",
        ),
    ] {
        assert_eq!(env(server, variable)["value"], value, "{variable}");
    }
    let volumes = server_deployment["spec"]["template"]["spec"]["volumes"]
        .as_array()
        .unwrap();
    let volume = |name: &str| {
        volumes
            .iter()
            .find(|v| v["name"] == name)
            .unwrap_or_else(|| panic!("the volume {name}"))
    };
    assert_eq!(
        volume("bootstrap-enrollment")["secret"]["secretName"],
        "boot"
    );
    assert_eq!(volume("bootstrap-enrollment")["secret"]["optional"], true);
    assert_eq!(
        volume("bootstrap-enrollment")["secret"]["items"],
        json!([{"key": "code", "path": "code"}])
    );
    assert_eq!(
        volume("gateway-secret")["secret"]["secretName"],
        "narsor-gateway-secret"
    );
    assert_eq!(volume("gateway-secret")["secret"]["optional"], true);
    let mounts = server["volumeMounts"].as_array().unwrap();
    for (name, path) in [
        ("bootstrap-enrollment", "/var/run/narsor/bootstrap"),
        ("gateway-secret", "/var/run/narsor/gateway"),
    ] {
        let mount = mounts
            .iter()
            .find(|m| m["name"] == name)
            .unwrap_or_else(|| panic!("the mount {name}"));
        assert_eq!(mount["mountPath"], path);
        assert_eq!(mount["readOnly"], true);
    }

    let controller_deployment =
        named(&documents, "Deployment", "narsor-controller").expect("controller");
    let code = &env(
        container(controller_deployment, "controller"),
        "NARSOR_ENROLLMENT_CODE",
    )["valueFrom"]["secretKeyRef"];
    assert_eq!(
        code,
        &json!({"name": "boot", "key": "code", "optional": true})
    );

    // Plan B's properties that `narsor-admin upgrade` relies on.
    for deployment in of_kind(&documents, "Deployment") {
        assert!(
            deployment["spec"].get("replicas").is_none(),
            "{} renders replicas",
            deployment["metadata"]["name"]
        );
    }
    for document in documents.iter().filter(|d| d["kind"] != "Namespace") {
        assert_eq!(
            document["metadata"]["namespace"], NS,
            "{}",
            document["metadata"]["name"]
        );
    }
}

/// The login configuration the rendered server config publishes, as the
/// server itself reads and validates that config.
fn published_login(documents: &[Value]) -> Option<narsor_protocol::api::OidcClientConfig> {
    use narsor_engine::auth::SecurityPlan;
    use narsor_engine::config::cascade::ConfigCascade;
    use narsor_engine::config::resolve::{resolve_with, Environment, Flags};
    use narsor_engine::config::Scope;

    let server_config = named(documents, "ConfigMap", "narsor-server-config").unwrap();
    let dir = std::env::temp_dir().join(format!("narsor-helm-login-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.yaml");
    std::fs::write(
        &path,
        server_config["data"]["config.yaml"].as_str().unwrap(),
    )
    .unwrap();
    let env = Environment::new();
    let cascade = ConfigCascade::with_dirs(Some(path), None, None);
    let resolved = resolve_with(&Flags::default(), &env, &cascade, Scope::SERVER);
    let settings = narsor_server::settings::configure(&resolved, &env);
    let _ = std::fs::remove_dir_all(&dir);
    match settings
        .unwrap_or_else(|problems| panic!("the server refuses: {problems:?}"))
        .security
    {
        SecurityPlan::Network(plan) => plan.client,
        SecurityPlan::Trusted { .. } => panic!("not network mode"),
    }
}

#[test]
#[ignore = "needs helm on PATH; CI runs it"]
fn the_instance_chart_publishes_the_login_configuration_it_is_given() {
    assert_eq!(published_login(&instance(&[])), None);

    let documents = instance_typed(&[
        ("oidc.clientId", "narsor-cli"),
        ("oidc.clientScopes", "{openid,offline_access}"),
        ("oidc.clientExtraParams.audience", "https://n"),
        ("oidc.clientExtraParams.prompt", "login"),
        ("oidc.clientRedirectUri", "http://127.0.0.1:8400/callback"),
    ]);

    assert_eq!(
        published_login(&documents),
        Some(narsor_protocol::api::OidcClientConfig {
            issuer: "https://issuer.example".to_string(),
            client_id: "narsor-cli".to_string(),
            scopes: vec!["openid".to_string(), "offline_access".to_string()],
            extra_params: [("audience", "https://n"), ("prompt", "login")]
                .into_iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            redirect_uri: Some("http://127.0.0.1:8400/callback".to_string()),
        })
    );
}

// ---- narsor-gateway --------------------------------------------------

const GATEWAY_IMAGE: &str = "ghcr.io/acme/narsor-gateway@sha256:5555555555555555555555555555555555555555555555555555555555555555";
const GATEWAY_IMAGE_SET: &str = "image=ghcr.io/acme/narsor-gateway@sha256:5555555555555555555555555555555555555555555555555555555555555555";

fn gateway(sets: &[(&str, &str)]) -> Result<Vec<Value>, String> {
    let mut all = vec![
        ("image", GATEWAY_IMAGE),
        ("oidc.issuer", "https://issuer.example"),
        ("oidc.audience", "narsor"),
        ("routing.baseDomain", "narsor.example"),
    ];
    all.extend_from_slice(sets);
    helm_template("narsor-gateway", "narsor-system", &all)
}

fn gateway_args(documents: &[Value]) -> Vec<String> {
    let deployment = named(documents, "Deployment", "narsor-gateway").expect("the Deployment");
    container(deployment, "gateway")["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap().to_string())
        .collect()
}

#[test]
#[ignore = "needs helm on PATH; CI runs it"]
fn the_gateway_chart_renders_one_locked_down_gateway() {
    let documents = gateway(&[("sleep.idlePeriod", "20m")]).expect("the chart renders");

    let kinds: BTreeSet<&str> = documents
        .iter()
        .map(|d| d["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        BTreeSet::from(["Deployment", "Role", "RoleBinding", "Service", "ServiceAccount"])
    );
    assert_eq!(documents.len(), 5);
    for document in &documents {
        assert_eq!(document["metadata"]["namespace"], "narsor-system", "{document}");
    }
    let role = named(&documents, "Role", "narsor-gateway").unwrap();
    assert_eq!(
        role["rules"],
        json!([{"apiGroups": [""], "resources": ["configmaps"],
                "resourceNames": ["narsor-instances"], "verbs": ["get"]}])
    );
    let binding = named(&documents, "RoleBinding", "narsor-gateway").unwrap();
    assert_eq!(
        binding["subjects"],
        json!([{"kind": "ServiceAccount", "name": "narsor-gateway", "namespace": "narsor-system"}])
    );

    let deployment = named(&documents, "Deployment", "narsor-gateway").unwrap();
    assert_eq!(deployment["spec"]["replicas"], 1);
    let pod = &deployment["spec"]["template"];
    assert_eq!(pod["metadata"]["labels"]["app.kubernetes.io/name"], "narsor-gateway");
    assert_eq!(pod["spec"]["serviceAccountName"], "narsor-gateway");
    let gateway = container(deployment, "gateway");
    assert_eq!(gateway["image"], GATEWAY_IMAGE);
    let security = &gateway["securityContext"];
    assert_eq!(security["runAsUser"], 65532);
    assert_eq!(security["runAsNonRoot"], true);
    assert_eq!(security["readOnlyRootFilesystem"], true);
    assert_eq!(security["allowPrivilegeEscalation"], false);
    assert_eq!(security["capabilities"]["drop"], json!(["ALL"]));
    assert_eq!(security["seccompProfile"]["type"], "RuntimeDefault");
    assert_eq!(gateway["readinessProbe"]["httpGet"]["path"], "/healthz");

    let args = gateway_args(&documents);
    for expected in [
        "--idle-period=20m",
        "--min-sleep-window=10m",
        "--start-margin=2m",
        "--wake-wait=60s",
        "--retry-after=5s",
        "--poll-interval=30s",
        "--sleep=true",
        "--oidc-issuer=https://issuer.example",
        "--oidc-audience=narsor",
        "--instances-configmap=narsor-instances",
        "--trusted-proxies=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,fc00::/7",
        "--public-port=8080",
        "--internal-port=8081",
        "--route-mode=host",
        "--base-domain=narsor.example",
    ] {
        assert!(args.iter().any(|arg| arg == expected), "{expected} not in {args:?}");
    }
    let service = named(&documents, "Service", "narsor-gateway").unwrap();
    assert_eq!(service["spec"]["ports"][0]["port"], 80);
}

#[test]
#[ignore = "needs helm on PATH; CI runs it"]
fn the_gateway_chart_follows_its_switches_and_refuses_missing_values() {
    let with_ingress = gateway(&[
        ("routing.mode", "path"),
        ("ingress.enabled", "true"),
        ("ingress.className", "nginx"),
        ("ingress.host", "narsor.example.com"),
        ("ingress.tls.secretName", "narsor-tls"),
        ("sleep.enabled", "false"),
        ("oidc.clientId", "narsor-cli"),
    ])
    .expect("the chart renders");
    let ingress = named(&with_ingress, "Ingress", "narsor-gateway").expect("the Ingress");
    assert_eq!(ingress["spec"]["ingressClassName"], "nginx");
    assert_eq!(ingress["spec"]["rules"][0]["host"], "narsor.example.com");
    assert_eq!(
        ingress["spec"]["rules"][0]["http"]["paths"][0]["path"],
        "/u/"
    );
    assert_eq!(
        ingress["spec"]["tls"],
        json!([{"hosts": ["narsor.example.com"], "secretName": "narsor-tls"}])
    );
    let args = gateway_args(&with_ingress);
    assert!(args.contains(&"--route-mode=path".to_string()), "{args:?}");
    assert!(!args.iter().any(|arg| arg.starts_with("--base-domain")), "{args:?}");
    assert!(args.contains(&"--sleep=false".to_string()), "{args:?}");
    assert!(args.contains(&"--oidc-client-id=narsor-cli".to_string()), "{args:?}");

    let by_host = gateway(&[
        ("ingress.enabled", "true"),
        ("ingress.className", "nginx"),
        ("ingress.tls.secretName", "narsor-wildcard-tls"),
    ])
    .expect("the chart renders");
    let ingress = named(&by_host, "Ingress", "narsor-gateway").expect("the Ingress");
    assert_eq!(ingress["spec"]["rules"][0]["host"], "*.narsor.example");
    assert_eq!(ingress["spec"]["rules"][0]["http"]["paths"][0]["path"], "/");
    assert_eq!(
        ingress["spec"]["tls"],
        json!([{"hosts": ["*.narsor.example"], "secretName": "narsor-wildcard-tls"}])
    );

    for (missing, value) in [
        ("image", "image"),
        ("oidc.issuer", "oidc.issuer"),
        ("routing.baseDomain", "routing.baseDomain"),
    ] {
        let error = gateway(&[(missing, "")]).expect_err("refused");
        assert!(error.contains(value), "{missing}: {error}");
    }
}
