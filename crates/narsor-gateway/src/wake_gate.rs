//! Who may wake a sleeping instance: its owner — or, while it has none
//! recorded (never claimed, or scaled down by hand), anyone with a valid
//! token of the issuer, so the claim can happen. Checked with the server's
//! own verifier ([`narsor_auth::oidc`]).

use axum::http::HeaderValue;
use narsor_auth::oidc::OidcVerifier;
use narsor_protocol::internal::OwnerIdentity;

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
    owner: Option<&OwnerIdentity>,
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
        Some(owner)
            if owner.iss != verified.identity.issuer || owner.sub != verified.identity.subject =>
        {
            Err(WakeRefusal::NotOwner)
        }
        _ => Ok(()),
    }
}

/// The token of an `Authorization: Bearer <token>` value.
fn bearer(value: &str) -> Option<&str> {
    let (scheme, token) = value.trim().split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}
