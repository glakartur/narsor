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

    let refused = [
        ("another audience", fake.token("alice", "elsewhere", hour)),
        (
            "an expired token",
            fake.token("alice", "narsor-api", chrono::Duration::minutes(-5)),
        ),
        ("another issuer", other.token("alice", "narsor-api", hour)),
    ];
    for (case, token) in refused {
        assert!(verifier.verify(&token).await.is_err(), "{case} verified");
    }
}
