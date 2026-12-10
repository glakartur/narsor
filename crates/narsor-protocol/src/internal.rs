//! Wire types of the internal routes (`/internal/v1/…`) that the platform
//! tools read through the internal listener, behind the per-instance
//! gateway secret.

use chrono::{DateTime, Utc};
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

/// `GET /internal/v1/sleep-status`: whether the instance may sleep (the
/// gateway's question, on the internal listener only).
pub const SLEEP_STATUS_PATH: &str = "/internal/v1/sleep-status";

/// The `code` of the gateway's `503` while it wakes an instance: the
/// request was not forwarded, so a retry is safe for every method.
pub const INSTANCE_WAKING_CODE: &str = "instance_waking";

/// The `message` that goes with [`INSTANCE_WAKING_CODE`].
pub const INSTANCE_WAKING_MESSAGE: &str = "Waking the instance…";

/// Whether the instance may sleep.
///
/// `{"state":"busy"}`, or
/// `{"state":"idle","until":<RFC 3339|null>,"owner":{"iss":…,"sub":…}|null,"claimed":<bool>}`
/// — `until` and `owner` are always present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum SleepStatus {
    /// Something runs or waits for a runner.
    Busy,
    /// Nothing runs.
    Idle {
        /// When the earliest timer is due; `None`: no timer.
        until: Option<DateTime<Utc>>,
        /// The owner, `None` while the instance is unclaimed.
        owner: Option<OwnerIdentity>,
        /// Whether somebody owns the instance.
        claimed: bool,
    },
}

/// An OIDC identity: issuer and subject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerIdentity {
    /// The issuer.
    pub iss: String,
    /// The subject.
    pub sub: String,
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn sleep_status_wire_shape_is_exact() {
        let idle = SleepStatus::Idle {
            until: Some(chrono::Utc.with_ymd_and_hms(2026, 12, 9, 10, 0, 0).unwrap()),
            owner: Some(OwnerIdentity {
                iss: "https://issuer".into(),
                sub: "alice".into(),
            }),
            claimed: true,
        };
        let cases = [
            (SleepStatus::Busy, r#"{"state":"busy"}"#),
            (
                idle,
                r#"{"state":"idle","until":"2026-12-09T10:00:00Z","owner":{"iss":"https://issuer","sub":"alice"},"claimed":true}"#,
            ),
            (
                SleepStatus::Idle {
                    until: None,
                    owner: None,
                    claimed: false,
                },
                r#"{"state":"idle","until":null,"owner":null,"claimed":false}"#,
            ),
        ];
        for (status, wire) in cases {
            assert_eq!(serde_json::to_string(&status).unwrap(), wire);
            assert_eq!(serde_json::from_str::<SleepStatus>(wire).unwrap(), status);
        }
    }
}
