//! The approved catalogue of an instance: what one version consists of, how
//! a version is named, and the identity of the instance that keeps it.
//!
//! The server stores the manifest beside the files of its version. The
//! digests are made by `narsor_catalog::manifest`, for the client and the
//! server alike.

use std::collections::BTreeMap;
use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{RuntimeKind, TaskImageRecord};

/// The only format of [`CatalogueManifest`] this build reads and writes.
pub const CATALOGUE_MANIFEST_FORMAT: u32 = 1;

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
    /// The image of each runtime. A runtime has none when the catalogue does
    /// not define it, or when the controller runs no images.
    pub images: BTreeMap<RuntimeKind, TaskImageRecord>,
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
