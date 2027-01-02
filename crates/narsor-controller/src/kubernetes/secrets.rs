//! The owner's secrets in the cluster: one key of the task Secret
//! (`task_secret` of the backend configuration) for the tasks, one key of
//! [`SECRETS`] for the automations.
//!
//! The controller's Role lets it `patch` only these two Secrets, by name,
//! and `create` Secrets; it has no right to read, list or watch one. So
//! every operation is a JSON merge patch:
//!
//! | operation | patch | a missing Secret |
//! | --- | --- | --- |
//! | set | `{"data": {"<name>": "<base64>"}}` | created, `Opaque`, with the one key |
//! | remove | `{"data": {"<name>": null}}` | nothing to remove |
//! | list | `{}` | no names |
//!
//! A patch answers with the whole Secret, values included: the answer is
//! reduced to its key names at once and dropped. No value is logged, kept
//! or returned. A refusal of the API server is reported with a fixed text
//! and the `kubectl` command that stores the key by hand, never with the
//! API's message, which an admission webhook may have built from the
//! request.

use base64::Engine as _;
use serde_json::{json, Map, Value};

use narsor_protocol::controller::{
    SecretListing, SecretOp, SecretOutcome, SecretRefusal, SecretRuntime, SecretValue,
};

use super::automation_worker::SECRETS;
use super::client::{KubeClient, StatusCode};
use super::manifest::{COMPONENT_LABEL, MANAGED_BY};

/// The component label of a Secret the controller creates for the owner's
/// values.
pub const COMPONENT: &str = "owner-secrets";

/// Does `op` on the Secret of its runtime: `task_secret` for the tasks,
/// [`SECRETS`] for the automations.
pub async fn run(client: &KubeClient, task_secret: &str, op: SecretOp) -> SecretOutcome {
    let store = |runtime| Store {
        client,
        secret: match runtime {
            SecretRuntime::Runner => task_secret,
            SecretRuntime::Automation => SECRETS,
        },
    };
    match op {
        SecretOp::Set {
            runtime,
            name,
            value,
        } => store(runtime).set(&name, value).await,
        SecretOp::Remove { runtime, name } => store(runtime).remove(&name).await,
        SecretOp::List => SecretOutcome::Listed {
            runner: store(SecretRuntime::Runner).list().await,
            automation: Some(store(SecretRuntime::Automation).list().await),
        },
    }
}

/// One Secret of the namespace.
struct Store<'a> {
    client: &'a KubeClient,
    secret: &'a str,
}

/// What an answer of the API server was, with the Secret reduced to its
/// key names.
enum Answer {
    /// The Secret as it is now: its key names.
    Done(Vec<String>),
    NotFound,
    Conflict,
    Refused(SecretRefusal),
    Failed(String),
}

impl Store<'_> {
    fn label(&self) -> String {
        format!("Secret {}/{}", self.client.namespace(), self.secret)
    }

    fn path(&self, name: Option<&str>) -> String {
        self.client.core_path("secrets", name)
    }

    async fn set(&self, name: &str, value: SecretValue) -> SecretOutcome {
        let encoded = base64::engine::general_purpose::STANDARD.encode(value.expose());
        drop(value);
        let patch = json!({ "data": { name: encoded } });
        let mut answer = self.patch(&patch).await;
        if matches!(answer, Answer::NotFound) {
            answer = self.create(name, &patch).await;
            if matches!(answer, Answer::Conflict) {
                // Made by someone else meanwhile: patch it once more.
                answer = self.patch(&patch).await;
            }
        }
        drop(patch);
        match answer {
            Answer::Done(_) => SecretOutcome::Stored {
                store: self.label(),
            },
            answer => self.unfinished(answer, self.set_commands(name)),
        }
    }

    async fn remove(&self, name: &str) -> SecretOutcome {
        match self.patch(&json!({ "data": { name: null } })).await {
            Answer::Done(_) | Answer::NotFound => SecretOutcome::Removed {
                store: self.label(),
            },
            answer => self.unfinished(answer, self.remove_command(name)),
        }
    }

    async fn list(&self) -> SecretListing {
        let (names, problem) = match self.patch(&json!({})).await {
            Answer::Done(names) => (names, None),
            Answer::NotFound => (Vec::new(), None),
            Answer::Refused(reason) => (Vec::new(), Some(reason.explanation().to_string())),
            Answer::Conflict => (Vec::new(), Some(failed_text(StatusCode::CONFLICT))),
            Answer::Failed(message) => (Vec::new(), Some(message)),
        };
        SecretListing {
            store: self.label(),
            names,
            problem,
        }
    }

    /// A merge patch of the Secret.
    async fn patch(&self, patch: &Value) -> Answer {
        match self
            .client
            .merge_patch(&self.path(Some(self.secret)), patch)
            .await
        {
            Ok((status, body)) => answer_of(status, body),
            Err(error) => Answer::Failed(error.to_string()),
        }
    }

    /// Creates the Secret with the `data` of `patch`: `Opaque`, not
    /// immutable, with no owner reference (the garbage collector would
    /// delete it with its owner).
    async fn create(&self, name: &str, patch: &Value) -> Answer {
        let object = json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "type": "Opaque",
            "metadata": {
                "name": self.secret,
                "namespace": self.client.namespace(),
                "labels": { MANAGED_BY.0: MANAGED_BY.1, COMPONENT_LABEL: COMPONENT },
            },
            "data": { name: patch["data"][name].clone() },
        });
        match self.client.post_answer(&self.path(None), &object).await {
            Ok((status, body)) => answer_of(status, body),
            Err(error) => Answer::Failed(error.to_string()),
        }
    }

    /// The outcome of a write that did not happen.
    fn unfinished(&self, answer: Answer, kubectl: String) -> SecretOutcome {
        match answer {
            Answer::Refused(reason) => SecretOutcome::Refused { reason, kubectl },
            Answer::Failed(message) => SecretOutcome::Failed { message },
            Answer::Conflict => SecretOutcome::Failed {
                message: failed_text(StatusCode::CONFLICT),
            },
            Answer::Done(_) | Answer::NotFound => SecretOutcome::Failed {
                message: "the Kubernetes API gave an unexpected answer".into(),
            },
        }
    }

    /// The commands that store `name` by hand, with the value on stdin so
    /// that it stays off the command line and the disk.
    fn set_commands(&self, name: &str) -> String {
        let (namespace, secret) = (self.client.namespace(), self.secret);
        format!(
            "kubectl -n {namespace} patch secret {secret} --type merge --patch-file /dev/stdin\n\
             (stdin holds {{\"stringData\": {{\"{name}\": \"<value>\"}}}}), or, when the Secret \
             does not exist:\n\
             kubectl -n {namespace} create secret generic {secret} --from-file={name}=/dev/stdin\n\
             (stdin holds the value)"
        )
    }

    fn remove_command(&self, name: &str) -> String {
        let (namespace, secret) = (self.client.namespace(), self.secret);
        format!(
            "kubectl -n {namespace} patch secret {secret} --type json \
             -p '[{{\"op\":\"remove\",\"path\":\"/data/{name}\"}}]'"
        )
    }
}

/// Reads an answer of the API server. The Secret in a successful answer is
/// reduced to its key names; the text of a refusal decides only its reason.
fn answer_of(status: StatusCode, body: Value) -> Answer {
    if status.is_success() {
        return Answer::Done(key_names(body));
    }
    match status {
        StatusCode::NOT_FOUND => Answer::NotFound,
        StatusCode::CONFLICT => Answer::Conflict,
        StatusCode::FORBIDDEN => {
            let message = body.get("message").and_then(Value::as_str).unwrap_or("");
            if message.contains("cannot patch") || message.contains("cannot create") {
                Answer::Refused(SecretRefusal::Permission)
            } else {
                Answer::Refused(SecretRefusal::Admission)
            }
        }
        StatusCode::UNPROCESSABLE_ENTITY => Answer::Refused(SecretRefusal::Invalid),
        status => Answer::Failed(failed_text(status)),
    }
}

fn failed_text(status: StatusCode) -> String {
    format!("the Kubernetes API answered HTTP {status}")
}

/// The key names of a Secret, sorted; its values are dropped with it.
fn key_names(secret: Value) -> Vec<String> {
    let Value::Object(mut secret) = secret else {
        return Vec::new();
    };
    let data = match secret.remove("data") {
        Some(Value::Object(data)) => data,
        _ => Map::new(),
    };
    let mut names: Vec<String> = data.into_iter().map(|(name, _)| name).collect();
    names.sort();
    names
}
