//! The published image of each runtime (`/control/v1/task-image` and
//! `/control/v1/automation-image`; the controllers read the runner's at
//! `/controller/v1/task-image`): the record a client publishes after a build,
//! the image capability a controller reports in its heartbeat, and the
//! publication target the server derives from that report.
//!
//! The record is input from a remote party for whoever reads it (the server
//! on `PUT`, a controller before it runs the image). Its syntax rules live
//! in one function, `narsor_model::domain::task_image_record::record_problems`,
//! which reuses the image and secret rules of the runtime files.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// One of the two runtimes of an instance: who runs in its image, gets its
/// secrets and its host files. Each has its own definition file, local
/// state and published record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeKind {
    /// Tasks: the agents and the scripts of workflow steps.
    Runner,
    /// The automation worker: every automation script.
    Automation,
}

impl RuntimeKind {
    pub const ALL: [Self; 2] = [Self::Runner, Self::Automation];

    /// The stable text form, `runner` or `automation`: the wire value and
    /// the value of `--runtime`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Runner => "runner",
            Self::Automation => "automation",
        }
    }

    /// The name of the runtime for a person and the stem of its definition
    /// file: `runtime-runner` or `runtime-automation`.
    pub fn definition_name(self) -> &'static str {
        match self {
            Self::Runner => "runtime-runner",
            Self::Automation => "runtime-automation",
        }
    }

    /// The owner route of the runtime's published record. Each runtime has
    /// its own path: an older server answers `404` for the automations'
    /// instead of storing their image as the runner's.
    pub fn control_route(self) -> &'static str {
        match self {
            Self::Runner => "/control/v1/task-image",
            Self::Automation => "/control/v1/automation-image",
        }
    }
}

impl fmt::Display for RuntimeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RuntimeKind {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == text)
            .ok_or_else(|| format!("'{text}' is not a runtime: use 'runner' or 'automation'"))
    }
}

/// The only format of [`TaskImageRecord`] this build reads and writes.
pub const TASK_IMAGE_RECORD_VERSION: u32 = 1;

/// The error code of a `PUT` of a record ([`RuntimeKind::control_route`]) whose
/// `expected_generation` is not the generation of the stored record.
pub const TASK_IMAGE_GENERATION_CONFLICT_CODE: &str = "task_image_generation_conflict";

/// The error code of a `PUT` whose record is refused by the validation.
pub const TASK_IMAGE_INVALID_CODE: &str = "task_image_invalid";

/// The task image as a build produced it: what a client publishes and what
/// the controllers run. Unknown fields are refused, and a record with a
/// `version` other than [`TASK_IMAGE_RECORD_VERSION`] is refused by the
/// validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskImageRecord {
    /// The format of the record; [`TASK_IMAGE_RECORD_VERSION`].
    pub version: u32,
    /// The built image.
    pub image: TaskImageReference,
    /// The task user the image was built for (its `/etc/passwd` entry).
    pub user: ImageUser,
    /// The base image the build started from.
    pub base: TaskImageBase,
    /// Tool images by tool name, each a `repository@sha256:…` digest
    /// reference. Only in a record that an older version stored: a
    /// publication with it is refused, and no new task uses it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, String>,
    /// Token store entries every task of the image receives. Only in a record
    /// that an older version stored: a publication with it is refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<TaskImageSecret>,
    /// The installed components, in installation order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<TaskImageComponentRecord>,
    /// The hash of the definition the image was built from, 64 lower-case
    /// hex digits.
    pub definition_hash: String,
}

/// A stored [`TaskImageRecord`] with what the server adds when it accepts
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedTaskImage {
    /// Assigned by the server; one higher with every publication. A
    /// publication names the generation it was based on
    /// ([`PublishTaskImageRequest::expected_generation`]).
    pub generation: u64,
    /// When the server accepted the record.
    pub published_at: DateTime<Utc>,
    /// The record as published.
    pub record: TaskImageRecord,
}

/// `PUT` of a runtime's record: publish it. The server refuses it
/// with [`TASK_IMAGE_GENERATION_CONFLICT_CODE`] when the stored record's
/// generation is not `expected_generation` (`None`: no record is stored
/// yet), so a build based on an older record never replaces a newer one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishTaskImageRequest {
    /// The generation of the record the build compared against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_generation: Option<u64>,
    /// The record to publish.
    pub record: TaskImageRecord,
}

/// `GET` of a runtime's record: the published record and where a new build
/// must go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskImageStatus {
    /// The published record; `None` before the first publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<PublishedTaskImage>,
    /// What the controller of the instance can run; `None` while no
    /// controller has reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ImageCapability>,
    /// Whether the Docker daemon of that controller answers, as its last
    /// heartbeat said; `None` when it did not say (see
    /// [`docker_does_not_answer`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker_answers: Option<bool>,
}

/// Whether a reported Docker state means that the controller's Docker
/// daemon does not answer. Only an explicit `false` does: a controller
/// that reports nothing (an older one, the process mode, Kubernetes)
/// never makes a task wait for Docker and never refuses a build. The
/// server's hold and every client's build refusal read the state through
/// this one rule.
pub fn docker_does_not_answer(docker_answers: Option<bool>) -> bool {
    docker_answers == Some(false)
}

/// The built image: a pushed image by digest, or an image that exists only
/// in one Docker daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TaskImageReference {
    /// `repository@sha256:<64 hex>` in a registry.
    Registry {
        /// The digest reference.
        reference: String,
    },
    /// `sha256:<64 hex>`, the image id in the Docker daemon `daemon_id`.
    Local {
        /// The image id.
        id: String,
        /// The id of the Docker daemon that holds the image
        /// (`docker info`).
        daemon_id: String,
    },
    /// A kind from a newer client; the validation refuses it.
    #[serde(other)]
    Unrecognized,
}

impl TaskImageReference {
    /// The text `docker` reads: the digest reference or the local image id;
    /// `None` for a kind this version does not know.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Registry { reference } => Some(reference),
            Self::Local { id, .. } => Some(id),
            Self::Unrecognized => None,
        }
    }
}

/// The base image of a build: the reference as the definition names it and
/// the digest it resolved to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskImageBase {
    /// The reference as the definition writes it (a tag or a digest).
    pub reference: String,
    /// `sha256:<64 hex>`; `None` when the build could not read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

/// One token store entry and how the runner receives it: exactly one of
/// `env` and `file`, as `component.yaml` writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskImageSecret {
    /// The token store entry.
    pub name: String,
    /// Deliver as this environment variable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// Deliver as this file, relative to the private HOME.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

/// `gitlab-token (env GITLAB_TOKEN)`: the name and the delivery, for a
/// person.
impl fmt::Display for TaskImageSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)?;
        if let Some(env) = &self.env {
            write!(f, " (env {env})")?;
        }
        if let Some(file) = &self.file {
            write!(f, " (file ~/{file})")?;
        }
        Ok(())
    }
}

/// One installed component of the published image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskImageComponentRecord {
    /// The component name, `[a-z0-9][a-z0-9-]*`, or `<prefix>/<name>` for a
    /// component of a catalog set.
    pub name: String,
    /// What the `version` script printed at the build, trimmed; `None`
    /// without a script or when it gave no version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// `sha256:<64 hex>` of the component's script texts (install and
    /// version), so a check sees a changed script.
    pub script_hash: String,
    /// Token store entries the component needs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<TaskImageSecret>,
    /// Host configuration copied into the private HOME. Only a
    /// [`TaskImageReference::Local`] image may carry it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub home: Vec<TaskImageHomeSource>,
}

/// Host configuration copied into the task's private HOME.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskImageHomeSource {
    /// An absolute host path, or one that starts with `~`.
    pub from: String,
    /// The target, relative to the private HOME.
    pub to: String,
}

/// The secrets and host files a task runs with, to compare with those of
/// the published record ([`Self::is_outdated`]): the image reference alone
/// does not show a change of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskImageAccess {
    /// The secrets the task gets because the image declares them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<TaskImageSecret>,
    /// Every other secret of the task: of its profile, or of a task whose
    /// environment does not say where a secret comes from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_secrets: Vec<TaskImageSecret>,
    /// The host files copied into its HOME.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub home: Vec<TaskImageHomeSource>,
}

impl TaskImageAccess {
    /// Whether a task started from `record` would get other secrets or host
    /// files because of the image. A secret of the profile never makes a
    /// difference, also when a component declares the same one.
    pub fn is_outdated(&self, record: &TaskImageRecord) -> bool {
        let published: Vec<&TaskImageSecret> = record
            .secrets
            .iter()
            .chain(record.components.iter().flat_map(|c| &c.secrets))
            .collect();
        let home: Vec<&TaskImageHomeSource> =
            record.components.iter().flat_map(|c| &c.home).collect();
        let lost = self.secrets.iter().any(|own| !published.contains(&own));
        let gained = published
            .iter()
            .any(|new| !self.secrets.contains(new) && !self.other_secrets.contains(new));
        let same_home = self.home.iter().all(|own| home.contains(&own))
            && home.iter().all(|new| self.home.contains(new));
        lost || gained || !same_home
    }
}

/// What image a controller can run, from its heartbeat. The server keeps
/// the last report and returns it to clients as the publication target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImageCapability {
    /// Process mode: tasks run without an image; nothing is built or
    /// published.
    None,
    /// The local Docker mode: a client on the same daemon publishes a local
    /// image id; a client on another daemon pushes to a registry.
    Docker {
        /// The id of the controller's Docker daemon (`docker info`).
        daemon_id: String,
        /// The user the controller runs tasks as.
        user: ImageUser,
    },
    /// Kubernetes: the image must be pushed and published by digest.
    Registry {
        /// The Pod's `run_as_user:run_as_group`.
        user: ImageUser,
    },
    /// A kind from a newer controller.
    #[serde(other)]
    Unrecognized,
}

impl ImageCapability {
    /// The user tasks run as, for a controller that runs task images;
    /// `None` for process mode and for a kind this version does not know.
    pub fn image_user(&self) -> Option<ImageUser> {
        match self {
            Self::Docker { user, .. } | Self::Registry { user } => Some(*user),
            Self::None | Self::Unrecognized => None,
        }
    }
}

/// The longest Docker daemon id a heartbeat or a record may carry.
const DAEMON_ID_MAX: usize = 128;

/// Why `daemon_id` is not shaped like the id `docker info` prints (letters,
/// digits, `:`, `-` and `_`, at most 128 characters), or `None`.
pub fn daemon_id_problem(daemon_id: &str) -> Option<String> {
    let valid = !daemon_id.is_empty()
        && daemon_id.len() <= DAEMON_ID_MAX
        && daemon_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_'));
    (!valid).then(|| {
        format!("a Docker daemon id must be 1 to {DAEMON_ID_MAX} letters, digits, ':', '-' or '_'")
    })
}

/// A numeric task user, written `uid:gid`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ImageUser {
    pub uid: u32,
    pub gid: u32,
}

impl ImageUser {
    /// Parses `uid:gid`, both decimal numbers.
    pub fn parse(text: &str) -> Result<Self, String> {
        let invalid = || format!("user '{text}' must be 'uid:gid', two decimal numbers");
        let (uid, gid) = text.split_once(':').ok_or_else(invalid)?;
        let number = |part: &str| {
            if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(invalid());
            }
            part.parse::<u32>().map_err(|_| invalid())
        };
        Ok(Self {
            uid: number(uid)?,
            gid: number(gid)?,
        })
    }
}

impl TryFrom<String> for ImageUser {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<ImageUser> for String {
    fn from(value: ImageUser) -> Self {
        value.to_string()
    }
}

impl fmt::Display for ImageUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.uid, self.gid)
    }
}

/// Why `reference` carries credentials (`user:password@registry/…`), if it
/// does. A registry reference or prefix is stored, shown and handed to
/// `docker`; a login inside it would leak to all of them. The only `@` a
/// reference may hold is the one before its `sha256:` digest.
pub fn reference_credentials_problem(reference: &str) -> Option<String> {
    let credentials = match reference.split_once('@') {
        None => false,
        Some((_, rest)) => !rest.starts_with("sha256:") || rest.contains('@'),
    };
    credentials.then(|| {
        "the image reference must not carry credentials ('user:password@'); \
         sign in with 'docker login' instead"
            .to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn record_json() -> serde_json::Value {
        serde_json::json!({
            "version": 1,
            "image": { "kind": "registry", "reference": format!("ghcr.io/acme/task@{DIGEST}") },
            "user": "1000:1000",
            "base": { "reference": "debian:trixie-slim", "digest": DIGEST },
            "tools": { "gh": format!("ghcr.io/narsor/tools/gh@{DIGEST}") },
            "secrets": [{ "name": "db", "env": "DB_PASSWORD" }],
            "components": [{ "name": "glab", "version": "1.52.0", "script_hash": DIGEST }],
            "definition_hash": "ab".repeat(32),
        })
    }

    #[test]
    fn a_publish_request_round_trips_and_refuses_unknown_fields() {
        let body = serde_json::json!({ "expected_generation": 3, "record": record_json() });
        let request: PublishTaskImageRequest = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(request.expected_generation, Some(3));
        assert_eq!(
            request.record.user,
            ImageUser {
                uid: 1000,
                gid: 1000
            }
        );
        assert_eq!(serde_json::to_value(&request).unwrap(), body);

        let mut extra_top = body.clone();
        extra_top["force"] = true.into();
        let mut extra_record = body.clone();
        extra_record["record"]["bundle"] = "x".into();
        let mut extra_component = body;
        extra_component["record"]["components"][0]["built"] = "x".into();
        for refused in [extra_top, extra_record, extra_component] {
            let error = serde_json::from_value::<PublishTaskImageRequest>(refused).unwrap_err();
            assert!(error.to_string().contains("unknown field"), "{error}");
        }
    }

    #[test]
    fn capabilities_round_trip_and_a_newer_kind_reads_as_unrecognized() {
        let docker = ImageCapability::Docker {
            daemon_id: "ABCD:EFGH".into(),
            user: ImageUser {
                uid: 1000,
                gid: 100,
            },
        };
        let json = serde_json::to_value(&docker).unwrap();
        assert_eq!(
            json,
            serde_json::json!({ "kind": "docker", "daemon_id": "ABCD:EFGH", "user": "1000:100" })
        );
        assert_eq!(
            serde_json::from_value::<ImageCapability>(json).unwrap(),
            docker
        );

        let newer = serde_json::json!({ "kind": "wasm", "runtime": "x" });
        assert_eq!(
            serde_json::from_value::<ImageCapability>(newer).unwrap(),
            ImageCapability::Unrecognized
        );
        let newer_image = serde_json::json!({ "kind": "oci_layout" });
        assert_eq!(
            serde_json::from_value::<TaskImageReference>(newer_image).unwrap(),
            TaskImageReference::Unrecognized
        );
    }

    #[test]
    fn a_user_must_be_two_decimal_numbers() {
        for refused in [
            "1000",
            "1000:",
            ":1000",
            "a:b",
            "-1:0",
            "1000:1000:1",
            "99999999999:0",
        ] {
            assert!(ImageUser::parse(refused).is_err(), "{refused}");
        }
        assert_eq!(ImageUser::parse("0:0").unwrap().to_string(), "0:0");
    }

    #[test]
    fn a_reference_with_credentials_is_refused() {
        for (reference, refused) in [
            ("user:pass@ghcr.io/acme/task", true),
            (&*format!("user:pass@ghcr.io/acme/task@{DIGEST}"), true),
            ("token@registry.example:5000/task:1", true),
            (&*format!("ghcr.io/acme/task@{DIGEST}"), false),
            ("registry.example:5000/acme", false),
        ] {
            assert_eq!(
                reference_credentials_problem(reference).is_some(),
                refused,
                "{reference}"
            );
        }
    }
}
