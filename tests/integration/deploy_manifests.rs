//! The Kubernetes manifests carry the runner contract variable by its exact
//! name: the controller forwards only it to runner Pods. A rename that misses
//! the manifest stops runners from receiving `runner.agent_args` without any
//! error.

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
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            serde_json::to_value(value).unwrap()
        })
        .collect()
}

/// The controller never reads or updates a Secret — the harness profile
/// Secret included, which the user edits with `narsor-cli harness-profile
/// edit` — and no manifest keeps the removed in-Pod edit session.
#[test]
fn the_controller_can_neither_read_nor_update_a_secret() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let roles = [
        "deploy/kubernetes/controller-rbac.yaml",
        "deploy/helm/narsor-instance/templates/rbac-controller.yaml",
    ];
    for file in roles {
        let documents = yaml_documents(&root.join(file));
        let role = documents
            .iter()
            .find(|document| {
                document["kind"] == "Role" && document["metadata"]["name"] == "narsor-controller"
            })
            .unwrap_or_else(|| panic!("{file}: no Role narsor-controller"));
        for rule in role["rules"].as_array().unwrap() {
            let resources = rule["resources"].as_array().unwrap();
            if resources.iter().any(|resource| resource == "secrets") {
                assert_eq!(
                    rule["verbs"],
                    serde_json::json!(["create"]),
                    "{file}: {rule}"
                );
            }
        }
    }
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
