//! The owner's secrets on Kubernetes: the controller writes one key of the
//! task Secret or of `narsor-observer-secrets` with a JSON merge patch, and
//! never reads a Secret. Run against the in-memory cluster.

use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine as _;
use serde_json::{json, Value};

use crate::kubernetes_support::{MockCluster, DELETE_CLASS, NAMESPACE};
use narsor_controller::kubernetes::manifest::KubernetesBackendConfig;
use narsor_controller::kubernetes::KubernetesBackend;
use narsor_controller_runtime::backend::ExecutionBackend;
use narsor_protocol::controller::{
    SecretListing, SecretOp, SecretOutcome, SecretRefusal, SecretRuntime, SecretValue,
};

const MARKER: &str = "MARKER-1f2e";

struct Cluster {
    cluster: Arc<MockCluster>,
    backend: KubernetesBackend,
    dir: PathBuf,
}

impl Cluster {
    fn new() -> Self {
        Self::with(KubernetesBackendConfig::new(DELETE_CLASS))
    }

    fn with(config: KubernetesBackendConfig) -> Self {
        let dir = std::env::temp_dir().join(format!("narsor-k8s-secrets-{}", uuid::Uuid::new_v4()));
        let cluster = MockCluster::start(&dir, dir.join("never-run"), false);
        let backend = cluster.backend(config);
        Self {
            cluster,
            backend,
            dir,
        }
    }

    async fn set(&self, runtime: SecretRuntime, name: &str, value: &str) -> SecretOutcome {
        self.backend
            .secret(SecretOp::Set {
                runtime,
                name: name.into(),
                value: SecretValue::new(value),
            })
            .await
    }

    async fn remove(&self, name: &str) -> SecretOutcome {
        self.backend
            .secret(SecretOp::Remove {
                runtime: SecretRuntime::Runner,
                name: name.into(),
            })
            .await
    }

    /// The methods of every request on Secrets.
    fn secret_methods(&self) -> Vec<String> {
        self.cluster
            .requests()
            .into_iter()
            .filter(|request| request.path.contains("/secrets"))
            .map(|request| request.method)
            .collect()
    }
}

impl Drop for Cluster {
    fn drop(&mut self) {
        self.cluster.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn encoded(value: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(value)
}

fn task_secret_label() -> String {
    format!("Secret {NAMESPACE}/narsor-task-secrets")
}

#[tokio::test]
async fn a_runner_secret_is_one_merge_patch_on_the_task_secret() {
    let cluster = Cluster::new();
    cluster
        .cluster
        .seed_secret_data("narsor-task-secrets", json!({ "other": encoded("kept") }));

    let outcome = cluster
        .set(SecretRuntime::Runner, "gitlab-token", "glpat-1")
        .await;

    assert_eq!(
        outcome,
        SecretOutcome::Stored {
            store: task_secret_label()
        }
    );
    let patches = cluster.cluster.patches();
    assert_eq!(patches.len(), 1);
    assert_eq!(
        patches[0].path,
        format!("/api/v1/namespaces/{NAMESPACE}/secrets/narsor-task-secrets")
    );
    assert_eq!(patches[0].content_type, "application/merge-patch+json");
    assert_eq!(
        patches[0].body,
        json!({ "data": { "gitlab-token": encoded("glpat-1") } })
    );
    let data = &cluster.cluster.secret("narsor-task-secrets").unwrap()["data"];
    assert_eq!(data["other"], encoded("kept"));
    assert_eq!(data["gitlab-token"], encoded("glpat-1"));
    assert_eq!(cluster.secret_methods(), ["PATCH"]);
}

#[tokio::test]
async fn a_missing_secret_is_created_opaque_with_the_one_key() {
    let cluster = Cluster::new();

    let outcome = cluster.set(SecretRuntime::Runner, "gh", "ghp-1").await;

    assert!(
        matches!(outcome, SecretOutcome::Stored { .. }),
        "{outcome:?}"
    );
    let created = cluster.cluster.created_of("Secret");
    assert_eq!(created.len(), 1);
    let secret = &created[0];
    assert_eq!(secret["metadata"]["name"], "narsor-task-secrets");
    assert_eq!(secret["type"], "Opaque");
    assert_eq!(secret["immutable"], Value::Null);
    assert_eq!(secret["metadata"]["ownerReferences"], Value::Null);
    assert_eq!(secret["data"], json!({ "gh": encoded("ghp-1") }));
    assert_eq!(cluster.secret_methods(), ["PATCH", "POST"]);
}

#[tokio::test]
async fn an_automation_secret_goes_to_the_observer_secret_and_a_configured_task_secret_is_followed()
{
    let cluster = Cluster::new();
    cluster.set(SecretRuntime::Automation, "slack", "x").await;
    assert!(cluster
        .cluster
        .secret("narsor-observer-secrets")
        .is_some_and(|secret| secret["data"]["slack"] == encoded("x")));

    let mut config = KubernetesBackendConfig::new(DELETE_CLASS);
    config.task_secret = "team-secrets".into();
    let team = Cluster::with(config);
    team.cluster
        .allow_secret_patches(&["team-secrets", "narsor-observer-secrets"]);
    let outcome = team.set(SecretRuntime::Runner, "gh", "v").await;

    assert_eq!(
        outcome,
        SecretOutcome::Stored {
            store: format!("Secret {NAMESPACE}/team-secrets")
        }
    );
    assert!(team.cluster.secret("team-secrets").is_some());
}

#[tokio::test]
async fn remove_sets_the_key_to_null_and_list_reads_only_names() {
    let cluster = Cluster::new();
    let removed_from_nothing = cluster.remove("gitlab-token").await;
    cluster.cluster.seed_secret_data(
        "narsor-task-secrets",
        json!({ "a": encoded(MARKER), "b": encoded("2"), "gitlab-token": encoded("3") }),
    );

    let removed = cluster.remove("gitlab-token").await;
    let listed = cluster.backend.secret(SecretOp::List).await;

    for outcome in [removed_from_nothing, removed] {
        assert_eq!(
            outcome,
            SecretOutcome::Removed {
                store: task_secret_label()
            }
        );
    }
    let patches = cluster.cluster.patches();
    assert_eq!(patches[1].body, json!({ "data": { "gitlab-token": null } }));
    assert_eq!(
        listed,
        SecretOutcome::Listed {
            runner: SecretListing {
                store: task_secret_label(),
                names: vec!["a".into(), "b".into()],
                problem: None,
            },
            automation: Some(SecretListing {
                store: format!("Secret {NAMESPACE}/narsor-observer-secrets"),
                names: vec![],
                problem: None,
            }),
        }
    );
    assert!(patches[2..].iter().all(|patch| patch.body == json!({})));
    assert!(!format!("{listed:?}").contains(MARKER));
    assert!(cluster
        .secret_methods()
        .iter()
        .all(|method| method == "PATCH"));
}

#[tokio::test]
async fn a_refused_patch_gives_the_kubectl_command_without_the_value() {
    let cluster = Cluster::new();
    cluster.cluster.refuse_secret_patch();

    let outcome = cluster.set(SecretRuntime::Runner, "gh", MARKER).await;
    let listed = cluster.backend.secret(SecretOp::List).await;

    let SecretOutcome::Refused { reason, kubectl } = &outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(*reason, SecretRefusal::Permission);
    assert!(
        kubectl.contains(&format!("kubectl -n {NAMESPACE} ")),
        "{kubectl}"
    );
    assert!(kubectl.contains("narsor-task-secrets"), "{kubectl}");
    assert!(kubectl.contains("gh"), "{kubectl}");
    assert!(!kubectl.contains(MARKER), "{kubectl}");
    assert_eq!(
        cluster.secret_methods(),
        ["PATCH", "PATCH", "PATCH"],
        "no create follows a refused patch"
    );
    let SecretOutcome::Listed { runner, .. } = listed else {
        panic!("{listed:?}");
    };
    assert!(runner.names.is_empty());
    assert!(runner.problem.is_some());
}

#[tokio::test]
async fn an_admission_refusal_is_reported_without_the_api_text() {
    let cluster = Cluster::new();
    cluster
        .cluster
        .seed_secret_data("narsor-task-secrets", json!({}));
    cluster
        .cluster
        .refuse_secret_writes_by_admission(&format!("the value {MARKER} is not allowed"));

    let outcome = cluster.set(SecretRuntime::Runner, "gh", MARKER).await;

    assert!(
        matches!(
            outcome,
            SecretOutcome::Refused {
                reason: SecretRefusal::Admission,
                ..
            }
        ),
        "{outcome:?}"
    );
    assert!(!format!("{outcome:?}").contains(MARKER));
}
