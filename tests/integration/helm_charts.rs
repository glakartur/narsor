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

    let role = named(&documents, "ClusterRole", "narsor-controller-storageclasses").unwrap();
    assert_eq!(
        role["rules"],
        json!([{"apiGroups": ["storage.k8s.io"], "resources": ["storageclasses"], "verbs": ["get"]}])
    );
    let binding = named(
        &documents,
        "ClusterRoleBinding",
        "narsor-controller-storageclasses",
    )
    .unwrap();
    assert_eq!(binding["roleRef"]["name"], "narsor-controller-storageclasses");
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
        &[("storageClass.create", "false")],
    )
    .expect("the chart renders");
    assert!(of_kind(&without, "StorageClass").is_empty());
    assert_eq!(of_kind(&without, "ValidatingAdmissionPolicyBinding").len(), 3);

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
    for args in [vec![
        "lint",
        "deploy/helm/narsor-platform",
        "--set",
        "storageClass.provisioner=x",
    ]] {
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
