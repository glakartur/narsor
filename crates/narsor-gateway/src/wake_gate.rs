//! Who may wake a sleeping instance: its owner (one identity, or every
//! token an owner rule admits) — or, while it has none recorded (never
//! claimed, or scaled down by hand), anyone with a valid token of the
//! issuer, so the claim can happen. Checked with the server's own verifier ([`narsor_auth::oidc`]).

use axum::http::HeaderValue;
use narsor_auth::oidc::{OidcVerifier, VerifiedToken};
use narsor_protocol::internal::{OwnerIdentity, OwnerRuleIdentity};

/// The owner of an instance: one identity, or — with an `every_request`
/// owner rule — every token of the issuer whose claim holds the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    /// The identity `(iss, sub)` that claimed the instance.
    Identity(OwnerIdentity),
    /// The rule `(iss, claim, value)`.
    Rule(OwnerRuleIdentity),
}

impl Owner {
    /// The owner a sleep status names: the rule when there is one.
    pub fn from_status(
        owner: Option<&OwnerIdentity>,
        owner_rule: Option<&OwnerRuleIdentity>,
    ) -> Option<Owner> {
        owner_rule
            .cloned()
            .map(Owner::Rule)
            .or_else(|| owner.cloned().map(Owner::Identity))
    }

    /// Whether `token` is this owner's.
    fn admits(&self, token: &VerifiedToken) -> bool {
        match self {
            Owner::Identity(owner) => {
                owner.iss == token.identity.issuer && owner.sub == token.identity.subject
            }
            Owner::Rule(rule) => {
                rule.iss == token.identity.issuer && token.claim_matches(&rule.claim, &rule.value)
            }
        }
    }
}

/// Why a request may not wake the instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeRefusal {
    /// No valid token (`401`).
    Unauthenticated,
    /// A valid token of someone else (`403`).
    NotOwner,
}

/// Whether the bearer of `authorization` may wake an instance owned by
/// `owner`.
pub async fn may_wake(
    verifier: &OidcVerifier,
    authorization: Option<&HeaderValue>,
    owner: Option<&Owner>,
) -> Result<(), WakeRefusal> {
    let token = authorization
        .and_then(|value| value.to_str().ok())
        .and_then(bearer)
        .ok_or(WakeRefusal::Unauthenticated)?;
    let verified = verifier
        .verify(token)
        .await
        .map_err(|_| WakeRefusal::Unauthenticated)?;
    match owner {
        Some(owner) if !owner.admits(&verified) => Err(WakeRefusal::NotOwner),
        _ => Ok(()),
    }
}

/// The token of an `Authorization: Bearer <token>` value.
fn bearer(value: &str) -> Option<&str> {
    let (scheme, token) = value.trim().split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}
