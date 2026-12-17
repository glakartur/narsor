//! Wire types of the internal routes (`/internal/v1/…`) that the platform
//! tools read through the internal listener, behind the per-instance
//! gateway secret.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::api::OwnerMatch;

/// `GET /internal/v1/bootstrap-status`: whether the instance has an owner,
/// the claim code while it has none, and its bootstrap controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapStatus {
    /// Whether somebody owns the instance.
    pub claimed: bool,
    /// The one-time claim code, only while the instance is unclaimed.
    pub claim_code: Option<String>,
    /// The bootstrap controller of `server.bootstrap_enrollment`; `None`
    /// without it.
    pub controller: Option<BootstrapControllerStatus>,
    /// The owner rule in force; absent without one (and from older
    /// servers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_rule: Option<OwnerRuleStatus>,
}

/// The owner rule of an instance, for the admin: its mode and whether a
/// token has matched it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerRuleStatus {
    /// How the rule applies.
    #[serde(rename = "match")]
    pub r#match: OwnerMatch,
    /// Whether the rule has an owner now (always for `every_request`).
    pub bound: bool,
}

/// The state of the server's bootstrap-enrolled controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapControllerStatus {
    /// Where it stands.
    pub state: BootstrapState,
    /// Why, for a person, when the state needs an explanation.
    pub detail: Option<String>,
}

/// Where the bootstrap controller stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapState {
    /// An unrevoked controller identity holds the lease.
    Ready,
    /// An identity exists, but none holds the lease.
    Enrolled,
    /// The code is registered and not redeemed yet.
    Waiting,
    /// No code is registered (the code file is missing or unreadable);
    /// `detail` says why.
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
        /// The `every_request` owner rule: whoever's token matches it is
        /// the owner. Absent otherwise (and from older servers).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner_rule: Option<OwnerRuleIdentity>,
    },
}

/// An `every_request` owner rule: a token of issuer `iss` whose claim
/// `claim` holds `value` is the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerRuleIdentity {
    /// The issuer.
    pub iss: String,
    /// The claim name.
    pub claim: String,
    /// The value the claim must hold.
    pub value: String,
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
            owner_rule: None,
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
                    owner_rule: None,
                },
                r#"{"state":"idle","until":null,"owner":null,"claimed":false}"#,
            ),
            (
                SleepStatus::Idle {
                    until: None,
                    owner: None,
                    claimed: true,
                    owner_rule: Some(OwnerRuleIdentity {
                        iss: "https://issuer".into(),
                        claim: "email".into(),
                        value: "alice@example.com".into(),
                    }),
                },
                r#"{"state":"idle","until":null,"owner":null,"claimed":true,"owner_rule":{"iss":"https://issuer","claim":"email","value":"alice@example.com"}}"#,
            ),
        ];
        for (status, wire) in cases {
            assert_eq!(serde_json::to_string(&status).unwrap(), wire);
            assert_eq!(serde_json::from_str::<SleepStatus>(wire).unwrap(), status);
        }
    }

    #[test]
    fn bootstrap_status_carries_the_owner_rule_only_when_there_is_one() {
        // An older server's answer, and this server's without a rule.
        let old = r#"{"claimed":false,"claim_code":"nsclaim-x","controller":null}"#;
        let status: BootstrapStatus = serde_json::from_str(old).unwrap();
        assert_eq!(status.owner_rule, None);
        assert_eq!(serde_json::to_string(&status).unwrap(), old);

        let ruled = BootstrapStatus {
            claimed: false,
            claim_code: None,
            controller: None,
            owner_rule: Some(OwnerRuleStatus {
                r#match: OwnerMatch::FirstBinding,
                bound: false,
            }),
        };
        assert_eq!(
            serde_json::to_value(&ruled).unwrap()["owner_rule"],
            serde_json::json!({"match": "first_binding", "bound": false})
        );
    }
}
