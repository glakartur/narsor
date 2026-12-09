//! The Kubernetes manifests carry the runner contract variable by its exact
//! name: the controller forwards only it to runner Pods, and the admission
//! policy lets only it through (U5). A rename that misses one of them stops
//! runners from receiving `runner.agent_args` without any error.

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
fn the_manifests_name_the_runner_variable_exactly_and_never_a_prefix() {
    for name in ["admission-policy.yaml", "controller.yaml"] {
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

    // The policy's allowlist holds that one variable and nothing else.
    let policy = manifest("admission-policy.yaml");
    assert!(
        narsor_words(&policy)
            .iter()
            .all(|word| *word == AGENT_ARGS_ENV),
        "{:?}",
        narsor_words(&policy)
    );
    assert!(!policy.contains("NARSOR_*") && !policy.contains("startsWith('NARSOR"));
}

/// The `ValidatingAdmissionPolicy` and `ValidatingAdmissionPolicyBinding`
/// documents of a YAML file, in their order.
fn admission_documents(path: &std::path::Path) -> Vec<serde_json::Value> {
    let text =
        std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_yaml::Deserializer::from_str(&text)
        .map(|document| {
            let value: serde_yaml::Value = serde::Deserialize::deserialize(document)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            serde_json::to_value(value).unwrap()
        })
        .filter(|document| {
            document["kind"] == "ValidatingAdmissionPolicy"
                || document["kind"] == "ValidatingAdmissionPolicyBinding"
        })
        .collect()
}

/// The platform chart installs exactly the reference policies and shared
/// bindings that the Kubernetes adapter tests check, so the two cannot
/// drift; the chart file is plain YAML that Helm passes through unchanged.
#[test]
fn the_platform_chart_carries_the_reference_admission_policies() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let chart = root.join("deploy/helm/narsor-platform/templates/admission-policies.yaml");
    let reference = admission_documents(&root.join("deploy/kubernetes/admission-policy.yaml"));
    assert_eq!(reference.len(), 6, "three policies and three bindings");
    assert_eq!(admission_documents(&chart), reference);
    assert!(!std::fs::read_to_string(&chart).unwrap().contains("{{"));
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
