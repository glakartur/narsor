//! PKCE (RFC 7636, `S256` only) and the `state` value.

use base64::Engine as _;
use sha2::Digest as _;

/// 32 random bytes, base64url without padding (43 characters): a PKCE
/// verifier or an authorization request's `state`.
pub(super) fn random_token() -> String {
    let bytes: [u8; 32] = rand::random();
    base64url(&bytes)
}

/// The `S256` challenge of `verifier`.
pub(super) fn challenge(verifier: &str) -> String {
    base64url(&sha2::Sha256::digest(verifier.as_bytes()))
}

pub(super) fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_challenge_is_the_rfc_7636_example() {
        // RFC 7636, appendix B.
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
}
