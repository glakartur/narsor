//! The approved catalogue of an instance: what one version consists of, how
//! a version is named, and the identity of the instance that keeps it.
//!
//! The server stores the manifest beside the files of its version. The
//! digests are made by `narsor_catalog::manifest`, for the client and the
//! server alike.
//!
//! The owner's routes, on the public listener only:
//!
//! | Route | Body | Answer |
//! | --- | --- | --- |
//! | `GET /control/v1/catalogue` | none | [`CatalogueStatusResponse`] |
//! | `GET /control/v1/catalogue/versions/{number}` | none | [`CatalogueVersionResponse`]; `404` when its files are gone |
//! | `POST /control/v1/catalogue/versions` | [`CatalogueCommitRequest`] | [`CatalogueCommitResponse`] |
//! | `POST /control/v1/catalogue/restore` | [`CatalogueRestoreRequest`] | [`CatalogueCommitResponse`] |
//!
//! The two `POST` routes refuse with a [`CatalogueRefusal`].

use std::collections::BTreeMap;
use std::fmt;

use base64::display::Base64Display;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{ImageCapability, RuntimeKey, TaskImageRecord};

/// The only format of [`CatalogueManifest`] this build reads and writes.
pub const CATALOGUE_MANIFEST_FORMAT: u32 = 1;

/// The most bytes all files of a catalogue have together, for the client
/// and the server. More than one catalog set may have (20 MiB). The server
/// keeps two versions and writes a third beside them.
pub const MAX_CATALOGUE_BYTES: u64 = 32 * 1024 * 1024;

/// The largest body of a commit, which every proxy before the server must
/// let through too. Base64 makes a third more of the files (43 MiB); the
/// rest is for the paths, the hashes and the image records.
pub const MAX_CATALOGUE_COMMIT_BODY: usize = 48 * 1024 * 1024;

/// The refusal of a commit or a restore whose expected version is not the
/// active one ([`CatalogueRefusal::active`]).
pub const CATALOGUE_NOT_CURRENT_CODE: &str = "catalogue_not_current";

/// The refusal of files that are not a valid catalogue, or not those of the
/// manifest ([`CatalogueRefusal::problems`]).
pub const CATALOGUE_INVALID_CODE: &str = "catalogue_invalid";

/// The refusal of a catalogue over [`MAX_CATALOGUE_BYTES`] or a body over
/// [`MAX_CATALOGUE_COMMIT_BODY`].
pub const CATALOGUE_TOO_LARGE_CODE: &str = "catalogue_too_large";

/// The refusal of a restore when the active version is the first one.
pub const CATALOGUE_NO_PREVIOUS_CODE: &str = "catalogue_no_previous";

/// One file of a catalogue version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogueFile {
    /// SHA-256 of the bytes, 64 lower-case hex digits.
    pub sha256: String,
    /// Whether the owner may execute the file.
    pub executable: bool,
}

/// Where the copy of a catalog set came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogueSetOrigin {
    /// The repository, without credentials.
    pub repository: String,
    /// The registered ref; `None` means the default branch.
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    /// The commit that was fetched.
    pub commit: String,
}

/// What an approval activates: everything in a version that does not depend
/// on when it was approved.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogueContent {
    /// Every file, by its path relative to the catalogue.
    pub files: BTreeMap<String, CatalogueFile>,
    /// The origin of each set copy, by prefix.
    pub sets: BTreeMap<String, CatalogueSetOrigin>,
    /// The image of each runtime: the owner's and those of the catalog
    /// sets. A runtime has none when the catalogue does not define it, or
    /// when the controller runs no images.
    pub images: BTreeMap<RuntimeKey, TaskImageRecord>,
}

/// A version by its number and the digest of its manifest. The number alone
/// names no version: a server restored from a copy gives it again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogueVersionId {
    pub number: u64,
    /// `sha256:` digest of the [`CatalogueManifest`].
    pub manifest_digest: String,
}

impl fmt::Display for CatalogueVersionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "version {} ({})", self.number, self.manifest_digest)
    }
}

/// A complete version of the catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogueManifest {
    /// [`CATALOGUE_MANIFEST_FORMAT`].
    pub format: u32,
    /// Assigned by the server; one higher with every activation.
    pub number: u64,
    /// The version that was active before; `None` for the first one.
    pub base: Option<CatalogueVersionId>,
    pub activated_at: DateTime<Utc>,
    pub content: CatalogueContent,
}

/// What the server keeps of every version, also after its files are gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogueVersionRecord {
    pub id: CatalogueVersionId,
    /// The version the commit expected to be active. With `content_digest`
    /// it recognizes a repeated commit.
    pub base: Option<CatalogueVersionId>,
    /// `sha256:` digest of the [`CatalogueContent`].
    pub content_digest: String,
    pub activated_at: DateTime<Utc>,
}

/// The identity a server gives itself once. An address can change and can be
/// used again, so a client keeps its state of an instance by this id.
///
/// Always 32 lower-case hex digits: a client uses it in paths, and accepts
/// nothing else from a server.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct InstanceId(String);

impl InstanceId {
    const DIGITS: usize = 32;

    /// A new random id.
    pub fn generate() -> Self {
        Self(uuid::Uuid::new_v4().simple().to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for InstanceId {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let is_id = text.len() == Self::DIGITS
            && text
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        if is_id {
            Ok(Self(text))
        } else {
            Err(format!(
                "an instance id has {} lower-case hex digits",
                Self::DIGITS
            ))
        }
    }
}

impl From<InstanceId> for String {
    fn from(id: InstanceId) -> Self {
        id.0
    }
}

impl fmt::Display for InstanceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The bytes of one file; base64 on the wire.
#[derive(Clone, PartialEq, Eq)]
pub struct CatalogueFileBytes(pub Vec<u8>);

/// Without the content: a log must not hold a whole catalogue.
impl fmt::Debug for CatalogueFileBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} bytes", self.0.len())
    }
}

impl Serialize for CatalogueFileBytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&Base64Display::new(&self.0, &STANDARD))
    }
}

impl<'de> Deserialize<'de> for CatalogueFileBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        /// Decodes the text where it is, without a copy of it.
        struct Base64Text;

        impl serde::de::Visitor<'_> for Base64Text {
            type Value = CatalogueFileBytes;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the bytes of a file as base64 text")
            }

            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Self::Value, E> {
                STANDARD
                    .decode(text)
                    .map(CatalogueFileBytes)
                    .map_err(|error| E::custom(format!("a file is not base64: {error}")))
            }
        }

        deserializer.deserialize_str(Base64Text)
    }
}

/// `GET /control/v1/catalogue`: which version is active, which ones were,
/// and what images the controller can run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogueStatusResponse {
    pub instance_id: InstanceId,
    /// Every version that was ever active, oldest first; the last one is
    /// active. Empty before the first approval. The files are kept only of
    /// the last two.
    pub history: Vec<CatalogueVersionRecord>,
    /// The manifest of the active version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<CatalogueManifest>,
    /// What the controller of the instance can run, as in
    /// [`TaskImageStatus::target`](super::TaskImageStatus::target); `None`
    /// while no controller has reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<ImageCapability>,
    /// Whether the engine of that controller answers, as in
    /// [`TaskImageStatus::docker_answers`](super::TaskImageStatus::docker_answers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker_answers: Option<bool>,
}

impl CatalogueStatusResponse {
    /// How the active version is named.
    pub fn active_id(&self) -> Option<&CatalogueVersionId> {
        self.history.last().map(|record| &record.id)
    }
}

/// `GET /control/v1/catalogue/versions/{number}`: a complete version, the
/// active or the previous one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogueVersionResponse {
    pub id: CatalogueVersionId,
    pub manifest: CatalogueManifest,
    /// The files of the manifest, by path.
    pub files: BTreeMap<String, CatalogueFileBytes>,
}

/// `POST /control/v1/catalogue/versions`: makes a complete catalogue the
/// active version. The same request again changes nothing and gets the same
/// version, so a client may repeat it after a lost answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogueCommitRequest {
    /// The version the approval compared with; `None`: there was none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<CatalogueVersionId>,
    pub content: CatalogueContent,
    /// Exactly the files of [`Self::content`], by path.
    pub files: BTreeMap<String, CatalogueFileBytes>,
}

/// `POST /control/v1/catalogue/restore`: activates the files and images of
/// the version before `expected` again, as a new version. Safe to repeat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogueRestoreRequest {
    /// The version the owner saw as the active one.
    pub expected: CatalogueVersionId,
}

/// A commit or a restore that succeeded, now or at an earlier try.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogueCommitResponse {
    /// The version the request made.
    pub version: CatalogueVersionRecord,
    /// The version that is active now: a newer one when the request is a
    /// late repeat.
    pub active: CatalogueVersionId,
}

impl CatalogueCommitResponse {
    /// Whether the version of the request is the active one.
    pub fn is_active(&self) -> bool {
        self.version.id == self.active
    }
}

/// Why a commit or a restore changed nothing. A client that knows only
/// [`RequestErrorResponse`](crate::api::RequestErrorResponse) reads it too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogueRefusal {
    pub code: String,
    pub message: String,
    /// With [`CATALOGUE_NOT_CURRENT_CODE`]: the version that is active;
    /// `None` when none is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<CatalogueVersionId>,
    /// With [`CATALOGUE_INVALID_CODE`]: every problem.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<CatalogueProblem>,
}

impl CatalogueRefusal {
    /// The refusal of a commit over the size limit, the same from the client
    /// before it sends one and from the server.
    pub fn too_large() -> Self {
        Self {
            code: CATALOGUE_TOO_LARGE_CODE.to_string(),
            message: format!(
                "the catalogue is too large: its files may have {} MiB together, and the \
                 request {} MiB",
                MAX_CATALOGUE_BYTES / (1024 * 1024),
                MAX_CATALOGUE_COMMIT_BODY / (1024 * 1024)
            ),
            active: None,
            problems: Vec::new(),
        }
    }
}

impl fmt::Display for CatalogueRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// One problem of a catalogue. The texts are as the files and their names
/// hold them: who shows them makes control characters visible first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogueProblem {
    /// The path, relative to the catalogue.
    pub file: String,
    /// The prefix of the catalog set the file is from; `None`: the owner's
    /// folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<String>,
    /// The item the file belongs to, when it belongs to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<CatalogueProblemItem>,
    pub reason: String,
}

/// The item of a [`CatalogueProblem`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogueProblemItem {
    /// `workflow`, `automation`, `queue`, `repository`, `profile`,
    /// `runtime` or `component`.
    pub kind: String,
    /// The name, `<prefix>/<name>` for an item of a set.
    pub name: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::RuntimeKind;

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn record(image: &str) -> String {
        format!(
            r#"{{"version":1,"image":{{"kind":"registry","reference":"ghcr.io/acme/{image}@{DIGEST}"}},"user":"1000:1000","base":{{"reference":"debian:trixie-slim"}},"definition_hash":"{hash}"}}"#,
            hash = "ab".repeat(32)
        )
    }

    /// The digest of a stored version is taken over these bytes: a manifest
    /// of the previous version must read and write back unchanged.
    #[test]
    fn a_manifest_of_two_owner_images_serializes_as_before() {
        let written = format!(
            r#"{{"files":{{}},"sets":{{}},"images":{{"runner":{},"automation":{}}}}}"#,
            record("task"),
            record("automation")
        );
        let content: CatalogueContent = serde_json::from_str(&written).unwrap();
        assert_eq!(serde_json::to_string(&content).unwrap(), written);
    }

    #[test]
    fn owner_images_come_before_set_images_in_the_written_map() {
        let record: TaskImageRecord = serde_json::from_str(&record("task")).unwrap();
        let content = CatalogueContent {
            images: [
                RuntimeKey::of_set("team", RuntimeKind::Runner),
                RuntimeKey::owner(RuntimeKind::Automation),
                RuntimeKey::owner(RuntimeKind::Runner),
            ]
            .into_iter()
            .map(|key| (key, record.clone()))
            .collect(),
            ..CatalogueContent::default()
        };
        let text = serde_json::to_string(&content).unwrap();
        let at = |key: &str| text.find(&format!("\"{key}\":{{")).unwrap();
        assert!(at("runner") < at("automation"), "{text}");
        assert!(at("automation") < at("team/runner"), "{text}");
    }
}
