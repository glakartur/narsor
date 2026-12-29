//! The pinned environment a remote task runs in (R15-R22, R39, R42; KTD5);
//! its harness is only the fallback — a running task follows the live
//! default (D56).
//!
//! Everything here is shared by both sides of KTD1's boundary: the control
//! plane resolves these values once, when a task is created, and the runner
//! (U3) and the environment controller (U5) read the very same values from
//! the task's [`TaskLaunchSpec`](super::TaskLaunchSpec). The configuration
//! that *produces* them — backends, profiles, the runtime catalogue — is
//! control-plane only and lives in `narsor_engine::environment`.
//!
//! # Nothing secret, by construction
//!
//! A [`SecretReference`] names where a credential lives on the backend and
//! how the controller hands it to the tool; it never carries the value. The
//! one type that does carry a value, [`SecretValue`], deliberately has no
//! `Serialize` and a redacting `Debug`, so it cannot end up in a record, an
//! API response, an event or a log line by accident (R19, KTD4).
//!
//! # Identities are SHA-256
//!
//! [`ResolvedEnvironment::identity`] is a hash of every pinned component
//! (R21). It is persisted, compared across processes and — unlike the
//! accident checks elsewhere — is meant to resist a deliberate collision: a
//! controller's admission policy may key image and secret approval on it.
//! The hash runs over a canonical JSON rendering whose object keys are
//! sorted here rather than by whatever map type `serde_json` was built
//! with, so the value cannot drift with a dependency's feature flags.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::BackendId;
pub use narsor_protocol::controller::{EnvironmentDiff, NamedChanges, ValueChange};
use narsor_protocol::controller::{TaskImageAccess, TaskImageSecret};

/// Prefix of every SHA-256 digest this crate writes.
pub const SHA256_PREFIX: &str = "sha256:";

/// Hex characters in a SHA-256 digest.
const SHA256_HEX_LEN: usize = 64;

/// Longest image reference accepted (the OCI distribution limit on a
/// repository name is 255; a tag and a digest add at most ~200 more).
const MAX_IMAGE_REFERENCE_LEN: usize = 512;

/// Longest tag the OCI distribution spec allows.
const MAX_TAG_LEN: usize = 128;

// ---------------------------------------------------------------------------
// Canonical hashing
// ---------------------------------------------------------------------------

/// `sha256:<hex>` of `value`'s canonical JSON rendering.
///
/// Canonical means: object keys sorted bytewise at every depth, no
/// whitespace. The serializer of `serde_json` is used only for scalars, so
/// the result does not depend on `serde_json`'s `preserve_order` feature.
pub fn canonical_sha256(value: &serde_json::Value) -> String {
    let mut bytes = Vec::new();
    write_canonical(value, &mut bytes);
    let digest = Sha256::digest(&bytes);
    let mut out = String::with_capacity(SHA256_PREFIX.len() + SHA256_HEX_LEN);
    out.push_str(SHA256_PREFIX);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn write_canonical(value: &serde_json::Value, out: &mut Vec<u8>) {
    match value {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            out.push(b'{');
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                out.extend(serde_json::to_vec(key).expect("a string always serializes"));
                out.push(b':');
                write_canonical(item, out);
            }
            out.push(b'}');
        }
        serde_json::Value::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_canonical(item, out);
            }
            out.push(b']');
        }
        scalar => out.extend(serde_json::to_vec(scalar).expect("a scalar always serializes")),
    }
}

fn is_lower_hex(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

// ---------------------------------------------------------------------------
// Images
// ---------------------------------------------------------------------------

/// Why an image reference or digest was refused.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ImageError {
    /// The text is not an OCI image reference this crate accepts.
    #[error("image reference '{reference}' is invalid: {reason}")]
    InvalidReference {
        /// The reference as written.
        reference: String,
        /// What is wrong with it.
        reason: String,
    },
    /// The digest is not `sha256:` and 64 lowercase hex characters.
    #[error(
        "image digest '{0}' is invalid: expected 'sha256:' followed by 64 lowercase hex characters"
    )]
    InvalidDigest(String),
    /// The reference carries only a tag; every image must be pinned.
    #[error("image reference '{0}' has no digest; pin it as 'name@sha256:…'")]
    Unpinned(String),
}

/// A content digest of an OCI image (`sha256:<64 hex>`).
///
/// Only SHA-256 is accepted: it is what every registry serves today, and a
/// second algorithm would be a second thing an admission policy has to know.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ImageDigest(String);

impl ImageDigest {
    /// Validates and wraps `value`.
    pub fn parse(value: impl Into<String>) -> Result<Self, ImageError> {
        let value = value.into();
        let valid = value
            .strip_prefix(SHA256_PREFIX)
            .is_some_and(|hex| hex.len() == SHA256_HEX_LEN && is_lower_hex(hex));
        if valid {
            Ok(Self(value))
        } else {
            Err(ImageError::InvalidDigest(value))
        }
    }

    /// The digest as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ImageDigest {
    type Error = ImageError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl From<ImageDigest> for String {
    fn from(value: ImageDigest) -> Self {
        value.0
    }
}

impl fmt::Display for ImageDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A parsed OCI image reference: `repository[:tag][@sha256:…]`.
///
/// Stricter than what container runtimes accept, on purpose: an implicit
/// `latest` is refused (a tag or a digest must be written), so a reference
/// never silently means "whatever was pushed last"; and a leading `-` can
/// never appear, so a reference cannot be read as a command-line option by a
/// tool it is later handed to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImageReference {
    /// Registry host (optionally with port) and path, e.g.
    /// `ghcr.io/acme/api-dev`.
    pub repository: String,
    /// The tag, when one was written.
    pub tag: Option<String>,
    /// The digest, when one was written.
    pub digest: Option<ImageDigest>,
}

impl ImageReference {
    /// Parses one reference.
    pub fn parse(reference: &str) -> Result<Self, ImageError> {
        let invalid = |reason: &str| ImageError::InvalidReference {
            reference: reference.to_string(),
            reason: reason.to_string(),
        };
        if reference.is_empty() {
            return Err(invalid("it is empty"));
        }
        if reference.len() > MAX_IMAGE_REFERENCE_LEN {
            return Err(invalid("it is too long"));
        }
        if reference
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err(invalid("it contains whitespace"));
        }

        let (name, digest) = match reference.split_once('@') {
            Some((name, digest)) => (name, Some(ImageDigest::parse(digest)?)),
            None => (reference, None),
        };
        let last_slash = name.rfind('/').map_or(0, |index| index + 1);
        let (repository, tag) = match name[last_slash..].rfind(':') {
            Some(colon) => {
                let colon = last_slash + colon;
                (&name[..colon], Some(&name[colon + 1..]))
            }
            None => (name, None),
        };

        validate_repository(repository).map_err(|reason| invalid(&reason))?;
        if let Some(tag) = tag {
            validate_tag(tag).map_err(|reason| invalid(&reason))?;
        }
        if tag.is_none() && digest.is_none() {
            return Err(invalid(
                "write a tag or a digest explicitly; an implicit 'latest' is not accepted",
            ));
        }
        Ok(Self {
            repository: repository.to_string(),
            tag: tag.map(str::to_string),
            digest,
        })
    }

    /// `repository@digest` — what a backend pulls, independent of any tag.
    pub fn pinned(&self, digest: &ImageDigest) -> String {
        format!("{}@{digest}", self.repository)
    }
}

impl fmt::Display for ImageReference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.repository)?;
        if let Some(tag) = &self.tag {
            write!(f, ":{tag}")?;
        }
        if let Some(digest) = &self.digest {
            write!(f, "@{digest}")?;
        }
        Ok(())
    }
}

fn validate_repository(repository: &str) -> Result<(), String> {
    if repository.is_empty() {
        return Err("the repository name is empty".to_string());
    }
    for (index, component) in repository.split('/').enumerate() {
        // Only the first component may be a registry host with a port.
        let component = if index == 0 {
            match component.split_once(':') {
                Some((host, port)) => {
                    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
                        return Err(format!("'{component}' has an invalid port"));
                    }
                    host
                }
                None => component,
            }
        } else {
            component
        };
        let valid = !component.is_empty()
            && component
                .bytes()
                .next()
                .is_some_and(|first| first.is_ascii_alphanumeric())
            && component.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'-')
            });
        if !valid {
            return Err(format!(
                "path component '{component}' must be lowercase letters, digits, '.', '_' \
                 or '-', starting with a letter or digit"
            ));
        }
    }
    Ok(())
}

fn validate_tag(tag: &str) -> Result<(), String> {
    let valid = !tag.is_empty()
        && tag.len() <= MAX_TAG_LEN
        && tag
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric() || first == b'_')
        && tag
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(format!(
            "tag '{tag}' must be 1-{MAX_TAG_LEN} characters of [A-Za-z0-9_.-], not starting \
             with '.' or '-'"
        ))
    }
}

/// An image as configuration writes it: a reference pinned to a digest.
///
/// ```yaml
/// base: ghcr.io/acme/api-dev@sha256:…   # base in runtime-runner.yaml
/// ```
///
/// The reference stays text here; [`ImageSpec::check`] parses it, so a
/// workflow validator can report a bad or unpinned reference as a
/// validation error rather than as a file that does not load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ImageSpec {
    /// The reference as written.
    pub reference: String,
}

impl ImageSpec {
    /// A spec for `reference`, which must carry a digest to pass
    /// [`Self::check`].
    pub fn pinned(reference: impl Into<String>) -> Self {
        Self {
            reference: reference.into(),
        }
    }

    /// Parses the reference; refused unless it carries a digest. Returns the
    /// parsed reference and that digest.
    pub fn check(&self) -> Result<(ImageReference, ImageDigest), ImageError> {
        let parsed = ImageReference::parse(&self.reference)?;
        match parsed.digest.clone() {
            Some(digest) => Ok((parsed, digest)),
            None => Err(ImageError::Unpinned(self.reference.clone())),
        }
    }
}

/// Where a resolved image was chosen from (R18).
///
/// A new base image is always the task image the owner published
/// ([`ImageSource::PublishedTaskImage`]). [`ImageSource::Repository`],
/// [`ImageSource::Workflow`] and [`ImageSource::GlobalTaskImage`] are
/// historic: read from stored records (events, resolved environments,
/// launch specs), never written. So is [`ImageSource::RuntimeBundle`] as the
/// source of a bundle read from `runtime.yaml`; the bundle now comes from
/// the controller's configuration, with the same source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImageSource {
    /// Historic, read from stored records, never written: the base image
    /// a repository entry chose in an older version.
    Repository {
        /// Repository id.
        repository: String,
    },
    /// Historic, read from stored records, never written: the base image
    /// a workflow chose in an older version.
    Workflow {
        /// Workflow id.
        workflow: String,
    },
    /// The Narsor runtime bundle (R20).
    RuntimeBundle,
    /// Historic, read from stored records, never written: a tool image that
    /// a profile named in an older version.
    Tool {
        /// Tool name.
        tool: String,
    },
    /// Historic, read from stored records, never written: the global task
    /// image of `runtime.yaml` (`task_image`, its base or its recorded
    /// build) in an older version.
    GlobalTaskImage,
    /// The task image the owner published through the server
    /// (`/control/v1/task-image`), the only source of a new base image.
    ///
    /// A registry image is pinned as usual (`repository@sha256:…`). An
    /// image that exists only in one Docker daemon (a local image id
    /// `sha256:…`) has no repository: its [`ResolvedImage::reference`],
    /// [`ResolvedImage::digest`] and [`ResolvedImage::pinned`] are all the
    /// id. Docker runs an image by its id, and only the local controller on
    /// that daemon accepts such an environment.
    PublishedTaskImage,
}

/// An image pinned to a digest, with where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ResolvedImage {
    /// The reference exactly as configured (tag kept for humans).
    pub reference: String,
    /// The digest the task uses — never re-resolved for this task.
    pub digest: ImageDigest,
    /// `repository@digest`: what a backend pulls.
    pub pinned: String,
    /// Where it was chosen from.
    pub source: ImageSource,
}

impl ResolvedImage {
    /// What a Kubernetes Pod pulls: the published `reference` when it holds
    /// this image's digest (`repository:tag@digest`, or an older
    /// `repository@digest`), else [`Self::pinned`].
    pub fn pull_reference(&self) -> &str {
        match ImageReference::parse(&self.reference) {
            Ok(parsed) if parsed.digest.as_ref() == Some(&self.digest) => &self.reference,
            _ => &self.pinned,
        }
    }
}

/// The serialized form keeps the `tag_resolved: false` that tag-to-digest
/// resolution, now removed, left in every stored image. The environment
/// identity and the launch-spec digest hash these bytes, so writing the
/// constant keeps every stored task verifying. Reading ignores the key.
impl Serialize for ResolvedImage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            reference: &'a str,
            digest: &'a ImageDigest,
            pinned: &'a str,
            tag_resolved: bool,
            source: &'a ImageSource,
        }
        // Destructured, so a new field cannot be left out of the wire form.
        let Self {
            reference,
            digest,
            pinned,
            source,
        } = self;
        Wire {
            reference,
            digest,
            pinned,
            tag_resolved: false,
            source,
        }
        .serialize(serializer)
    }
}

// ---------------------------------------------------------------------------
// Resources
// ---------------------------------------------------------------------------

/// CPU and memory one task workload may use.
///
/// Whole millicores and mebibytes rather than Kubernetes quantity strings:
/// comparison against a backend's limits is then plain integer arithmetic,
/// and U5 renders `{cpu}m` / `{memory}Mi` without parsing anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceProfile {
    /// CPU in millicores (`1000` = one core).
    pub cpu_millicores: u32,
    /// Memory in MiB.
    pub memory_mib: u64,
}

impl ResourceProfile {
    /// Builds a profile.
    pub fn new(cpu_millicores: u32, memory_mib: u64) -> Self {
        Self {
            cpu_millicores,
            memory_mib,
        }
    }

    /// Every problem with the profile on its own, empty when it is usable.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.cpu_millicores == 0 {
            problems.push("cpu_millicores must be at least 1".to_string());
        }
        if self.memory_mib == 0 {
            problems.push("memory_mib must be at least 1".to_string());
        }
        problems
    }

    /// Whether every dimension fits within `limit`.
    pub fn fits_within(&self, limit: &ResourceProfile) -> bool {
        self.cpu_millicores <= limit.cpu_millicores && self.memory_mib <= limit.memory_mib
    }
}

impl fmt::Display for ResourceProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}m CPU, {} MiB", self.cpu_millicores, self.memory_mib)
    }
}

// ---------------------------------------------------------------------------
// Secrets
// ---------------------------------------------------------------------------

/// How the controller hands one credential to the tool that needs it (R19).
///
/// Written as `{ env: GH_TOKEN }` or `{ file: .config/gh/hosts.yml }`; a file
/// path is relative to the task's private HOME (R17).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretDelivery {
    /// An environment variable of the runner process.
    Env(String),
    /// A file under the private HOME.
    File(String),
}

/// Environment variables a secret may never be delivered as: the runner's
/// own contract (R21) depends on them.
const RESERVED_ENV: [&str; 4] = ["PATH", "HOME", "USER", "SHELL"];

impl SecretDelivery {
    /// Why this delivery target cannot be used, if it cannot.
    pub fn problem(&self) -> Option<String> {
        match self {
            SecretDelivery::Env(name) => {
                let valid = name
                    .bytes()
                    .next()
                    .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
                if !valid {
                    Some(format!(
                        "environment variable '{name}' must be [A-Za-z_][A-Za-z0-9_]*"
                    ))
                } else if RESERVED_ENV.contains(&name.as_str()) || name.starts_with("NARSOR_") {
                    Some(format!(
                        "environment variable '{name}' is reserved for the runner"
                    ))
                } else {
                    None
                }
            }
            SecretDelivery::File(path) => {
                let valid = !path.is_empty()
                    && path.len() <= 255
                    && !path.starts_with('/')
                    && !path.contains('\\')
                    && path
                        .split('/')
                        .all(|part| !part.is_empty() && part != "." && part != "..")
                    && !path.chars().any(char::is_control);
                (!valid).then(|| {
                    format!(
                        "file '{path}' must be a relative path inside the private HOME, \
                         without '.' or '..' components"
                    )
                })
            }
        }
    }
}

impl fmt::Display for SecretDelivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretDelivery::Env(name) => write!(f, "env {name}"),
            SecretDelivery::File(path) => write!(f, "file ~/{path}"),
        }
    }
}

/// A mounted secret a backend asks a program to deliver by name: the runner
/// beside the secrets of the task's environment, the automation worker to
/// every script (`--deliver-secret`). Never a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretGrant {
    /// The file name in the secrets directory.
    pub name: String,
    /// How its tool expects it.
    pub delivery: SecretDelivery,
}

impl fmt::Display for SecretGrant {
    /// The form [`FromStr`] reads.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.delivery {
            SecretDelivery::Env(variable) => write!(f, "{}=env:{variable}", self.name),
            SecretDelivery::File(path) => write!(f, "{}=file:{path}", self.name),
        }
    }
}

impl FromStr for SecretGrant {
    type Err = String;

    /// Parses `<name>=env:<VARIABLE>` or `<name>=file:<path relative to
    /// HOME>`. The name is before the first `=`, so a path may hold one.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let malformed = || format!("'{value}' is not <name>=env:<VARIABLE> or <name>=file:<path>");
        let (name, delivery) = value.split_once('=').ok_or_else(malformed)?;
        let delivery = match delivery.split_once(':') {
            Some(("env", variable)) => SecretDelivery::Env(variable.to_string()),
            Some(("file", path)) => SecretDelivery::File(path.to_string()),
            _ => return Err(malformed()),
        };
        if !is_reference_name(name) {
            return Err(format!(
                "'{value}': the secret name must be one plain path component"
            ));
        }
        if let Some(problem) = delivery.problem() {
            return Err(format!("'{value}': {problem}"));
        }
        Ok(Self {
            name: name.to_string(),
            delivery,
        })
    }
}

/// A non-secret pointer to one credential (R19).
///
/// `key` is the controller-native locator — for Kubernetes `secret-name/key`
/// in the task namespace (KTD6), for the local controller the token store
/// entry — and is safe to store, log and show. The value it points at never
/// leaves the controller.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SecretReference {
    /// The backend id a reference made before Phase B was written with:
    /// kept as stored and written back unchanged, so the identity and
    /// launch-spec digest of a stored task still verify. Never read; `None`,
    /// and absent from the stored form, for a new reference.
    // R25: old-spec compatibility — remove when every task created before
    // Phase B is archived or refreshed; see
    // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
    #[serde(rename = "backend", default, skip_serializing_if = "Option::is_none")]
    stored_backend: Option<BackendId>,
    /// Reference name profiles and repositories use.
    pub name: String,
    /// Tool the credential is for (`gh`, `claude-code`, `git`…).
    pub tool: String,
    /// Controller-native locator of the value.
    pub key: String,
    /// How the controller delivers it.
    pub delivery: SecretDelivery,
}

impl SecretReference {
    /// A reference to the credential `name`.
    pub fn new(
        name: impl Into<String>,
        tool: impl Into<String>,
        key: impl Into<String>,
        delivery: SecretDelivery,
    ) -> Self {
        Self {
            stored_backend: None,
            name: name.into(),
            tool: tool.into(),
            key: key.into(),
            delivery,
        }
    }
}

/// The [`SecretReference::tool`] of the image's own secrets, which only a
/// record of an older version has.
pub const IMAGE_SECRET_TOOL: &str = "task-image";

/// The start of the [`SecretReference::tool`] of a component's secret. A
/// profile cannot write a tool with a `/` ([`is_reference_name`]), so its
/// secret never looks like one of a component of the same name.
const COMPONENT_TOOL_PREFIX: &str = "component/";

/// The [`SecretReference::tool`] of a secret that the image component
/// `component` declares.
pub fn component_secret_tool(component: &str) -> String {
    format!("{COMPONENT_TOOL_PREFIX}{component}")
}

/// Whether `name` is usable as a secret, tool or skill reference: the same
/// conservative character set identifiers use.
pub fn is_reference_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= super::MAX_IDENTIFIER_LEN
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// A credential value, held only transiently by whoever materializes it.
///
/// No `Serialize`, no `Display`, and a `Debug` that prints a mask: the type
/// system keeps it out of every persisted record and API body.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(String);

impl SecretValue {
    /// Wraps a value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The value, for the one place that hands it to a tool.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue(********)")
    }
}

// ---------------------------------------------------------------------------
// Git identity
// ---------------------------------------------------------------------------

/// Why a Git identity was refused.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GitIdentityError {
    /// Not a full commit id.
    #[error(
        "commit '{0}' is not a full commit id (40 or 64 lowercase hex characters); \
         a remote task clones a pinned commit, never a moving ref"
    )]
    InvalidCommit(String),
}

/// Where the name of a branch or tag came from.
///
/// It lets a failed fetch tell the user which setting to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefOrigin {
    /// The `ref` of the workflow workspace.
    Workflow,
    /// The `default_branch` of the repository configuration.
    Repository,
    /// The branch the user chose when creating the task.
    User,
}

impl RefOrigin {
    /// Words for an error message, such as "from the workflow".
    pub fn describe(self) -> &'static str {
        match self {
            Self::Workflow => "from the workflow",
            Self::Repository => "from the repository configuration",
            Self::User => "chosen by the user",
        }
    }
}

/// What a new task clones into its empty task storage (R39).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitIdentity {
    /// Registry id of the repository, when it came from the registry.
    pub repository: Option<String>,
    /// Remote URL handed to `git clone`.
    pub remote_url: String,
    /// The pinned commit (full SHA-1 or SHA-256 object id).
    ///
    /// Empty only for a workspace pinned at scheduler admission (see
    /// [`GitIdentity::git_ref`]); the runner then resolves the commit while
    /// cloning and records it in the task storage.
    pub commit: String,
    /// The branch or tag to resolve when `commit` is empty; the remote's
    /// `HEAD` when that is `None` too. Ignored once a commit is pinned.
    ///
    /// Resolving needs the network, so it is deliberately left to admitted
    /// provisioning rather than to task creation (R4, R6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    /// Where `git_ref` came from. Records from older versions have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_origin: Option<RefOrigin>,
    /// The credential used to clone, as a reference.
    pub credential: Option<SecretReference>,
}

impl GitIdentity {
    /// Whether the commit was fixed when the task was created.
    pub fn is_pinned(&self) -> bool {
        !self.commit.is_empty()
    }

    /// Checks that `commit` is a full object id.
    pub fn check_commit(commit: &str) -> Result<(), GitIdentityError> {
        if matches!(commit.len(), 40 | 64) && is_lower_hex(commit) {
            Ok(())
        } else {
            Err(GitIdentityError::InvalidCommit(commit.to_string()))
        }
    }
}

/// The repositories a launched task works on, in the order of the workflow's
/// declaration with the primary repository first.
///
/// Every entry is provisioned by the runner into `workspace/<name>/` of the
/// task directory (see `crate::domain::Workspace` for the layout). An empty
/// list is a workflow without repositories: the task gets an empty
/// `workspace/`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskWorkspace {
    /// One entry per repository of the workflow; the first one is primary.
    pub repositories: Vec<TaskRepository>,
}

impl TaskWorkspace {
    /// A workflow that declares no repository.
    pub fn none() -> Self {
        Self::default()
    }

    /// A workspace of a single repository, which is then the primary one.
    pub fn single(repository: TaskRepository) -> Self {
        Self {
            repositories: vec![repository],
        }
    }

    /// The primary repository, if any.
    pub fn primary(&self) -> Option<&TaskRepository> {
        self.repositories.first()
    }

    /// Every Git identity of the workspace, e.g. to look for credentials.
    pub fn git_identities(&self) -> impl Iterator<Item = &GitIdentity> {
        self.repositories
            .iter()
            .filter_map(|repository| match &repository.source {
                TaskRepositorySource::Git(identity) => Some(identity.as_ref()),
                TaskRepositorySource::Local { .. } => None,
            })
    }
}

/// One repository of a launched task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRepository {
    /// Name of the repository and of its folder below `workspace/`.
    pub name: String,
    /// The branch the repository starts on, resolved at creation from the
    /// workflow's `base_branch` or the registry. `None` leaves the choice
    /// to the remote's `HEAD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Where the repository comes from.
    pub source: TaskRepositorySource,
}

impl TaskRepository {
    /// A repository without a recorded branch.
    pub fn new(name: impl Into<String>, source: TaskRepositorySource) -> Self {
        Self {
            name: name.into(),
            branch: None,
            source,
        }
    }
}

/// The source identity of a [`TaskRepository`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TaskRepositorySource {
    /// A host-local directory copied into a local backend's task storage at
    /// admitted runner initialization. It is never valid for an image-based
    /// backend, where a host path would not be portable.
    Local { path: String },
    /// A Git repository, pinned to a commit once known.
    Git(Box<GitIdentity>),
}

// ---------------------------------------------------------------------------
// Profile and environment
// ---------------------------------------------------------------------------

/// The user profile as it was when the task was created (R16, R18).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedProfile {
    /// Profile id.
    pub id: String,
    /// Its declared version.
    pub version: u32,
    /// SHA-256 of its whole content, so an edit that forgot to bump the
    /// version still changes the environment identity.
    pub digest: String,
    /// Allowed settings.
    pub settings: BTreeMap<String, String>,
    /// Skills, materialized from the runtime bundle.
    pub skills: Vec<String>,
    /// The tools a profile of an older version named. Only read now, empty in
    /// a new environment; always serialized, so stored digests still verify.
    pub tools: Vec<String>,
}

/// The definition of a runtime's image, with the script *text*, never a
/// path: what a build installs. A task of an older version carries the one
/// it was created with (KTD8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskImage {
    /// The base image the components are installed on, as configured.
    pub base: ImageSpec,
    /// The components, in installation order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<TaskImageComponent>,
    /// Secrets every task of the image receives, independent of any
    /// component. Only read from tasks of an older version, empty in a new
    /// definition. Absent from the serialized
    /// form when empty, so an image without them keeps its identity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<ComponentSecret>,
}

impl TaskImage {
    /// Every secret the image names: its own, then those of its components
    /// in installation order.
    pub fn all_secrets(&self) -> impl Iterator<Item = &ComponentSecret> {
        self.secrets.iter().chain(
            self.components
                .iter()
                .flat_map(|component| &component.secrets),
        )
    }
}

/// One component of a [`TaskImage`]: one layer of the built image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskImageComponent {
    /// Name, unique in the definition: `[a-z0-9][a-z0-9-]*`, or
    /// `<prefix>/<name>` for a component of a catalog set.
    pub name: String,
    /// The text of the install script; `None` for a component without one,
    /// which adds nothing to the image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<String>,
    /// The text of the script that prints the version to install, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Secrets from the controller's token store the component needs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<ComponentSecret>,
}

/// One secret a [`TaskImageComponent`] needs: a token store name and how
/// the runner receives it. Never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentSecret {
    /// The name of the entry in the controller's token store.
    pub name: String,
    /// How the runner receives the value.
    pub delivery: SecretDelivery,
}

/// The secret `name` with `delivery` as a published record writes it.
pub fn record_secret(name: &str, delivery: &SecretDelivery) -> TaskImageSecret {
    let (env, file) = match delivery {
        SecretDelivery::Env(variable) => (Some(variable.clone()), None),
        SecretDelivery::File(path) => (None, Some(path.clone())),
    };
    TaskImageSecret {
        name: name.to_string(),
        env,
        file,
    }
}

/// One component of the published task image as a task pins it: what a
/// refresh compares, and which components of the active catalogue bring
/// their files and `start` scripts to the task. The scripts stay out: the
/// image is already built, and a `start` script is always the current one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedImageComponent {
    /// The component name.
    pub name: String,
    /// The version installed in the image, as its `version` script printed
    /// it at the build; `None` without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Every pinned component a task's runner environment is made of (KTD5).
///
/// Built once at task creation and never re-resolved for that task: a later
/// configuration change affects only tasks created after it (R18). The
/// harness is the exception: it is only the fallback, a running task follows
/// the live default harness (D56).
///
/// Serialized by hand: see the `Serialize` impl.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ResolvedEnvironment {
    /// The base image the main container runs, `None` only on a backend that
    /// runs no images (the local adapter).
    pub base_image: Option<ResolvedImage>,
    /// The Narsor runtime bundle the init container materializes (R20).
    pub runtime_bundle: Option<ResolvedImage>,
    /// The tool images of a task of an older version, by tool name. Only read
    /// now (Kubernetes still materializes them), empty in a new environment;
    /// always serialized, so stored digests still verify.
    #[serde(default)]
    pub tools: BTreeMap<String, ResolvedImage>,
    /// The user profile.
    pub profile: ResolvedProfile,
    /// Fallback harness for agent steps that name none, used until the control
    /// plane sends the live default (D56).
    pub harness: String,
    /// Credentials the controller injects, as references only, by name.
    #[serde(default)]
    pub secrets: Vec<SecretReference>,
    /// The global task image from `runtime.yaml`, sealed by an older local
    /// controller (KTD8). Only read now, never written: a new environment
    /// pins the published image as [`Self::base_image`] instead. Left out
    /// of the serialized form when absent, so the identity of a task
    /// without it does not change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_image: Option<TaskImage>,
    /// The components of the published task image [`Self::base_image`]
    /// names, in installation order. Left out of the serialized form when
    /// empty, so the identity of an older environment does not change.
    #[serde(default)]
    pub image_components: Vec<PinnedImageComponent>,
    /// `sha256:` hash of every field above (R21).
    pub identity: String,
    /// The per-step images, now removed, of a task created before: kept as
    /// stored and written back unchanged, so its identity and launch-spec
    /// digest still verify. Never read; empty for a new environment.
    #[serde(default, rename = "step_images")]
    stored_step_images: BTreeMap<String, serde_json::Value>,
}

impl ResolvedEnvironment {
    /// An environment that pins nothing but a harness: no image, no bundle,
    /// no tools, no profile, no secrets. What a task on the local adapter
    /// minimally needs, and a compact fixture for orchestration tests.
    pub fn harness_only(harness: impl Into<String>) -> Self {
        let profile = ResolvedProfile {
            id: "none".to_string(),
            version: 0,
            digest: canonical_sha256(&serde_json::Value::Null),
            settings: BTreeMap::new(),
            skills: Vec::new(),
            tools: Vec::new(),
        };
        Self::unsealed(
            None,
            None,
            BTreeMap::new(),
            profile,
            harness.into(),
            Vec::new(),
            None,
        )
        .sealed()
    }

    /// An environment of these parts, its identity not yet computed: see
    /// [`Self::sealed`].
    pub fn unsealed(
        base_image: Option<ResolvedImage>,
        runtime_bundle: Option<ResolvedImage>,
        tools: BTreeMap<String, ResolvedImage>,
        profile: ResolvedProfile,
        harness: String,
        secrets: Vec<SecretReference>,
        task_image: Option<TaskImage>,
    ) -> Self {
        Self {
            base_image,
            runtime_bundle,
            tools,
            profile,
            harness,
            secrets,
            task_image,
            image_components: Vec::new(),
            identity: String::new(),
            stored_step_images: BTreeMap::new(),
        }
    }

    /// The environment with `components`, the components of the published
    /// image it pins, in place of its own; not sealed again.
    pub fn with_image_components(mut self, components: Vec<PinnedImageComponent>) -> Self {
        self.image_components = components;
        self
    }

    /// Computes and stores [`Self::identity`].
    pub fn sealed(mut self) -> Self {
        self.secrets.sort();
        self.identity = self.compute_identity();
        self
    }

    /// The identity the content implies.
    pub fn compute_identity(&self) -> String {
        let mut value = serde_json::to_value(self).expect("an environment always serializes");
        if let Some(object) = value.as_object_mut() {
            object.remove("identity");
        }
        canonical_sha256(&value)
    }

    /// The secrets of the environment, as the published
    /// record of an image names them. An environment from before the
    /// component secrets were marked ([`component_secret_tool`]) has only
    /// the name of the component as their tool. A profile's secret for a
    /// tool of that name then counts as the image's too: a task listed as
    /// outdated without need is better than a secret that stays unseen.
    pub fn task_image_access(&self) -> TaskImageAccess {
        let of_the_image = |tool: &str| {
            tool == IMAGE_SECRET_TOOL
                || tool.starts_with(COMPONENT_TOOL_PREFIX)
                || self.image_components.iter().any(|own| own.name == tool)
        };
        let (secrets, other_secrets): (Vec<_>, Vec<_>) = self
            .secrets
            .iter()
            .partition(|secret| of_the_image(&secret.tool));
        let named = |secrets: Vec<&SecretReference>| {
            secrets
                .into_iter()
                .map(|secret| record_secret(&secret.name, &secret.delivery))
                .collect()
        };
        TaskImageAccess {
            secrets: named(secrets),
            other_secrets: named(other_secrets),
        }
    }

    /// Whether the stored identity matches the content.
    pub fn identity_is_valid(&self) -> bool {
        self.identity == self.compute_identity()
    }

    /// What changed from this environment to `newer`, part by part (R9).
    ///
    /// Covers what a refresh re-resolves: the task image (base, components,
    /// image-level secrets), the secret references, the base image, the
    /// runtime bundle, the tools and the profile. A component of the
    /// published image whose version changed is listed as
    /// `name old → new`. The harness is kept by a refresh and is not
    /// compared.
    pub fn diff(&self, newer: &Self) -> EnvironmentDiff {
        let (_, old_image_secrets) = task_image_parts(&self.task_image);
        let (_, new_image_secrets) = task_image_parts(&newer.task_image);
        let base =
            |image: &Option<TaskImage>| image.as_ref().map(|image| image.base.reference.clone());
        EnvironmentDiff {
            task_image_base: value_change(base(&self.task_image), base(&newer.task_image)),
            task_image_components: component_changes(self, newer),
            task_image_secrets: named_changes(
                by_name(old_image_secrets, |secret| &secret.name),
                by_name(new_image_secrets, |secret| &secret.name),
            ),
            secrets: named_changes(
                by_name(&self.secrets, |secret| &secret.name),
                by_name(&newer.secrets, |secret| &secret.name),
            ),
            base_image: value_change(pinned(&self.base_image), pinned(&newer.base_image)),
            runtime_bundle: value_change(
                pinned(&self.runtime_bundle),
                pinned(&newer.runtime_bundle),
            ),
            tools: named_changes(self.tools.iter().collect(), newer.tools.iter().collect()),
            profile: profile_change(&self.profile, &newer.profile),
        }
    }
}

/// The serialized form keeps the `step_images` map that per-step images,
/// now removed, left in every stored environment: as stored, empty for a
/// new environment. The environment identity and the launch-spec digest
/// hash these bytes, so writing them back keeps every stored task
/// verifying.
impl Serialize for ResolvedEnvironment {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            base_image: &'a Option<ResolvedImage>,
            step_images: &'a BTreeMap<String, serde_json::Value>,
            runtime_bundle: &'a Option<ResolvedImage>,
            tools: &'a BTreeMap<String, ResolvedImage>,
            profile: &'a ResolvedProfile,
            harness: &'a str,
            secrets: &'a [SecretReference],
            #[serde(skip_serializing_if = "Option::is_none")]
            task_image: &'a Option<TaskImage>,
            #[serde(skip_serializing_if = "<[_]>::is_empty")]
            image_components: &'a [PinnedImageComponent],
            identity: &'a str,
        }
        // Destructured, so a new field cannot be left out of the wire form.
        let Self {
            base_image,
            runtime_bundle,
            tools,
            profile,
            harness,
            secrets,
            task_image,
            image_components,
            identity,
            stored_step_images,
        } = self;
        Wire {
            base_image,
            step_images: stored_step_images,
            runtime_bundle,
            tools,
            profile,
            harness,
            secrets,
            task_image,
            image_components,
            identity,
        }
        .serialize(serializer)
    }
}

/// The components and image-level secrets of `image`; none without one.
fn task_image_parts(image: &Option<TaskImage>) -> (&[TaskImageComponent], &[ComponentSecret]) {
    image.as_ref().map_or((&[][..], &[][..]), |image| {
        (&image.components[..], &image.secrets[..])
    })
}

/// One component as a refresh compares it: from the sealed definition of
/// an older environment or from the published image of a newer one. A
/// component that moved from one to the other counts as changed.
#[derive(PartialEq)]
enum ComparedComponent<'a> {
    Sealed(&'a TaskImageComponent),
    Published(&'a PinnedImageComponent),
}

/// The components added, removed and changed from `old` to `new`, in name
/// order. A published component whose version changed is written
/// `name old → new` (`none` for a missing version).
fn component_changes(old: &ResolvedEnvironment, new: &ResolvedEnvironment) -> NamedChanges {
    fn compared(environment: &ResolvedEnvironment) -> BTreeMap<String, ComparedComponent<'_>> {
        let sealed = task_image_parts(&environment.task_image)
            .0
            .iter()
            .map(|component| (component.name.clone(), ComparedComponent::Sealed(component)));
        let published = environment.image_components.iter().map(|component| {
            (
                component.name.clone(),
                ComparedComponent::Published(component),
            )
        });
        sealed.chain(published).collect()
    }
    let (old, new) = (compared(old), compared(new));
    let mut changes = named_changes(old.iter().collect(), new.iter().collect());
    for name in &mut changes.changed {
        if let (
            Some(ComparedComponent::Published(before)),
            Some(ComparedComponent::Published(after)),
        ) = (old.get(name), new.get(name))
        {
            if before.version != after.version {
                let version = |component: &PinnedImageComponent| {
                    component
                        .version
                        .clone()
                        .unwrap_or_else(|| "none".to_string())
                };
                *name = format!("{name} {} → {}", version(before), version(after));
            }
        }
    }
    changes
}

/// `items` keyed by the name `name` gives each.
fn by_name<T>(items: &[T], name: impl Fn(&T) -> &String) -> BTreeMap<&String, &T> {
    items.iter().map(|item| (name(item), item)).collect()
}

/// The names added, removed and changed from `old` to `new`, in name order.
fn named_changes<T: PartialEq>(
    old: BTreeMap<&String, &T>,
    new: BTreeMap<&String, &T>,
) -> NamedChanges {
    let mut changes = NamedChanges::default();
    for (name, before) in &old {
        match new.get(name) {
            None => changes.removed.push((*name).clone()),
            Some(after) if after != before => changes.changed.push((*name).clone()),
            Some(_) => {}
        }
    }
    changes.added = new
        .keys()
        .filter(|name| !old.contains_key(*name))
        .map(|name| (*name).clone())
        .collect();
    changes
}

/// The change from `before` to `after`; `None` when they are equal.
fn value_change(before: Option<String>, after: Option<String>) -> Option<ValueChange> {
    (before != after).then_some(ValueChange { before, after })
}

/// The pinned reference of `image`, what a backend pulls.
fn pinned(image: &Option<ResolvedImage>) -> Option<String> {
    image.as_ref().map(|image| image.pinned.clone())
}

/// The profile as `{id} v{version}`; with its content digest as well when
/// only the content changed, so the two sides never read the same.
fn profile_change(before: &ResolvedProfile, after: &ResolvedProfile) -> Option<ValueChange> {
    if before == after {
        return None;
    }
    let label = |profile: &ResolvedProfile| format!("{} v{}", profile.id, profile.version);
    let (old, new) = (label(before), label(after));
    let (old, new) = if old == new {
        (
            format!("{old} ({})", before.digest),
            format!("{new} ({})", after.digest),
        )
    } else {
        (old, new)
    };
    Some(ValueChange {
        before: Some(old),
        after: Some(new),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn parses_tags_digests_and_registry_ports() {
        let pinned = ImageReference::parse(&format!("ghcr.io/acme/api@{DIGEST}")).unwrap();
        assert_eq!(pinned.repository, "ghcr.io/acme/api");
        assert_eq!(pinned.tag, None);
        assert_eq!(pinned.digest.as_ref().unwrap().as_str(), DIGEST);

        let tagged = ImageReference::parse("registry.local:5000/team/img:1.2-rc").unwrap();
        assert_eq!(tagged.repository, "registry.local:5000/team/img");
        assert_eq!(tagged.tag.as_deref(), Some("1.2-rc"));

        let both = ImageReference::parse(&format!("ubuntu:24.04@{DIGEST}")).unwrap();
        assert_eq!(both.to_string(), format!("ubuntu:24.04@{DIGEST}"));
        assert_eq!(
            both.pinned(both.digest.as_ref().unwrap()),
            format!("ubuntu@{DIGEST}")
        );
    }

    #[test]
    fn the_pull_reference_keeps_the_published_tag_only_when_it_pins_the_same_digest() {
        let hex_a = "a".repeat(64);
        let hex_b = "b".repeat(64);
        // (reference, digest, pinned, expected pull reference)
        let cases = [
            // Published with a tag.
            (
                format!("r.example/x/narsor-runner-image:runner-abc@sha256:{hex_a}"),
                &hex_a,
                format!("r.example/x/narsor-runner-image@sha256:{hex_a}"),
                format!("r.example/x/narsor-runner-image:runner-abc@sha256:{hex_a}"),
            ),
            // An old record without a tag.
            (
                format!("r.example/x/narsor-task-image@sha256:{hex_a}"),
                &hex_a,
                format!("r.example/x/narsor-task-image@sha256:{hex_a}"),
                format!("r.example/x/narsor-task-image@sha256:{hex_a}"),
            ),
            // A historic tag without a digest.
            (
                "debian:trixie".to_string(),
                &hex_a,
                format!("debian@sha256:{hex_a}"),
                format!("debian@sha256:{hex_a}"),
            ),
            // A reference with another digest.
            (
                format!("r.example/x/img:t@sha256:{hex_b}"),
                &hex_a,
                format!("r.example/x/img@sha256:{hex_a}"),
                format!("r.example/x/img@sha256:{hex_a}"),
            ),
        ];
        for (reference, hex, pinned, expected) in cases {
            let image = ResolvedImage {
                reference,
                digest: ImageDigest::parse(format!("sha256:{hex}")).unwrap(),
                pinned,
                source: ImageSource::PublishedTaskImage,
            };
            assert_eq!(image.pull_reference(), expected, "{}", image.reference);
        }
    }

    #[test]
    fn refuses_implicit_latest_options_and_bad_digests() {
        for bad in [
            "ubuntu",
            "-rm:1",
            "Ubuntu:1",
            "ubuntu:",
            "ubuntu:.x",
            "ubuntu@sha256:abc",
            "ubuntu@md5:0123",
            "a b:1",
            "",
        ] {
            assert!(ImageReference::parse(bad).is_err(), "{bad} must be refused");
        }
    }

    #[test]
    fn an_image_spec_is_a_pinned_reference_string() {
        let spec: ImageSpec = serde_yaml::from_str(&format!("ubuntu@{DIGEST}")).unwrap();
        assert_eq!(spec, ImageSpec::pinned(format!("ubuntu@{DIGEST}")));
        assert!(spec.check().is_ok());
        assert_eq!(
            serde_yaml::from_str::<ImageSpec>(&serde_yaml::to_string(&spec).unwrap()).unwrap(),
            spec
        );
        assert!(matches!(
            ImageSpec::pinned("ubuntu:24.04").check(),
            Err(ImageError::Unpinned(_))
        ));
    }

    #[test]
    fn canonical_hashing_ignores_key_order() {
        let one = serde_json::json!({ "b": 1, "a": { "y": [1, 2], "x": "t" } });
        let two: serde_json::Value =
            serde_json::from_str(r#"{"a":{"x":"t","y":[1,2]},"b":1}"#).unwrap();
        assert_eq!(canonical_sha256(&one), canonical_sha256(&two));
        assert!(canonical_sha256(&one).starts_with(SHA256_PREFIX));
        assert_ne!(
            canonical_sha256(&one),
            canonical_sha256(&serde_json::json!({ "b": 2 }))
        );
    }

    #[test]
    fn secret_delivery_targets_are_checked() {
        assert!(SecretDelivery::Env("GH_TOKEN".into()).problem().is_none());
        assert!(SecretDelivery::Env("PATH".into()).problem().is_some());
        assert!(SecretDelivery::Env("NARSOR_X".into()).problem().is_some());
        assert!(SecretDelivery::Env("1X".into()).problem().is_some());
        assert!(SecretDelivery::File(".config/gh/hosts.yml".into())
            .problem()
            .is_none());
        for bad in ["/etc/passwd", "../x", "a//b", "", "./x"] {
            assert!(
                SecretDelivery::File(bad.into()).problem().is_some(),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_task_image_enters_the_identity_only_when_present() {
        let plain = ResolvedEnvironment::harness_only("claude-code");
        let stored = serde_json::to_value(&plain).unwrap();
        assert!(stored.get("task_image").is_none());
        let reread: ResolvedEnvironment = serde_json::from_value(stored).unwrap();
        assert!(
            reread.identity_is_valid(),
            "a spec sealed before task_image still reads"
        );

        let mut with_image = plain.clone();
        with_image.task_image = Some(TaskImage {
            base: ImageSpec::pinned("debian:trixie-slim"),
            components: vec![TaskImageComponent {
                name: "glab".to_string(),
                install: Some("apt-get install -y glab\n".to_string()),
                version: None,
                secrets: Vec::new(),
            }],
            secrets: Vec::new(),
        });
        let with_image = with_image.sealed();
        assert_ne!(with_image.identity, plain.identity);
        let stored = serde_json::to_value(&with_image).unwrap();
        assert!(
            stored["task_image"].get("secrets").is_none(),
            "an image without image-level secrets keeps the identity it had before them"
        );
        let mut edited = with_image.clone();
        edited.task_image.as_mut().unwrap().components[0].install = Some("other\n".to_string());
        assert_ne!(edited.sealed().identity, with_image.identity);
        let mut with_secret = with_image.clone();
        with_secret.task_image.as_mut().unwrap().secrets = vec![ComponentSecret {
            name: "db-password".to_string(),
            delivery: SecretDelivery::Env("DATABASE_PASSWORD".to_string()),
        }];
        assert_ne!(with_secret.sealed().identity, with_image.identity);
    }

    fn image(reference: &str, digest_hex: char, source: ImageSource) -> ResolvedImage {
        let digest =
            ImageDigest::parse(format!("sha256:{}", digest_hex.to_string().repeat(64))).unwrap();
        ResolvedImage {
            reference: reference.to_string(),
            pinned: format!("{}@{digest}", reference.split(':').next().unwrap()),
            digest,
            source,
        }
    }

    fn component(name: &str, install: &str) -> TaskImageComponent {
        TaskImageComponent {
            name: name.to_string(),
            install: Some(install.to_string()),
            version: None,
            secrets: Vec::new(),
        }
    }

    /// Before the update the tool of a component's secret was only the name
    /// of the component.
    #[test]
    fn a_task_from_before_the_update_is_outdated_once_its_component_loses_the_secret() {
        let mut environment = ResolvedEnvironment::harness_only("claude-code")
            .with_image_components(vec![PinnedImageComponent {
                name: "glab".into(),
                version: None,
            }]);
        environment.secrets = [("gitlab-token", "glab"), ("github-token", "gh")]
            .map(|(name, tool)| {
                SecretReference::new(name, tool, name, SecretDelivery::Env("TOKEN".into()))
            })
            .to_vec();
        let record = |secrets: serde_json::Value| -> narsor_protocol::controller::TaskImageRecord {
            serde_json::from_value(serde_json::json!({
                "version": 1,
                "image": { "kind": "registry", "reference": format!("r.example/i@{DIGEST}") },
                "user": "1000:1000",
                "base": { "reference": "debian:trixie-slim" },
                "components": [{
                    "name": "glab", "script_hash": DIGEST, "secrets": secrets,
                }],
                "definition_hash": "ab".repeat(32),
            }))
            .unwrap()
        };

        let access = environment.task_image_access();

        let kept = serde_json::json!([{ "name": "gitlab-token", "env": "TOKEN" }]);
        assert!(!access.is_outdated(&record(kept)));
        assert!(access.is_outdated(&record(serde_json::json!([]))));
    }

    fn secret(name: &str, variable: &str) -> SecretReference {
        SecretReference::new(name, "gh", name, SecretDelivery::Env(variable.to_string()))
    }

    #[test]
    fn the_diff_of_two_environments_names_every_part_that_changed() {
        let mut old = ResolvedEnvironment::harness_only("claude-code");
        old.base_image = Some(image("ubuntu:24.04", 'a', ImageSource::GlobalTaskImage));
        old.tools.insert(
            "gh".into(),
            image("tools/gh:1", 'b', ImageSource::Tool { tool: "gh".into() }),
        );
        old.secrets = vec![secret("github", "GH_TOKEN"), secret("jira", "JIRA_TOKEN")];
        let old = old.sealed();
        assert!(
            old.diff(&old.clone()).is_empty(),
            "an environment does not differ from itself"
        );

        let mut new = old.clone();
        new.base_image = Some(image("ubuntu:24.04", 'c', ImageSource::GlobalTaskImage));
        new.tools.clear();
        new.secrets = vec![
            secret("github", "GITHUB_TOKEN"),
            secret("gitlab", "GL_TOKEN"),
        ];
        new.profile.version = 2;
        new.task_image = Some(TaskImage {
            base: ImageSpec::pinned("debian:trixie-slim"),
            components: vec![component("glab", "apt-get install -y glab\n")],
            secrets: vec![ComponentSecret {
                name: "db".into(),
                delivery: SecretDelivery::Env("DB_PASSWORD".into()),
            }],
        });
        let new = new.sealed();

        let diff = old.diff(&new);

        let names = |added: &[&str], removed: &[&str], changed: &[&str]| NamedChanges {
            added: added.iter().map(|name| name.to_string()).collect(),
            removed: removed.iter().map(|name| name.to_string()).collect(),
            changed: changed.iter().map(|name| name.to_string()).collect(),
        };
        assert_eq!(
            diff,
            EnvironmentDiff {
                task_image_base: Some(ValueChange {
                    before: None,
                    after: Some("debian:trixie-slim".into()),
                }),
                task_image_components: names(&["glab"], &[], &[]),
                task_image_secrets: names(&["db"], &[], &[]),
                secrets: names(&["gitlab"], &["jira"], &["github"]),
                base_image: Some(ValueChange {
                    before: old.base_image.as_ref().map(|image| image.pinned.clone()),
                    after: new.base_image.as_ref().map(|image| image.pinned.clone()),
                }),
                runtime_bundle: None,
                tools: names(&[], &["gh"], &[]),
                profile: Some(ValueChange {
                    before: Some("none v0".into()),
                    after: Some("none v2".into()),
                }),
            }
        );
        assert_eq!(diff.change_count(), 9);

        // A component whose script changed is changed, not added again; a
        // profile edited without a version bump still reads as two values.
        let mut edited = new.clone();
        edited.task_image.as_mut().unwrap().components[0].install = Some("other\n".into());
        edited.profile.digest = canonical_sha256(&serde_json::json!("edited"));
        let diff = new.diff(&edited.sealed());
        assert_eq!(diff.task_image_components, names(&[], &[], &["glab"]));
        assert_eq!(diff.change_count(), 2);
        let profile = diff.profile.expect("the profile content changed");
        assert_ne!(profile.before, profile.after);
    }

    #[test]
    fn a_secret_reference_keeps_a_stored_backend_and_writes_none_for_a_new_one() {
        let new = serde_json::to_value(secret("github", "GH_TOKEN")).unwrap();
        assert!(new.get("backend").is_none(), "{new}");

        let mut stored = new.clone();
        stored["backend"] = "k8s".into();
        let reread: SecretReference = serde_json::from_value(stored.clone()).unwrap();
        assert_eq!(serde_json::to_value(&reread).unwrap(), stored);
    }

    #[test]
    fn a_secret_value_never_prints() {
        let value = SecretValue::new("hunter2");
        assert!(!format!("{value:?}").contains("hunter2"));
        assert_eq!(value.expose(), "hunter2");
    }

    #[test]
    fn commits_must_be_full_object_ids() {
        assert!(GitIdentity::check_commit(&"a".repeat(40)).is_ok());
        assert!(GitIdentity::check_commit(&"b".repeat(64)).is_ok());
        assert!(GitIdentity::check_commit("main").is_err());
        assert!(GitIdentity::check_commit(&"A".repeat(40)).is_err());
    }
}
