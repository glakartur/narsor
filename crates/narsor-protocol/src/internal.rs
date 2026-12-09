//! Wire types of the internal routes (`/internal/v1/…`) that the platform
//! tools read through the internal listener, behind the per-instance
//! gateway secret.

use serde::{Deserialize, Serialize};

/// `GET /internal/v1/bootstrap-status`: whether the instance has an owner,
/// the claim code while it has none, and its bootstrap controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapStatus {
    /// Whether somebody owns the instance.
    pub claimed: bool,
    /// The one-time claim code, only while the instance is unclaimed.
    pub claim_code: Option<String>,
    /// The backend of `server.bootstrap_enrollment`; `None` without it.
    pub controller: Option<BootstrapControllerStatus>,
}

/// The state of the bootstrap-enrolled controller of one backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapControllerStatus {
    /// The backend.
    pub backend: String,
    /// Where it stands.
    pub state: BootstrapState,
    /// Why, for a person, when the state needs an explanation.
    pub detail: Option<String>,
}

/// Where the bootstrap controller of a backend stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapState {
    /// An unrevoked identity of the backend holds the lease.
    Ready,
    /// An identity exists, but none holds the lease.
    Enrolled,
    /// The code is registered and not redeemed yet.
    Waiting,
    /// No code is registered (the backend is missing or the code file is
    /// unreadable); `detail` says which.
    NotRegistered,
}
