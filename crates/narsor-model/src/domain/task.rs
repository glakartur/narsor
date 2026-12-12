//! Identity of a remotely orchestrated task and its immutable launch input.
//!
//! These types are shared by both sides of KTD1's boundary: the control plane
//! stores them in its orchestration records, and the runner finds the same
//! [`TaskLaunchSpec`] on its task storage. They therefore live in the domain
//! rather than in `narsor_engine::orchestration`, which only the control plane uses.

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use narsor_protocol::display::GENERATED_TITLE_MAX_CHARS;
pub use narsor_protocol::identifier::{BackendId, InvalidIdentifier, TaskId, MAX_IDENTIFIER_LEN};
pub use narsor_protocol::launch::{
    unsupported_launch_spec_version, EnvironmentSource, LEGACY_SHAPE_LAUNCH_SPEC_VERSION,
    TASK_LAUNCH_SPEC_VERSION,
};

use narsor_protocol::launch::LaunchSpecEnvelope;

use super::environment::{
    canonical_sha256, ImageSource, ResolvedEnvironment, ResolvedImage, ResourceProfile,
    TaskWorkspace,
};
use super::{DefinitionShape, WorkflowDefinition};

/// Longest ticket, in characters.
pub const TICKET_MAX_CHARS: usize = 64;
/// Longest title the operator can type, in characters.
pub const TITLE_MAX_CHARS: usize = 200;

/// Why a ticket or title is refused.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LabelError {
    /// The text has a line break or another control character.
    #[error("{field} must be one line without control characters")]
    NotOneLine {
        /// Name of the field.
        field: &'static str,
    },
    /// The text is longer than the limit.
    #[error("{field} has more than {max} characters")]
    TooLong {
        /// Name of the field.
        field: &'static str,
        /// The limit.
        max: usize,
    },
}

/// Trims a ticket or title the operator typed.
///
/// Empty text means "none". Text with a control character, a line break
/// included, or over `max` characters is refused, never cut: the operator
/// sees what was wrong.
pub fn normalize_label(
    field: &'static str,
    raw: Option<&str>,
    max: usize,
) -> Result<Option<String>, LabelError> {
    let Some(raw) = raw else { return Ok(None) };
    let text = raw.trim();
    if text.is_empty() {
        return Ok(None);
    }
    if text.chars().any(char::is_control) {
        return Err(LabelError::NotOneLine { field });
    }
    if text.chars().count() > max {
        return Err(LabelError::TooLong { field, max });
    }
    Ok(Some(text.to_owned()))
}

/// Reduces text that came from a conductor or a remote runner to one line of
/// at most `max` characters; `None` when nothing usable is left.
pub fn one_line_label(raw: &str, max: usize) -> Option<String> {
    let line = raw
        .split_whitespace()
        .map(|word| word.chars().filter(|c| !c.is_control()).collect::<String>())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let cut: String = line.chars().take(max).collect();
    let cut = cut.trim_end().to_owned();
    (!cut.is_empty()).then_some(cut)
}

/// A title a model made, safe to render into any template — a script's
/// command line included: letters, digits, spaces and `- _ . , : ( )` stay,
/// everything else (quotes, `$`, backticks, `;`, `|`, `/`, `\`, control
/// characters) is dropped. One line of at most `max` characters; `None` when
/// nothing is left.
pub fn plain_generated_title(raw: &str, max: usize) -> Option<String> {
    let kept: String = raw
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace() || "-_.,:()".contains(*c))
        .collect();
    one_line_label(&kept, max)
}

/// The title a task shows: the operator's, else the one the conductor made.
pub fn effective_title(operator: Option<&str>, generated: Option<&str>) -> Option<String> {
    operator
        .filter(|title| !title.is_empty())
        .or(generated.filter(|title| !title.is_empty()))
        .map(str::to_owned)
}

/// Immutable, versioned input a task is launched from.
///
/// Built once when the task is created and copied to task storage once
/// (R18, KTD5): a resumed or reconnected runner reads this record, never the
/// mutable defaults it was originally resolved from.
///
/// # Older versions fail clearly
///
/// Deserialization reads `version` first and refuses anything but
/// [`TASK_LAUNCH_SPEC_VERSION`] with a message naming both versions. A
/// version-1 record has no environment to run in, so there is nothing
/// faithful to upgrade it to: guessing one from today's configuration would
/// be exactly the silent re-resolution R18 forbids.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TaskLaunchSpec {
    /// Schema version of this record.
    pub version: u32,
    /// Workflow the task runs.
    pub workflow_id: String,
    /// Version of that workflow.
    pub workflow_version: u32,
    /// Workflow inputs, exactly as validated at creation.
    pub inputs: serde_json::Value,
    /// What the task clones into its empty storage (R39): every repository of
    /// the workflow, with its name, branch and source.
    pub workspace: TaskWorkspace,
    /// The pinned runner environment (KTD5).
    ///
    /// Always present in a spec the server assembled
    /// ([`EnvironmentSource::Server`]). In a controller spec `None` until the
    /// controller assembled and reported it; see
    /// [`TaskLaunchSpec::pinned_environment`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<ResolvedEnvironment>,
    /// CPU and memory of the task workload. Always present in a spec the
    /// server assembled; in a controller spec only the owner's request, and
    /// `None` leaves it to the controller's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resources: Option<ResourceProfile>,
    /// The loaded and validated [`WorkflowDefinition`] the task runs, as
    /// JSON (see [`TaskLaunchSpec::with_definition`]).
    ///
    /// Snapshotted at creation like everything else here (R18): a runner
    /// resumed months later runs exactly the graph its task started with,
    /// never whatever the catalogue now holds under the same name. `None`
    /// only for specs built for orchestration bookkeeping alone; a runner
    /// refuses one ([`TaskLaunchSpec::definition`]).
    pub definition: Option<serde_json::Value>,
    /// Ticket the operator typed, already normalized. Absent in specs sealed
    /// before the field existed, which therefore keep their digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<String>,
    /// Title the operator typed, already normalized; see `ticket`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Who assembles the environment. Left out of the stored form when it is
    /// the server, so a spec sealed before the field keeps its bytes.
    #[serde(default, skip_serializing_if = "EnvironmentSource::is_server")]
    pub environment_source: EnvironmentSource,
    /// The profile the controller resolves (controller specs only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ProfileRequest>,
    /// The owner's explicit harness request (controller specs only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// The server's default harness when the task was created: the
    /// controller's fallback after the request and the profile's harness
    /// (controller specs only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_harness: Option<String>,
    /// The workflow's `globals.image`, else the deprecated repository
    /// `base_image`, resolved by the server (controller specs only). `None`
    /// leaves the base image to the controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_image: Option<ResolvedImage>,
    /// `sha256:` digest of every other field, see
    /// [`TaskLaunchSpec::compute_digest`].
    pub digest: String,
}

/// The profile used when nothing names one and no file defines it.
pub const DEFAULT_PROFILE: &str = "default";

/// The profile a controller spec names (see [`TaskLaunchSpec::profile`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileRequest {
    /// Profile id.
    pub id: String,
    /// Whether a missing profile file is a problem. `false` only for the
    /// implicit default profile, which is then the empty profile.
    pub required: bool,
}

impl ProfileRequest {
    /// A request for profile `id`. Only the implicit [`DEFAULT_PROFILE`] may
    /// be absent: a fresh installation runs without any profile file, but a
    /// profile someone named (`explicit`) or configured and nobody defined
    /// is a mistake worth reporting.
    pub fn new(id: impl Into<String>, explicit: bool) -> Self {
        let id = id.into();
        Self {
            required: explicit || id != DEFAULT_PROFILE,
            id,
        }
    }
}

/// What a controller spec asks of the environment the controller assembles;
/// see [`TaskLaunchSpec::for_controller`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvironmentRequest {
    /// See [`TaskLaunchSpec::profile`].
    pub profile: Option<ProfileRequest>,
    /// See [`TaskLaunchSpec::harness`].
    pub harness: Option<String>,
    /// See [`TaskLaunchSpec::default_harness`].
    pub default_harness: Option<String>,
    /// See [`TaskLaunchSpec::base_image`].
    pub base_image: Option<ResolvedImage>,
    /// See [`TaskLaunchSpec::resources`].
    pub resources: Option<ResourceProfile>,
}

/// Why a launch spec's workflow definition snapshot cannot be used.
#[derive(Debug, Error)]
pub enum LaunchDefinitionError {
    /// The spec was built without a definition snapshot.
    #[error("the launch spec of workflow '{0}' carries no workflow definition snapshot")]
    Missing(String),
    /// The snapshot does not deserialize into a definition.
    #[error("the workflow definition snapshot of '{workflow}' is unreadable: {source}")]
    Unreadable {
        /// Workflow id of the spec.
        workflow: String,
        /// What serde said.
        #[source]
        source: serde_json::Error,
    },
    /// The snapshot is of another workflow than the spec names.
    #[error(
        "the workflow definition snapshot is '{found}' v{found_version}, \
         but the launch spec names '{expected}' v{expected_version}"
    )]
    Mismatch {
        /// Workflow the spec names.
        expected: String,
        /// Its version.
        expected_version: u32,
        /// Workflow the snapshot holds.
        found: String,
        /// Its version.
        found_version: u32,
    },
    /// The snapshot reads, but this build's validation rejects it: it was
    /// sealed by a Narsor build with another workflow schema.
    #[error(
        "the workflow definition snapshot of '{workflow}' is not valid for this build — it was \
         sealed by a Narsor build with another workflow schema; restart the server on this \
         build, archive the task and create it again:\n  {}",
        violations.join("\n  ")
    )]
    Invalid {
        /// Workflow id of the spec.
        workflow: String,
        /// Every violation, as validation reports them.
        violations: Vec<String>,
    },
}

impl<'de> Deserialize<'de> for TaskLaunchSpec {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let version = value
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| serde::de::Error::custom("task launch spec has no version"))?;
        if let Some(problem) = unsupported_launch_spec_version(version) {
            return Err(serde::de::Error::custom(problem));
        }
        let envelope: LaunchSpecEnvelope =
            serde_json::from_value(value).map_err(serde::de::Error::custom)?;
        // Exhaustive on purpose (no `..`): a field added to the shared
        // envelope stops this reader compiling until it is handled.
        let LaunchSpecEnvelope {
            version,
            workflow_id,
            workflow_version,
            inputs,
            workspace,
            environment_source,
            environment,
            resources,
            definition,
            ticket,
            title,
            profile,
            harness,
            default_harness,
            base_image,
            digest,
        } = envelope;
        // R25: old-spec compatibility — remove when every task created before
        // Phase B is archived or refreshed; see
        // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
        if environment_source.is_server() && (environment.is_none() || resources.is_none()) {
            return Err(serde::de::Error::custom(
                "a launch spec the server assembled must carry its environment and resources",
            ));
        }
        Ok(Self {
            version,
            workflow_id,
            workflow_version,
            inputs,
            workspace: typed_part("workspace", workspace)?,
            environment: optional_part("environment", environment)?,
            resources: optional_part("resources", resources)?,
            definition,
            ticket,
            title,
            environment_source,
            profile: optional_part("profile", profile)?,
            harness,
            default_harness,
            base_image: optional_part("base_image", base_image)?,
            digest,
        })
    }
}

/// Gives a nested part of the envelope its domain type; the error names it.
fn typed_part<T, E>(field: &'static str, value: serde_json::Value) -> Result<T, E>
where
    T: serde::de::DeserializeOwned,
    E: serde::de::Error,
{
    serde_json::from_value(value).map_err(|error| E::custom(format!("{field}: {error}")))
}

/// [`typed_part`] of an optional part.
fn optional_part<T, E>(
    field: &'static str,
    value: Option<serde_json::Value>,
) -> Result<Option<T>, E>
where
    T: serde::de::DeserializeOwned,
    E: serde::de::Error,
{
    value.map(|value| typed_part(field, value)).transpose()
}

impl TaskLaunchSpec {
    /// Builds a spec whose environment the server assembled, at the current
    /// schema version, and seals it with its digest. `environment` is sealed
    /// too, so its identity always matches.
    ///
    /// Builds the old (R25) shape only; production code makes controller
    /// specs ([`Self::for_controller`]). Kept for tests of old records.
    #[doc(hidden)]
    // R25: old-spec compatibility — remove when every task created before
    // Phase B is archived or refreshed; see
    // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
    pub fn new(
        workflow_id: impl Into<String>,
        workflow_version: u32,
        inputs: serde_json::Value,
        workspace: TaskWorkspace,
        environment: ResolvedEnvironment,
        resources: ResourceProfile,
    ) -> Self {
        let mut spec = Self::unsealed(workflow_id.into(), workflow_version, inputs, workspace);
        spec.environment = Some(environment.sealed());
        spec.resources = Some(resources);
        spec.digest = spec.compute_digest();
        spec
    }

    /// Builds a spec whose environment the controller assembles, sealed with
    /// its definition digest. It carries no environment: the controller
    /// assembles one from `request` at the first start.
    pub fn for_controller(
        workflow_id: impl Into<String>,
        workflow_version: u32,
        inputs: serde_json::Value,
        workspace: TaskWorkspace,
        request: EnvironmentRequest,
    ) -> Self {
        let EnvironmentRequest {
            profile,
            harness,
            default_harness,
            base_image,
            resources,
        } = request;
        let mut spec = Self::unsealed(workflow_id.into(), workflow_version, inputs, workspace);
        spec.environment_source = EnvironmentSource::Controller;
        spec.profile = profile;
        spec.harness = harness;
        spec.default_harness = default_harness;
        spec.base_image = base_image;
        spec.resources = resources;
        spec.digest = spec.compute_digest();
        spec
    }

    fn unsealed(
        workflow_id: String,
        workflow_version: u32,
        inputs: serde_json::Value,
        workspace: TaskWorkspace,
    ) -> Self {
        Self {
            version: LEGACY_SHAPE_LAUNCH_SPEC_VERSION,
            workflow_id,
            workflow_version,
            inputs,
            workspace,
            environment: None,
            resources: None,
            definition: None,
            ticket: None,
            title: None,
            environment_source: EnvironmentSource::Server,
            profile: None,
            harness: None,
            default_harness: None,
            base_image: None,
            digest: String::new(),
        }
    }

    /// Whether the controller assembles this spec's environment.
    pub fn is_controller_environment(&self) -> bool {
        self.environment_source == EnvironmentSource::Controller
    }

    /// The environment the task runs in, when it is known: always for a spec
    /// the server assembled, for a controller spec once the controller
    /// reported it. `None` means "not yet assembled".
    pub fn pinned_environment(&self) -> Option<&ResolvedEnvironment> {
        self.environment.as_ref()
    }

    /// The identity of [`Self::pinned_environment`]; `None` while it is not
    /// assembled.
    pub fn environment_identity(&self) -> Option<&str> {
        self.environment
            .as_ref()
            .map(|environment| environment.identity.as_str())
    }

    /// The environment identity a launch is pinned to besides its digest
    /// (`--environment-digest`): only a controller spec with an environment
    /// has one, since its digest does not cover the environment. A spec the
    /// server assembled is pinned by its digest alone.
    pub fn environment_pin(&self) -> Option<&str> {
        // R25: old-spec compatibility — remove when every task created before
        // Phase B is archived or refreshed; see
        // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
        self.environment_identity()
            .filter(|_| self.is_controller_environment())
    }

    /// Returns the spec with `definition` snapshotted into it, resealed.
    ///
    /// Stored as JSON rather than as the typed definition so the record stays
    /// a plain, comparable value; [`Self::definition`] turns it back.
    pub fn with_definition(
        mut self,
        definition: &WorkflowDefinition,
    ) -> Result<Self, serde_json::Error> {
        self.definition = Some(serde_json::to_value(definition)?);
        self.version = match definition.shape {
            DefinitionShape::Unified => TASK_LAUNCH_SPEC_VERSION,
            DefinitionShape::Legacy => LEGACY_SHAPE_LAUNCH_SPEC_VERSION,
        };
        self.digest = self.compute_digest();
        Ok(self)
    }

    /// Returns the spec with the operator's ticket and title set, resealed.
    pub fn with_labels(mut self, ticket: Option<String>, title: Option<String>) -> Self {
        self.ticket = ticket;
        self.title = title;
        self.digest = self.compute_digest();
        self
    }

    /// Returns the spec with `environment` in place of its own, resealed:
    /// the environment refresh, the one change a sealed spec allows. Every
    /// other field is kept. The digest of a controller spec does not cover
    /// the environment, so it stays as it is.
    pub fn with_environment(mut self, environment: ResolvedEnvironment) -> Self {
        self.environment = Some(environment);
        self.digest = self.compute_digest();
        self
    }

    /// The spec a refresh makes of a spec the server assembled: a controller
    /// spec with the same definition that asks the controller for what the
    /// stored environment holds — its profile (required unless it is the
    /// implicit default), its harness, and a base image the workflow or the
    /// repository chose — and keeps the resources as the request. The
    /// environment stays as it is; the definition digest, which does not
    /// cover it, is resealed. A controller spec is returned as it is.
    // R25: old-spec compatibility — remove when every task created before
    // Phase B is archived or refreshed; see
    // docs/follow-ups/2026-12-12-remove-server-assembled-environment.md
    pub fn into_controller_spec(mut self) -> Self {
        if self.is_controller_environment() {
            return self;
        }
        if let Some(environment) = &self.environment {
            self.profile = Some(ProfileRequest::new(environment.profile.id.clone(), false));
            self.harness = Some(environment.harness.clone());
            self.base_image = environment.base_image.clone().filter(|image| {
                matches!(
                    image.source,
                    ImageSource::Workflow { .. } | ImageSource::Repository { .. }
                )
            });
        }
        self.environment_source = EnvironmentSource::Controller;
        self.digest = self.compute_digest();
        self
    }

    /// Whether `self` is `stored` with only its environment refreshed: the
    /// spec [`Self::with_environment`] makes of `stored` with this
    /// environment. Defined through that reseal, so a field added to the spec
    /// is compared by default.
    pub fn is_environment_refresh_of(&self, stored: &TaskLaunchSpec) -> bool {
        self.environment.as_ref().is_some_and(|environment| {
            stored.clone().with_environment(environment.clone()) == *self
        })
    }

    /// Recomputes the digest from the content fields.
    ///
    /// SHA-256 over the canonical JSON rendering (see
    /// [`canonical_sha256`]): stable across processes, Rust releases and
    /// key insertion order, and — unlike the FNV-1a of version 1 — not
    /// forgeable by a party that can write the record but wants it to keep
    /// matching the digest a controller already accepted.
    ///
    /// The content is the stored form without `digest`. Fields that are
    /// left out of the stored form when unset (labels, the controller-spec
    /// fields) are left out of the digest too, so a spec sealed before them
    /// keeps the digest it already has. A controller spec's digest also
    /// leaves out `environment`: it is the definition digest, and the
    /// environment the controller reports later does not change it.
    pub fn compute_digest(&self) -> String {
        let mut content = serde_json::to_value(self).expect("a launch spec always serializes");
        if let Some(object) = content.as_object_mut() {
            object.remove("digest");
            if self.is_controller_environment() {
                object.remove("environment");
            }
        }
        canonical_sha256(&content)
    }

    /// Checks that the content digest, recomputed here, equals `pinned`: the
    /// digest a controller checked and passed on (KTD3). The spec's own
    /// `digest` field is not trusted, so a body changed under an unchanged
    /// field is refused.
    ///
    /// A controller spec that carries an environment is refused too when the
    /// environment's identity does not match its content: the digest does
    /// not cover it.
    pub fn check_pinned_digest(&self, pinned: &str) -> Result<(), String> {
        let digest = self.compute_digest();
        if digest != pinned {
            return Err(format!(
                "the launch spec has content digest {digest}, not the pinned digest {pinned}"
            ));
        }
        match &self.environment {
            Some(environment)
                if self.is_controller_environment() && !environment.identity_is_valid() =>
            {
                Err(format!(
                    "the environment of the launch spec does not match its identity {}",
                    environment.identity
                ))
            }
            _ => Ok(()),
        }
    }

    /// True when the stored digest matches the content and the environment
    /// identity matches the environment. A controller spec without an
    /// environment yet has only its digest to check; a spec the server
    /// assembled without one is invalid.
    pub fn digest_is_valid(&self) -> bool {
        let environment_valid = match &self.environment {
            Some(environment) => environment.identity_is_valid(),
            None => self.is_controller_environment(),
        };
        self.digest == self.compute_digest() && environment_valid
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> TaskLaunchSpec {
        TaskLaunchSpec::new(
            "wf",
            1,
            serde_json::json!({"ticket": "A-1"}),
            TaskWorkspace::none(),
            ResolvedEnvironment::harness_only("claude"),
            ResourceProfile::new(1000, 1024),
        )
    }

    #[test]
    fn only_an_environment_change_counts_as_a_refresh() {
        let stored = spec();
        let refreshed = stored
            .clone()
            .with_environment(ResolvedEnvironment::harness_only("codex"));
        assert!(refreshed.is_environment_refresh_of(&stored));

        let mut other_inputs = refreshed.clone();
        other_inputs.inputs = serde_json::json!({"ticket": "A-2"});
        let other_inputs = other_inputs.with_environment(refreshed.environment.clone().unwrap());
        let other_title = refreshed.clone().with_labels(None, Some("Other".into()));
        for changed in [other_inputs, other_title] {
            assert!(!changed.is_environment_refresh_of(&stored));
        }
    }

    fn controller_spec() -> TaskLaunchSpec {
        TaskLaunchSpec::for_controller(
            "wf",
            1,
            serde_json::json!({"ticket": "A-1"}),
            TaskWorkspace::none(),
            EnvironmentRequest {
                profile: Some(ProfileRequest::new(DEFAULT_PROFILE, false)),
                default_harness: Some("claude".into()),
                ..EnvironmentRequest::default()
            },
        )
    }

    #[test]
    fn a_controller_spec_keeps_its_digest_when_the_environment_is_pinned() {
        let sealed = controller_spec();
        assert!(sealed.digest_is_valid());
        assert!(sealed.pinned_environment().is_none());

        let pinned = sealed
            .clone()
            .with_environment(ResolvedEnvironment::harness_only("claude"));

        assert_eq!(pinned.digest, sealed.digest);
        assert!(pinned.digest_is_valid());
        assert!(pinned.check_pinned_digest(&sealed.digest).is_ok());
        let stored = serde_json::to_value(&pinned).unwrap();
        assert_eq!(stored["environment_source"], "controller");
        let reread: TaskLaunchSpec = serde_json::from_value(stored).unwrap();
        assert_eq!(reread, pinned);

        // The digest does not cover the environment, its identity does.
        let mut tampered = pinned.clone();
        tampered.environment.as_mut().unwrap().harness = "codex".into();
        assert!(tampered.check_pinned_digest(&sealed.digest).is_err());
        assert!(!tampered.digest_is_valid());
        // A definition change is refused by the digest itself.
        let mut other_inputs = pinned;
        other_inputs.inputs = serde_json::json!({"ticket": "A-2"});
        assert!(other_inputs.check_pinned_digest(&sealed.digest).is_err());
    }

    #[test]
    fn a_server_spec_without_an_environment_does_not_read() {
        let mut stored = serde_json::to_value(spec()).unwrap();
        stored.as_object_mut().unwrap().remove("environment");
        let error = serde_json::from_value::<TaskLaunchSpec>(stored).unwrap_err();
        assert!(error.to_string().contains("environment"), "{error}");
    }
}
