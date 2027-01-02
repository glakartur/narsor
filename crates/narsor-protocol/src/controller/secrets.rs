//! The owner's secrets: `PUT` and `DELETE /control/v1/secrets/{runtime}/{name}`
//! and `GET /control/v1/secrets`; and the requests that the server hands
//! to its controller: `POST /controller/v1/secret-requests/claim` and
//! `POST /controller/v1/secret-requests/{id}/result`.
//!
//! A value travels in one direction only: from the owner to the server, and
//! from the server to the controller that stores it. It is never answered
//! back. [`SecretValue`] carries it and prints as `<redacted>`.

use serde::{Deserialize, Serialize};

/// The largest secret value, in bytes, after the one trailing newline is
/// removed. A certificate chain or a kubeconfig fits; a value cannot fill
/// the task Secret on its own (Kubernetes allows 1 MiB for a whole Secret).
pub const MAX_SECRET_VALUE_BYTES: usize = 256 * 1024;

/// The `code` of the `409` when no controller reported how it runs tasks,
/// so the server cannot choose the store.
pub const CONTROLLER_UNAVAILABLE: &str = "controller_unavailable";
/// The `code` of the `504` when the controller did not answer in time.
pub const SECRET_REQUEST_TIMED_OUT: &str = "secret_request_timed_out";
/// The `code` of the `400` for a body, runtime or name that the server
/// cannot take. The message never quotes the body.
pub const INVALID_SECRET_REQUEST: &str = "invalid_secret_request";
/// The `code` of the `409` when the store refused the write; the body has
/// a `kubectl` field with the command that stores the key by hand.
pub const SECRET_REFUSED: &str = "secret_refused";
/// The `code` of the `502` when the store failed for another reason.
pub const SECRET_STORE_FAILED: &str = "secret_store_failed";

/// A secret value. It serialises as a plain JSON string; its `Debug` prints
/// `<redacted>` and it has no `Display`, so a log line, an error or a
/// `{:?}` of a request that carries it never shows it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretValue(String);

impl SecretValue {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The value, for the one place that stores it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Who reads a secret: the tasks (`runner`) or the automation scripts
/// (`automation`). Each has its own store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecretRuntime {
    Runner,
    Automation,
}

impl SecretRuntime {
    pub const ALL: [SecretRuntime; 2] = [SecretRuntime::Runner, SecretRuntime::Automation];

    /// The word in the route and on the command line.
    pub fn as_str(self) -> &'static str {
        match self {
            SecretRuntime::Runner => "runner",
            SecretRuntime::Automation => "automation",
        }
    }

    /// The runtime named `word`, or `None`.
    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|runtime| runtime.as_str() == word)
    }
}

/// The body of `PUT /control/v1/secrets/{runtime}/{name}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetSecretRequest {
    pub value: SecretValue,
}

/// The answer to a stored or removed value: where it is kept. It has no
/// value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretChangeView {
    pub runtime: SecretRuntime,
    pub name: String,
    /// A label of the store for a person, for example
    /// `Secret team/narsor-task-secrets`.
    pub store: String,
}

/// Which kind of backend keeps the secrets of the instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecretBackend {
    /// The controller writes keys of namespace Secrets.
    Kubernetes,
    /// The controller's token store and the server's automations directory.
    Local,
}

/// One store of the instance, as `GET /control/v1/secrets` sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretStoreView {
    pub runtime: SecretRuntime,
    /// A label of the store for a person.
    pub store: String,
    /// Why the names of this store are not known (for example the
    /// controller's right to patch the Secret is off). `None` when they are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// One name that a store holds a value for.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct StoredSecretName {
    pub runtime: SecretRuntime,
    pub name: String,
}

/// `GET /control/v1/secrets`: the names that the stores hold, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretsView {
    pub backend: SecretBackend,
    /// One entry per runtime.
    pub stores: Vec<SecretStoreView>,
    /// The stored names, by runtime and then by name.
    pub stored: Vec<StoredSecretName>,
}

/// The body of the `409 secret_refused`: the store refused the write, and
/// nothing was stored. `kubectl` holds the commands that store the key by
/// hand; it names the namespace, the Secret and the key, and never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretRefusedResponse {
    pub code: String,
    pub message: String,
    pub reason: SecretRefusal,
    pub kubectl: String,
}

/// One operation that the server hands to its controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SecretOp {
    Set {
        runtime: SecretRuntime,
        name: String,
        value: SecretValue,
    },
    Remove {
        runtime: SecretRuntime,
        name: String,
    },
    /// The names that the controller's stores hold.
    List,
}

/// One claimed request: an id for its result, and the operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretRequest {
    pub id: String,
    #[serde(flatten)]
    pub op: SecretOp,
}

/// `POST /controller/v1/secret-requests/claim` response: the requests the
/// controller now answers, in the order it should do them. Each is
/// delivered once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimSecretRequestsResponse {
    pub requests: Vec<SecretRequest>,
}

/// Why a store refused a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecretRefusal {
    /// The controller has no right to write the Secret (RBAC).
    Permission,
    /// An admission policy of the cluster refused the write.
    Admission,
    /// The API server found the write invalid (for example an immutable
    /// Secret).
    Invalid,
}

impl SecretRefusal {
    /// What happened, for a person.
    pub fn explanation(self) -> &'static str {
        match self {
            SecretRefusal::Permission => {
                "the controller has no right to write the Secret (the platform administrator \
                 may have turned this right off)"
            }
            SecretRefusal::Admission => "an admission policy of the cluster refused the write",
            SecretRefusal::Invalid => {
                "the Kubernetes API found the write invalid (for example, the Secret is immutable)"
            }
        }
    }
}

/// The names that one store holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretListing {
    /// A label of the store for a person.
    pub store: String,
    pub names: Vec<String>,
    /// Why the names are not known; `names` is then empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// `POST /controller/v1/secret-requests/{id}/result`: what the controller
/// did. It never carries a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SecretOutcome {
    Stored {
        store: String,
    },
    /// Also when there was nothing to remove.
    Removed {
        store: String,
    },
    Listed {
        runner: SecretListing,
        /// `None` from a local controller: the server keeps the automation
        /// secrets of a local backend itself.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        automation: Option<SecretListing>,
    },
    /// The store refused the write, and nothing changed.
    Refused {
        reason: SecretRefusal,
        kubectl: String,
    },
    /// The store failed for another reason.
    Failed {
        message: String,
    },
    /// A kind this build does not know.
    #[serde(other)]
    Unrecognized,
}
