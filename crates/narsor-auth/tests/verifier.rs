//! The verifier accepts exactly the tokens of its issuer and audience.

use narsor_auth::oidc::{OidcIdentity, OidcSettings, OidcVerifier};
use narsor_auth::testing::FakeIssuer;

#[tokio::test]
async fn accepts_only_tokens_of_the_issuer_and_audience() {
    let fake = FakeIssuer::start().await;
    let other = FakeIssuer::start().await;
    let verifier = OidcVerifier::new(OidcSettings::new(fake.issuer(), "narsor-api")).unwrap();
    let hour = chrono::Duration::hours(1);

    let accepted = verifier
        .verify(&fake.token("alice", "narsor-api", hour))
        .await
        .expect("a token of the issuer for the audience verifies");
    assert_eq!(accepted.identity, OidcIdentity::new(fake.issuer(), "alice"));

    let with_claims = fake.token_with_claims(
        "alice",
        "narsor-api",
        hour,
        serde_json::json!({"email": "alice@example.com", "email_verified": true, "groups": ["a"]}),
    );
    let accepted = verifier
        .verify(&with_claims)
        .await
        .expect("a token with extra claims verifies");
    assert_eq!(accepted.claim("email"), Some("alice@example.com"));
    assert!(accepted.claim_matches("email", "alice@example.com"));
    assert_eq!(
        accepted.claim("groups"),
        None,
        "only a string claim is read"
    );

    // The signature of another payload: the claims are never trusted.
    let (head, _) = with_claims.rsplit_once('.').unwrap();
    let other_signature = fake.token("alice", "narsor-api", hour);
    let tampered = format!("{head}.{}", other_signature.rsplit_once('.').unwrap().1);

    let refused = [
        ("another audience", fake.token("alice", "elsewhere", hour)),
        (
            "an expired token",
            fake.token("alice", "narsor-api", chrono::Duration::minutes(-5)),
        ),
        ("another issuer", other.token("alice", "narsor-api", hour)),
        ("a signature of another payload", tampered),
    ];
    for (case, token) in refused {
        assert!(verifier.verify(&token).await.is_err(), "{case} verified");
    }
}
