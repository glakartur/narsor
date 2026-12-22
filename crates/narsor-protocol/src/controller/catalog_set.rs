//! The shared catalog sets of the owner (`/control/v1/catalog-sets`): the
//! registered sets with what their local copy is and how their updates go,
//! and the "update now" request.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// One registered set: its copy, its last and next update, and its problems.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogSetView {
    /// The prefix the set is registered under (`team` in `team/review`).
    pub prefix: String,
    /// The name the set file gives; `None` without a copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The description the set file gives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The repository URL, without credentials.
    pub url: String,
    /// The registered branch, tag or commit; `None`: the default branch.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    /// The commit of the copy in use; `None` without a copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// When the copy in use was fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
    /// When the last update attempt ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_attempt_at: Option<DateTime<Utc>>,
    /// When the set is due for its next update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_at: Option<DateTime<Utc>>,
    /// The owner asked for an update that has not started yet, or that
    /// started before the request.
    #[serde(default)]
    pub requested: bool,
    /// An update of the set runs now.
    #[serde(default)]
    pub updating: bool,
    /// The problems of the registration and of the last attempt.
    #[serde(default)]
    pub problems: Vec<String>,
}

/// `GET /control/v1/catalog-sets` and the answer of
/// `POST /control/v1/catalog-sets/update`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogSetListResponse {
    /// By prefix.
    pub sets: Vec<CatalogSetView>,
    /// The problems of the registration file (`catalog-sets.yaml`).
    #[serde(default)]
    pub problems: Vec<String>,
}

/// `POST /control/v1/catalog-sets/update`: update one set, or every
/// registered set when `prefix` is `None`. The answer does not wait for the
/// update.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CatalogSetUpdateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

/// `POST /control/v1/catalog-sets/forget-host-key`: forget the SSH host key
/// that the server recorded for a host of a set fetch, so the next fetch
/// records the key the host has now.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CatalogSetForgetHostKeyRequest {
    /// The host as `ssh` names it: `host` for port 22, `[host]:port` for
    /// another port.
    pub host: String,
}

/// The answer of `POST /control/v1/catalog-sets/forget-host-key`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CatalogSetForgetHostKeyResponse {
    /// The host as `ssh` names it.
    pub host: String,
    /// Whether a key was recorded and is now forgotten; `false`: no key
    /// was recorded, and nothing changed.
    pub forgotten: bool,
}
