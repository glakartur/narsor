//! The Kubernetes manifests carry the runner contract variable by its exact
//! name: the controller forwards only it to runner Pods. A rename that misses
//! the manifest stops runners from receiving `runner.agent_args` without any
//! error.

use narsor_controller::kubernetes::manifest::{EGRESS_FILTER_IMAGE_ENV, EGRESS_INIT_IMAGE_ENV};
use narsor_controller_runtime::environment::RUNTIME_BUNDLE_ENV;
use narsor_engine::config::AGENT_ARGS_ENV;

fn manifest(name: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("deploy/kubernetes")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Every `NARSOR_…` word of `text`, as written.
fn narsor_words(text: &str) -> Vec<&str> {
    text.match_indices("NARSOR_")
        .map(|(start, _)| {
            let rest = &text[start..];
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            &rest[..end]
        })
        .collect()
}

#[test]
fn the_controller_manifest_names_the_runner_variable_exactly_and_never_a_prefix() {
    let name = "controller.yaml";
    let text = manifest(name);
    let words = narsor_words(&text);
    assert!(
        words.contains(&AGENT_ARGS_ENV),
        "{name} does not name {AGENT_ARGS_ENV}"
    );
    for word in words {
        assert!(
            !word.ends_with('_'),
            "{name}: '{word}' reads like a prefix match"
        );
        assert!(
            word == AGENT_ARGS_ENV || !word.contains("AGENT_ARGS"),
            "{name}: '{word}' is not the runner variable's current name"
        );
    }
}

/// The documents of a manifest or a chart template, with every Helm
/// action left out: a line that is only an action is dropped, an action
/// inside a line becomes `x`.
fn yaml_documents(path: &std::path::Path) -> Vec<serde_json::Value> {
    let text =
        std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    yaml_documents_of(&text, &path.display().to_string())
}

/// The documents of `text` as [`yaml_documents`] reads them; `label` names
/// the source in a parse error.
fn yaml_documents_of(text: &str, label: &str) -> Vec<serde_json::Value> {
    let plain: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("{{"))
        .map(|line| {
            let mut out = String::new();
            let mut rest = line;
            while let Some(start) = rest.find("{{") {
                out.push_str(&rest[..start]);
                out.push('x');
                rest = rest[start..]
                    .find("}}")
                    .map_or("", |end| &rest[start + end + 2..]);
            }
            out.push_str(rest);
            out.push('\n');
            out
        })
        .collect();
    serde_yaml::Deserializer::from_str(&plain)
        .map(|document| {
            let value: serde_yaml::Value = serde::Deserialize::deserialize(document)
                .unwrap_or_else(|error| panic!("{label}: {error}"));
            serde_json::to_value(value).unwrap()
        })
        .collect()
}

const PLAIN_RBAC: &str = "deploy/kubernetes/controller-rbac.yaml";
const CHART_RBAC: &str = "deploy/helm/narsor-instance/templates/rbac-controller.yaml";

/// The rules of the Role `narsor-controller` among `documents`.
fn controller_rules(documents: &[serde_json::Value], label: &str) -> Vec<serde_json::Value> {
    let role = documents
        .iter()
        .find(|document| {
            document["kind"] == "Role" && document["metadata"]["name"] == "narsor-controller"
        })
        .unwrap_or_else(|| panic!("{label}: no Role narsor-controller"));
    role["rules"].as_array().unwrap().clone()
}

/// The rules of `rules` that name `secrets`.
fn secret_rules(rules: &[serde_json::Value]) -> Vec<serde_json::Value> {
    rules
        .iter()
        .filter(|rule| {
            rule["resources"]
                .as_array()
                .unwrap()
                .iter()
                .any(|resource| resource == "secrets")
        })
        .cloned()
        .collect()
}

/// The two `secrets` rules of the controller: `create` for the launch
/// Secrets, and `patch` of the store Secrets `task_secret` and
/// `narsor-observer-secrets` by name.
fn create_and_patch_rules(task_secret: &str) -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({"apiGroups": [""], "resources": ["secrets"], "verbs": ["create"]}),
        serde_json::json!({
            "apiGroups": [""],
            "resources": ["secrets"],
            "resourceNames": [task_secret, "narsor-observer-secrets"],
            "verbs": ["patch"],
        }),
    ]
}

/// The controller has the same rights from the chart and from the plain
/// manifest. It may list, create and delete the ConfigMaps of the component
/// files, and read and change by name only the ConfigMap of the task egress
/// allowlist: no rule lets it change any other ConfigMap.
#[test]
fn the_controller_may_update_only_the_allowlist_config_map() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let [plain, mut chart] = [PLAIN_RBAC, CHART_RBAC]
        .map(|file| controller_rules(&yaml_documents(&root.join(file)), file));
    // The chart names the task Secret with a value; its default is the
    // name in the plain manifest.
    for name in chart
        .iter_mut()
        .filter_map(|rule| rule.get_mut("resourceNames")?.as_array_mut())
        .flatten()
        .filter(|name| *name == "x")
    {
        *name = "narsor-task-secrets".into();
    }
    assert_eq!(plain, chart);
    let config_maps: Vec<&serde_json::Value> = plain
        .iter()
        .filter(|rule| rule["resources"].to_string().contains("configmaps"))
        .collect();
    let unrestricted: Vec<&serde_json::Value> = config_maps
        .iter()
        .copied()
        .filter(|rule| rule["resourceNames"].is_null())
        .collect();
    let by_name: Vec<&serde_json::Value> = config_maps
        .iter()
        .copied()
        .filter(|rule| !rule["resourceNames"].is_null())
        .collect();
    assert_eq!(unrestricted.len(), 1, "{config_maps:?}");
    assert_eq!(
        unrestricted[0]["verbs"],
        serde_json::json!(["list", "create", "delete"])
    );
    assert_eq!(by_name.len(), 1, "{config_maps:?}");
    assert_eq!(
        by_name[0]["resourceNames"],
        serde_json::json!(["narsor-task-egress-allowlist"])
    );
    assert_eq!(
        by_name[0]["verbs"],
        serde_json::json!(["get", "update", "patch"])
    );
}

/// A cluster administrator copies the example admission policies from the
/// cluster contract; the kind test runs the fixture. They are the same.
#[test]
fn the_documented_admission_policies_are_the_tested_ones() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |file: &str| std::fs::read_to_string(root.join(file)).unwrap();
    let start = "apiVersion: admissionregistration.k8s.io/v1";
    let page = read("docs/operations/cluster-contract.md");
    let example = &page[page.find(start).expect("the example")..];
    let example = &example[..example.find("```").unwrap()];
    let fixture = read("tests/kind/policies/narsor-admission.yaml");
    assert_eq!(example, &fixture[fixture.find(start).unwrap()..]);
}

/// The controller never reads, lists, watches, updates or deletes a
/// Secret — the harness profile Secret included, which the user edits with
/// `narsor-cli harness-profile edit`. It creates the launch Secrets and
/// patches one key of the task Secret or of `narsor-observer-secrets`, by
/// name only. No manifest keeps the removed in-Pod edit session.
#[test]
fn the_controller_may_only_create_secrets_and_patch_the_two_by_name() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let plain = controller_rules(&yaml_documents(&root.join(PLAIN_RBAC)), PLAIN_RBAC);
    assert_eq!(
        secret_rules(&plain),
        create_and_patch_rules("narsor-task-secrets"),
        "{PLAIN_RBAC}"
    );
    // The chart's task Secret entry is a Helm action, read as `x`.
    let chart = controller_rules(&yaml_documents(&root.join(CHART_RBAC)), CHART_RBAC);
    assert_eq!(
        secret_rules(&chart),
        create_and_patch_rules("x"),
        "{CHART_RBAC}"
    );
    let template = std::fs::read_to_string(root.join(CHART_RBAC)).unwrap();
    assert!(
        template.contains(
            r#"resourceNames: [{{ .Values.backend.taskSecret | quote }}, "narsor-observer-secrets"]"#
        ),
        "{template}"
    );
    // The right is on by default, for the default task Secret.
    let values: serde_json::Value = serde_yaml::from_str(
        &std::fs::read_to_string(root.join("deploy/helm/narsor-instance/values.yaml")).unwrap(),
    )
    .unwrap();
    assert_eq!(values["controller"]["secretWrite"], true);
    assert_eq!(values["backend"]["taskSecret"], "narsor-task-secrets");
    for file in [
        "deploy/kubernetes/controller.yaml",
        "deploy/helm/narsor-instance/templates/controller.yaml",
    ] {
        let text = std::fs::read_to_string(root.join(file)).unwrap();
        for removed in ["edit-claude-profile", "NARSOR_PROFILE_EDIT_DIR"] {
            assert!(!text.contains(removed), "{file} still names {removed}");
        }
    }
}

/// `controller.secretWrite: false` takes the patch right away, and the
/// patch follows `backend.taskSecret`.
#[test]
fn the_secret_patch_rule_goes_with_secret_write_off() {
    let rules_with = |over: serde_json::Value| {
        let mut values = chart_values("1.4.0");
        merge(&mut values, &over);
        helm_template(&values).map(|rendered| {
            let documents = rendered_documents(&rendered.expect("the chart renders"));
            secret_rules(&controller_rules(&documents, "the rendered chart"))
        })
    };
    let Some(off) = rules_with(serde_json::json!({"controller": {"secretWrite": false}})) else {
        eprintln!("skipping: `helm` is not on PATH");
        return;
    };
    assert_eq!(off, create_and_patch_rules("")[..1], "only the create rule");
    let renamed =
        rules_with(serde_json::json!({"backend": {"taskSecret": "team-secrets"}})).unwrap();
    assert_eq!(renamed, create_and_patch_rules("team-secrets"));
}

/// The platform administrator turns the patch right off in the plain
/// manifest by deleting the marked block: the block holds the patch rule
/// and nothing else.
#[test]
fn the_plain_manifest_marks_the_secret_write_block() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(root.join(PLAIN_RBAC)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let marker = |name: &str| {
        let found: Vec<usize> = (0..lines.len())
            .filter(|&index| lines[index].trim() == name)
            .collect();
        assert_eq!(found.len(), 1, "{name} in {PLAIN_RBAC}");
        found[0]
    };
    let (begin, end) = (
        marker("# BEGIN narsor-secret-write"),
        marker("# END narsor-secret-write"),
    );
    assert!(begin < end);
    let without: String = lines[..begin]
        .iter()
        .chain(&lines[end + 1..])
        .map(|line| format!("{line}\n"))
        .collect();

    let all = controller_rules(&yaml_documents_of(&text, PLAIN_RBAC), PLAIN_RBAC);
    let rest = controller_rules(
        &yaml_documents_of(&without, "without the block"),
        PLAIN_RBAC,
    );
    let patch = &create_and_patch_rules("narsor-task-secrets")[1];
    let expected: Vec<serde_json::Value> =
        all.iter().filter(|rule| *rule != patch).cloned().collect();
    assert_eq!(
        all.len(),
        expected.len() + 1,
        "the patch rule is in the manifest"
    );
    assert_eq!(rest, expected);
}

/// Every `.yaml`/`.yml` file under `dir`, recursively, sorted.
fn yaml_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in
            std::fs::read_dir(&dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
        {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "yaml" || extension == "yml")
            {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Kinds that exist once per cluster. Narsor ships none of them: a cluster
/// administrator owns them, and the operator installing Narsor may have
/// namespace-level rights only.
const CLUSTER_SCOPED_KINDS: &[&str] = &[
    "Namespace",
    "ClusterRole",
    "ClusterRoleBinding",
    "StorageClass",
    "PersistentVolume",
    "PriorityClass",
    "RuntimeClass",
    "IngressClass",
    "CustomResourceDefinition",
    "ValidatingAdmissionPolicy",
    "ValidatingAdmissionPolicyBinding",
    "MutatingAdmissionPolicy",
    "MutatingAdmissionPolicyBinding",
    "ValidatingWebhookConfiguration",
    "MutatingWebhookConfiguration",
    "ClusterPolicy",
];

#[test]
fn nothing_under_deploy_is_a_cluster_scoped_kind() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for file in yaml_files(&root.join("deploy")) {
        for document in yaml_documents(&file) {
            let kind = document["kind"].as_str().unwrap_or_default();
            assert!(
                !CLUSTER_SCOPED_KINDS.contains(&kind),
                "{} ships the cluster-scoped kind {kind}",
                file.display()
            );
        }
    }
}

/// `narsor-admin` applies a site profile's manifests with
/// `kubectl apply -n <instance namespace>`: each object must be a
/// namespaced kind and must not name a namespace of its own.
#[test]
fn every_site_profile_manifest_is_a_namespaced_object_for_any_namespace() {
    const NAMESPACED_KINDS: &[&str] = &["NetworkPolicy", "ResourceQuota", "LimitRange", "Policy"];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for profile in ["vanilla", "rancher-kyverno"] {
        let files = yaml_files(
            &root
                .join("deploy/site-profiles")
                .join(profile)
                .join("manifests"),
        );
        assert!(!files.is_empty(), "{profile} has no manifests");
        for file in files {
            for document in yaml_documents(&file) {
                let kind = document["kind"].as_str().unwrap_or_default();
                assert!(
                    NAMESPACED_KINDS.contains(&kind),
                    "{}: {kind} is not a namespaced kind a profile applies",
                    file.display()
                );
                assert!(
                    document["metadata"]["namespace"].is_null(),
                    "{}: {kind} names its own namespace",
                    file.display()
                );
            }
        }
    }
}

/// The controller Deployment mounts its settings file where
/// `NARSOR_KUBERNETES_CONFIG` names it, and no catalogue: the server gives the
/// controller the active version. No mount sits inside another: a
/// mount point inside a read-only ConfigMap volume cannot be created, and
/// the Pod would never start.
#[test]
fn the_controller_mounts_its_settings_and_no_catalogue() {
    use narsor_shared::kubernetes_backend::config_problems;

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for file in [
        "deploy/kubernetes/controller.yaml",
        "deploy/helm/narsor-instance/templates/controller.yaml",
    ] {
        let documents = yaml_documents(&root.join(file));
        let settings = documents
            .iter()
            .find(|document| document["metadata"]["name"] == "narsor-controller-config")
            .and_then(|document| document["data"]["backend.yaml"].as_str())
            .unwrap_or_else(|| panic!("{file}: no backend.yaml"));
        if file.starts_with("deploy/kubernetes") {
            // The chart's copy holds template values; this one is complete.
            assert_eq!(config_problems(settings), Vec::<String>::new(), "{file}");
        }

        let pod = &documents
            .iter()
            .find(|document| document["kind"] == "Deployment")
            .unwrap_or_else(|| panic!("{file}: no Deployment"))["spec"]["template"]["spec"];
        let container = &pod["containers"][0];
        let mount_of = |config_map: &str| -> String {
            let volume = pod["volumes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|volume| volume["configMap"]["name"] == config_map)
                .unwrap_or_else(|| panic!("{file}: no volume of ConfigMap {config_map}"));
            let mount = container["volumeMounts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|mount| mount["name"] == volume["name"])
                .unwrap_or_else(|| panic!("{file}: ConfigMap {config_map} is not mounted"));
            assert_eq!(mount["readOnly"], true, "{file}: {config_map}");
            mount["mountPath"].as_str().unwrap().to_string()
        };

        assert!(!settings.contains("catalog_dir"), "{file}");
        assert!(
            !pod["volumes"].to_string().contains("narsor-catalog"),
            "{file}: the controller mounts the catalogue"
        );
        let settings_path = container["env"]
            .as_array()
            .unwrap()
            .iter()
            .find(|variable| variable["name"] == "NARSOR_KUBERNETES_CONFIG")
            .and_then(|variable| variable["value"].as_str())
            .unwrap_or_else(|| panic!("{file}: no NARSOR_KUBERNETES_CONFIG"));
        assert_eq!(
            settings_path,
            format!("{}/backend.yaml", mount_of("narsor-controller-config")),
            "{file}"
        );

        let paths: Vec<&str> = container["volumeMounts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|mount| mount["mountPath"].as_str().unwrap())
            .collect();
        for outer in &paths {
            for inner in &paths {
                assert!(
                    !inner.starts_with(&format!("{outer}/")),
                    "{file}: {inner} is mounted inside {outer}"
                );
            }
        }
    }
}

/// Merges `over` into `base` as Helm merges values.
fn merge(base: &mut serde_json::Value, over: &serde_json::Value) {
    match (base.as_object_mut(), over.as_object()) {
        (Some(base), Some(over)) => {
            for (key, value) in over {
                merge(base.entry(key).or_insert(serde_json::Value::Null), value);
            }
        }
        _ => *base = over.clone(),
    }
}

/// A CPU quantity in millicores or a memory quantity in MiB, in the units
/// the chart and the profile use.
fn amount(quantity: &serde_json::Value) -> u64 {
    let text = quantity
        .as_str()
        .unwrap_or_else(|| panic!("{quantity} is not a quantity"));
    let (number, factor) = [("Gi", 1024), ("Mi", 1), ("m", 1), ("", 1000)]
        .into_iter()
        .find_map(|(suffix, factor)| Some((text.strip_suffix(suffix)?, factor)))
        .unwrap();
    number.parse::<u64>().unwrap() * factor
}

/// A namespace quota on CPU and memory without a LimitRange refuses a Pod
/// when one container lacks a value. The `rancher-kyverno` profile starts
/// in a namespace with such a quota of 2 CPU and 2 GiB. The largest task
/// Pod carries the egress filter sidecar with its default resources.
#[test]
fn the_rancher_profile_fits_a_quota_without_a_limit_range() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |file: &str| -> serde_json::Value {
        serde_yaml::from_str(&std::fs::read_to_string(root.join(file)).unwrap()).unwrap()
    };
    let defaults = read("deploy/helm/narsor-instance/values.yaml");
    let mut profile = defaults.clone();
    merge(
        &mut profile,
        &read("deploy/site-profiles/rancher-kyverno/admin.yaml")["values"],
    );

    let task = &profile["backend"]["maxResources"];
    assert_eq!(
        profile["backend"]["egressFilterResources"],
        serde_json::json!({})
    );
    let filter = narsor_shared::kubernetes_backend::KubernetesBackendConfig::new("task")
        .egress_filter_resources();
    for (kind, filter) in [("requests", filter.requests), ("limits", filter.limits)] {
        for (resource, task, filter, quota) in [
            (
                "cpu",
                &task["cpuMillicores"],
                u64::from(filter.cpu_millicores),
                2000,
            ),
            ("memory", &task["memoryMib"], filter.memory_mib, 2048),
        ] {
            let of = |resources: &serde_json::Value| amount(&resources[kind][resource]);
            let server = of(&profile["server"]["resources"]);
            let init = of(&profile["server"]["secretsInit"]["resources"]);
            let controller = of(&profile["controller"]["resources"]);
            assert!(init <= server, "{kind}.{resource} of the init container");
            let sum = server + controller + task.as_u64().unwrap() + filter;
            assert!(sum <= quota, "{kind}.{resource}: {sum} of {quota}");
        }
    }
    let init = &defaults["server"]["secretsInit"]["resources"];
    let server = &defaults["server"]["resources"];
    for pointer in ["/requests/cpu", "/requests/memory", "/limits/memory"] {
        let of = |resources: &serde_json::Value| amount(resources.pointer(pointer).unwrap());
        assert!(of(init) <= of(server), "{pointer} of the init container");
    }
}

/// `helm upgrade --reuse-values` from an older release brings no
/// `server.secretsInit`, so the template has its own copy of the defaults.
#[test]
fn the_init_fallback_of_the_template_is_the_default_of_the_chart() {
    let chart =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("deploy/helm/narsor-instance");
    let read = |file: &str| std::fs::read_to_string(chart.join(file)).unwrap();
    let helpers = read("templates/_helpers.tpl");
    let fallback = helpers
        .split_once("{{- define \"narsor-instance.secretsInitDefaults\" -}}")
        .and_then(|(_, rest)| rest.split_once("{{- end -}}"))
        .expect("the fallback")
        .0;
    let fallback: serde_json::Value = serde_yaml::from_str(fallback).unwrap();
    let values: serde_json::Value = serde_yaml::from_str(&read("values.yaml")).unwrap();
    assert_eq!(fallback, values["server"]["secretsInit"]["resources"]);
}

/// `helm template` of the instance chart with `values`: its output, or
/// its error. `None` when `helm` is not on `PATH`.
fn helm_template(values: &serde_json::Value) -> Option<Result<String, String>> {
    let helm = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join("helm"))
            .find(|candidate| candidate.is_file())
    })?;
    let chart =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("deploy/helm/narsor-instance");
    let mut child = std::process::Command::new(helm)
        .args(["template", "narsor-u-alice", "--namespace", "narsor-system"])
        .arg(&chart)
        .args(["--values", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        &mut child.stdin.take().unwrap(),
        values.to_string().as_bytes(),
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    Some(if output.status.success() {
        Ok(text(output.stdout))
    } else {
        Err(text(output.stderr))
    })
}

/// An image of release `version`, by digest.
fn release_image(name: &str, version: &str) -> String {
    format!(
        "r.example/narsor/{name}-{version}@sha256:{}",
        "0".repeat(64)
    )
}

/// The required values of the instance chart for release `version`.
fn chart_values(version: &str) -> serde_json::Value {
    serde_json::json!({
        "user": "alice",
        "images": {
            "server": release_image("server", version),
            "controller": release_image("controller", version),
            "runtime": release_image("runtime", version),
            "egressInit": release_image("egress-init", version),
            "egressFilter": release_image("egress-filter", version),
        },
        "oidc": {"issuer": "https://issuer.example", "audience": "narsor"},
        "server": {"trustedProxies": ["10.0.0.0/8"]},
    })
}

/// The owner rule reaches the server configuration only with an owner
/// value, and never together with `server.ownerSubject`.
#[test]
fn the_chart_renders_the_owner_rule_only_with_a_value_and_never_with_an_owner_subject() {
    let values = |owner: serde_json::Value, owner_subject: &str| {
        let mut values = chart_values("1.4.0");
        merge(
            &mut values,
            &serde_json::json!({
                "server": {"ownerSubject": owner_subject},
                "owner": owner,
            }),
        );
        values
    };
    let rule = serde_json::json!({
        "claim": "email", "match": "every_request", "value": "alice@example.com"
    });
    let Some(rendered) = helm_template(&values(rule.clone(), "")) else {
        eprintln!("skipping: `helm` is not on PATH");
        return;
    };
    let rendered = rendered.expect("the chart renders");
    for line in [
        "owner_claim: \"email\"",
        "owner_value: \"alice@example.com\"",
        "owner_match: \"every_request\"",
    ] {
        assert!(rendered.contains(line), "{line} in\n{rendered}");
    }

    let without = helm_template(&values(serde_json::json!({}), ""))
        .unwrap()
        .expect("the chart renders");
    assert!(!without.contains("owner_value"), "{without}");

    let error = helm_template(&values(rule, "alice"))
        .unwrap()
        .expect_err("both owners");
    assert!(
        error.contains("server.ownerSubject and owner.value"),
        "{error}"
    );
}

/// The controller Deployment, which every upgrade renders again, carries
/// the runtime bundle and the egress filter images of the release. The
/// chart holds no catalogue, also with the values of a release that seeded
/// one.
#[test]
fn the_chart_takes_the_task_pod_images_of_the_release_and_holds_no_catalogue() {
    let Some(first) = helm_template(&chart_values("1.4.0")) else {
        eprintln!("skipping: `helm` is not on PATH");
        return;
    };
    let mut reused = chart_values("1.5.0");
    merge(
        &mut reused,
        &serde_json::json!({
            "server": {"catalogInit": {"resources": {"limits": {"cpu": "1"}}}},
            "catalog": {"files": {"profile-default.yaml": "version: 1"}},
        }),
    );
    let upgraded = helm_template(&reused).unwrap();
    for (version, rendered) in [("1.4.0", first), ("1.5.0", upgraded)] {
        let rendered = rendered.expect("the chart renders");
        let documents: Vec<serde_json::Value> = serde_yaml::Deserializer::from_str(&rendered)
            .map(|document| {
                let value: serde_yaml::Value = serde::Deserialize::deserialize(document).unwrap();
                serde_json::to_value(value).unwrap()
            })
            .collect();
        let object = |kind: &str, name: &str| {
            documents
                .iter()
                .find(|object| object["kind"] == kind && object["metadata"]["name"] == name)
                .unwrap_or_else(|| panic!("no {kind} {name}"))
        };
        assert!(
            !rendered.contains("narsor-catalog"),
            "{version}: {rendered}"
        );
        assert_prepares_observer_secrets(object("Deployment", "narsor-server"));
        for (env, image) in [
            (RUNTIME_BUNDLE_ENV, "runtime"),
            (EGRESS_INIT_IMAGE_ENV, "egress-init"),
            (EGRESS_FILTER_IMAGE_ENV, "egress-filter"),
        ] {
            assert_eq!(
                controller_env(object("Deployment", "narsor-controller"), env),
                Some(release_image(image, version)),
                "{version}: {env}"
            );
        }
    }
}

/// The owner approves the catalogue from their computer, so nothing under
/// `deploy/` carries one. The secrets of the automations stay on the
/// instance: the server Pod still prepares them.
#[test]
fn no_manifest_carries_a_catalogue_and_the_server_still_gets_the_observer_secrets() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for file in yaml_files(&root.join("deploy")) {
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("narsor-catalog"), "{}", file.display());
    }
    for file in [
        "deploy/helm/narsor-instance/templates/server.yaml",
        "deploy/kind/server.yaml",
    ] {
        let documents = yaml_documents(&root.join(file));
        let server = documents
            .iter()
            .find(|object| object["kind"] == "Deployment")
            .unwrap_or_else(|| panic!("{file}: no Deployment"));
        assert_prepares_observer_secrets(server);
    }
}

/// The init container `observer-secrets` of `deployment` reads the optional
/// Secret `narsor-observer-secrets` and writes to a volume of the server.
fn assert_prepares_observer_secrets(deployment: &serde_json::Value) {
    let pod = &deployment["spec"]["template"]["spec"];
    let named = |list: &serde_json::Value, name: &str| {
        let found = list.as_array().unwrap().iter().find(|i| i["name"] == name);
        found.unwrap_or_else(|| panic!("no {name}")).clone()
    };
    let secret = &named(&pod["volumes"], "observer-secrets")["secret"];
    assert_eq!(secret["secretName"], "narsor-observer-secrets");
    assert_eq!(secret["optional"], true);
    let init = named(&pod["initContainers"], "observer-secrets");
    named(&init["volumeMounts"], "observer-secrets");
    let target = named(&init["volumeMounts"], "run");
    let server = named(&pod["containers"], "server");
    assert_eq!(
        named(&server["volumeMounts"], "run")["mountPath"],
        target["mountPath"]
    );
}

/// ingress-nginx refuses a body over 1 MiB by default, so an owner could not
/// approve a catalogue through the gateway's Ingress. Other ingress
/// controllers ignore the annotation.
#[test]
fn the_ingress_of_the_gateway_lets_the_largest_approval_through() {
    use narsor_protocol::controller::MAX_CATALOGUE_COMMIT_BODY;

    let template = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("deploy/helm/narsor-gateway/templates/ingress.yaml");
    let template = std::fs::read_to_string(template).unwrap();
    let limit = format!(
        "\"nginx.ingress.kubernetes.io/proxy-body-size\" \"{}m\"",
        MAX_CATALOGUE_COMMIT_BODY / (1024 * 1024)
    );
    assert!(template.contains(&limit), "no {limit}");
}

/// The plain controller manifest names the release's runtime bundle and
/// egress filter images by digest, as the chart does.
#[test]
fn the_plain_controller_manifest_names_the_task_pod_images_by_digest() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("deploy/kubernetes/controller.yaml");
    let documents = yaml_documents(&path);
    let deployment = documents
        .iter()
        .find(|object| object["kind"] == "Deployment")
        .expect("the controller Deployment");
    for (env, image) in [
        (RUNTIME_BUNDLE_ENV, "narsor-runtime@sha256:"),
        (EGRESS_INIT_IMAGE_ENV, "narsor-egress-init@sha256:"),
        (EGRESS_FILTER_IMAGE_ENV, "narsor-egress-filter@sha256:"),
    ] {
        let value = controller_env(deployment, env).unwrap_or_else(|| panic!("no {env}"));
        assert!(value.contains(image), "{env}: {value}");
    }
}

/// The value of the variable `name` of the first container of
/// `deployment`.
fn controller_env(deployment: &serde_json::Value, name: &str) -> Option<String> {
    deployment["spec"]["template"]["spec"]["containers"][0]["env"]
        .as_array()?
        .iter()
        .find(|variable| variable["name"] == name)
        .and_then(|variable| variable["value"].as_str())
        .map(str::to_string)
}

/// The worker refuses a secrets directory that others can open.
#[test]
fn the_init_script_of_the_chart_makes_the_secrets_of_the_automations_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = std::env::temp_dir().join(format!("narsor-init-{}", uuid::Uuid::new_v4()));
    let (seed, secrets) = (root.join("seed"), root.join("run/secrets"));
    // As a Secret volume shows its keys: a link to a file in a hidden folder.
    std::fs::create_dir_all(seed.join("..data")).unwrap();
    std::fs::write(seed.join("..data/gitlab-token"), "t0ken").unwrap();
    std::os::unix::fs::symlink("..data/gitlab-token", seed.join("gitlab-token")).unwrap();

    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("deploy/helm/narsor-instance/files/observer-secrets.sh");
    let status = std::process::Command::new("sh")
        .arg("-e")
        .arg(script)
        .env("NARSOR_SEED_SECRETS", &seed)
        .env("NARSOR_SECRETS_DIR", &secrets)
        .status()
        .unwrap();

    assert!(status.success());
    let mode = |path: &std::path::Path| {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    let copy = secrets.join("gitlab-token");
    assert_eq!((mode(&secrets), mode(&copy)), (0o700, 0o600));
    assert_eq!(std::fs::read_to_string(copy).unwrap(), "t0ken");
    std::fs::remove_dir_all(&root).unwrap();
}

/// A person who only connects to a server builds the images in the client, so
/// the role has no program that runs tasks (R19).
#[test]
fn the_frontend_role_installs_the_clients_and_no_part_of_a_server() {
    let installer = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("dist/install.sh");
    let script = r#"eval "$(sed -n '/^instance_binaries=/p; /^binaries_for_role() {/,/^}/p' "$1")"
        role=frontend with_frontend=0
        binaries_for_role"#;
    let output = std::process::Command::new("bash")
        .args(["-euc", script, "bash"])
        .arg(&installer)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let programs = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        programs.lines().collect::<Vec<_>>(),
        ["narsor", "narsor-cli", "narsor-web"]
    );
}

/// The installer refuses an archive with a file it does not know, so a binary
/// added only to the packaging script breaks every installation.
#[test]
fn the_installer_accepts_every_binary_that_the_release_packages() {
    let dist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("dist");
    let root = std::env::temp_dir().join(format!("narsor-install-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    // `curl` is the only replaced program: it copies the local archive.
    let script = r#"eval "$(grep -E '^(binaries|target|archive_name)=' "$1/package-linux.sh")"
        mkdir release tools home
        for name in "${binaries[@]}"; do
            printf '#!/bin/sh\n' > "release/$name"
            chmod 755 "release/$name"
        done
        printf '{\n  "target": "%s",\n  "version": "1.2.3",\n}\n' "$target" > release/manifest.json
        tar -C release -czf "$archive_name" manifest.json "${binaries[@]}"
        sha256sum "$archive_name" > "$archive_name.sha256"
        cat > tools/curl <<'CURL'
#!/usr/bin/env bash
while (($#)); do
    case "$1" in
        https://*) url=$1 ;;
        --output) output=$2; shift ;;
    esac
    shift
done
cp "$RELEASE_DIR/${url##*/}" "$output"
CURL
        chmod 755 tools/curl
        RELEASE_DIR=$PWD HOME=$PWD/home PATH="$PWD/tools:$PATH" \
            bash "$1/install.sh" v1.2.3 --role admin --bin-dir "$PWD/bin" --non-interactive"#;
    let output = std::process::Command::new("bash")
        .args(["-euc", script, "bash"])
        .arg(&dist)
        .current_dir(&root)
        .output()
        .unwrap();
    let installed = root.join("bin/narsor-admin").is_file();
    std::fs::remove_dir_all(&root).unwrap();
    assert!(output.status.success() && installed, "{output:?}");
}

/// The `backend.yaml` the chart seeds with the chart values `extra` merged
/// over the required ones; `None` when `helm` is not on `PATH`.
fn seeded_backend_yaml(extra: serde_json::Value) -> Option<Result<String, String>> {
    let mut values = chart_values("1.4.0");
    merge(&mut values, &serde_json::json!({ "backend": extra }));
    Some(helm_template(&values)?.map(|rendered| {
        serde_yaml::Deserializer::from_str(&rendered)
            .filter_map(|document| {
                let value: serde_yaml::Value = serde::Deserialize::deserialize(document).ok()?;
                let value = serde_json::to_value(value).ok()?;
                (value["metadata"]["name"] == "narsor-controller-config")
                    .then(|| value["data"]["backend.yaml"].as_str().map(str::to_owned))?
            })
            .next()
            .expect("the seeded backend.yaml")
    }))
}

/// The worker, reader and egress filter resources reach the seeded
/// `backend.yaml` only when set, and `backend.defaultResources` takes
/// either shape.
#[test]
fn the_chart_seeds_worker_reader_and_egress_filter_resources_only_when_set() {
    use narsor_shared::kubernetes_backend::{config_problems, KubernetesBackendConfig};

    let Some(unset) = seeded_backend_yaml(serde_json::json!({})) else {
        eprintln!("skipping: `helm` is not on PATH");
        return;
    };
    let unset = unset.expect("the chart renders");
    assert!(!unset.contains("automation_worker_resources"), "{unset}");
    assert!(!unset.contains("reader_resources"), "{unset}");
    assert!(!unset.contains("egress_filter_resources"), "{unset}");

    let set = seeded_backend_yaml(serde_json::json!({
        "automationWorkerResources": {
            "limits": {"cpuMillicores": 250, "memoryMib": 256},
            "requests": {"cpuMillicores": 50, "memoryMib": 64},
        },
        "readerResources": {"cpuMillicores": 100, "memoryMib": 128},
        "egressFilterResources": {
            "limits": {"cpuMillicores": 300, "memoryMib": 192},
            "requests": {"cpuMillicores": 80, "memoryMib": 96},
        },
        "defaultResources": {
            "limits": {"cpuMillicores": 1000, "memoryMib": 2048},
            "requests": {"cpuMillicores": 250, "memoryMib": 1024},
        },
    }))
    .unwrap()
    .expect("the chart renders");
    assert_eq!(config_problems(&set), Vec::<String>::new(), "{set}");
    let config: KubernetesBackendConfig = serde_yaml::from_str(&set).unwrap();
    let pair = |(requests, limits): ((u32, u64), (u32, u64))| {
        let amount = |(cpu_millicores, memory_mib)| {
            narsor_shared::kubernetes_backend::TaskResourceSettings {
                cpu_millicores,
                memory_mib,
            }
        };
        narsor_shared::kubernetes_backend::ResourcePair {
            requests: amount(requests),
            limits: amount(limits),
        }
    };
    assert_eq!(
        config.automation_worker_resources(),
        pair(((50, 64), (250, 256)))
    );
    assert_eq!(config.reader_resources(), pair(((100, 128), (100, 128))));
    assert_eq!(
        config.egress_filter_resources(),
        pair(((80, 96), (300, 192)))
    );
    assert_eq!(
        config.task_requests(config.max_task_resources()),
        pair(((250, 1024), (1000, 2048))).requests
    );
}

#[test]
fn the_chart_refuses_requests_without_limits() {
    let Some(rendered) = seeded_backend_yaml(serde_json::json!({
        "readerResources": {"requests": {"cpuMillicores": 50, "memoryMib": 64}},
    })) else {
        eprintln!("skipping: `helm` is not on PATH");
        return;
    };
    let error = rendered.expect_err("requests without limits");
    assert!(error.contains("backend.readerResources"), "{error}");
}

/// The objects of a rendered chart, as JSON.
fn rendered_documents(rendered: &str) -> Vec<serde_json::Value> {
    serde_yaml::Deserializer::from_str(rendered)
        .filter_map(|document| {
            let value: serde_yaml::Value = serde::Deserialize::deserialize(document).ok()?;
            (!value.is_null()).then(|| serde_json::to_value(value).unwrap())
        })
        .collect()
}

/// One chart value makes the filter required: the server reads it from its
/// configuration, and the site admission policy from the ConfigMap
/// `narsor-task-egress`, together with the pinned `egress-init` image.
#[test]
fn the_chart_renders_the_required_flag_for_the_server_and_for_kyverno() {
    let rendered_with = |required: Option<bool>| {
        let mut values = chart_values("1.4.0");
        if let Some(required) = required {
            merge(
                &mut values,
                &serde_json::json!({"taskEgress": {"required": required}}),
            );
        }
        helm_template(&values).map(|rendered| rendered_documents(&rendered.expect("renders")))
    };
    let Some(default) = rendered_with(None) else {
        eprintln!("skipping: `helm` is not on PATH");
        return;
    };
    for (documents, required) in [
        (default, false),
        (rendered_with(Some(true)).unwrap(), true),
        (rendered_with(Some(false)).unwrap(), false),
    ] {
        let object = |kind: &str, name: &str| {
            documents
                .iter()
                .find(|object| object["kind"] == kind && object["metadata"]["name"] == name)
                .unwrap_or_else(|| panic!("no {kind} {name}"))
                .clone()
        };
        let config = object("ConfigMap", "narsor-server-config");
        let config: serde_json::Value =
            serde_yaml::from_str(config["data"]["config.yaml"].as_str().unwrap()).unwrap();
        assert_eq!(
            config["server"]["task_egress"]["required"],
            serde_json::json!(required)
        );
        let site = object("ConfigMap", "narsor-task-egress");
        assert_eq!(site["metadata"]["namespace"], "narsor-u-alice");
        assert_eq!(
            site["data"],
            serde_json::json!({
                "required": required.to_string(),
                "initImage": release_image("egress-init", "1.4.0"),
            })
        );
    }
}

/// The rancher-kyverno policy carries the three rules of the task egress
/// filter, reads the required flag and the `egress-init` image from the
/// chart's ConfigMap, and keeps the site's own objects for the platform
/// administrators.
#[test]
fn the_rancher_policy_has_the_three_egress_rules() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let documents = yaml_documents(
        &root.join("deploy/site-profiles/rancher-kyverno/manifests/kyverno-policy.yaml"),
    );
    let rules = documents[0]["spec"]["rules"].as_array().unwrap();
    let rule = |name: &str| {
        rules
            .iter()
            .find(|rule| rule["name"] == name)
            .unwrap_or_else(|| panic!("no rule {name}"))
    };
    for name in [
        "task-pods-add-only-net-admin-in-egress-init",
        "task-pods-carry-the-egress-filter",
    ] {
        let text = rule(name).to_string();
        assert!(text.contains("narsor-task-egress"), "{name}: {text}");
    }
    assert!(rule("task-pods-add-only-net-admin-in-egress-init")
        .to_string()
        .contains("initImage"));
    assert!(rule("task-pods-carry-the-egress-filter")
        .to_string()
        .contains("required"));

    let site = rule("site-objects-change-only-by-platform-administrators");
    let mut protected: Vec<(String, String)> = site["match"]["any"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|filter| {
            let resources = &filter["resources"];
            assert_eq!(
                resources["operations"],
                serde_json::json!(["CREATE", "UPDATE", "DELETE"])
            );
            let kinds = resources["kinds"].as_array().unwrap().clone();
            let names = resources["names"].as_array().unwrap().clone();
            kinds.into_iter().flat_map(move |kind| {
                names.clone().into_iter().map(move |name| {
                    (
                        kind.as_str().unwrap().to_string(),
                        name.as_str().unwrap().to_string(),
                    )
                })
            })
        })
        .collect();
    protected.sort();
    assert_eq!(
        protected,
        [
            ("ConfigMap", "narsor-task-egress"),
            ("NetworkPolicy", "narsor-site-task-egress"),
            ("kyverno.io/v1/Policy", "narsor-cluster-contract"),
        ]
        .map(|(kind, name)| (kind.to_string(), name.to_string()))
    );
}
