//! An in-process OIDC issuer for tests (feature `test-support`): discovery
//! and the JWKS of one fixed EdDSA test key, and tokens signed with it.

use axum::routing::get;
use axum::{Json, Router};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{json, Value};

/// The fixed EdDSA test key (PKCS#8). Never used outside tests.
const TEST_KEY_PEM: &[u8] = include_bytes!("../tests/fixtures/ed25519-test-key.pem");
/// The public half of [`TEST_KEY_PEM`], base64url (the JWK `x`).
const TEST_KEY_X: &str = "azdoMEdTZv_OJ-X_yUHirT_YKjU14ptcJR2IC30LvVo";
const TEST_KEY_ID: &str = "narsor-test-key";

/// A running fake issuer on `127.0.0.1:<ephemeral>`; it stops with the
/// test's runtime.
#[derive(Debug, Clone)]
pub struct FakeIssuer {
    issuer: String,
}

impl FakeIssuer {
    /// Starts the issuer.
    pub async fn start() -> FakeIssuer {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the fake issuer");
        let issuer = format!("http://{}", listener.local_addr().expect("local address"));
        let document = json!({
            "issuer": issuer,
            "jwks_uri": format!("{issuer}/jwks"),
        });
        let jwks = json!({
            "keys": [{
                "kty": "OKP",
                "crv": "Ed25519",
                "alg": "EdDSA",
                "use": "sig",
                "kid": TEST_KEY_ID,
                "x": TEST_KEY_X,
            }]
        });
        let router = Router::new()
            .route(
                "/.well-known/openid-configuration",
                get(move || async move { Json::<Value>(document) }),
            )
            .route("/jwks", get(move || async move { Json::<Value>(jwks) }));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        FakeIssuer { issuer }
    }

    /// The issuer identifier (`http://127.0.0.1:<port>`).
    pub fn issuer(&self) -> String {
        self.issuer.clone()
    }

    /// An access token for `sub` and `audience` that expires after `ttl`
    /// (a negative `ttl` gives an expired token).
    pub fn token(&self, sub: &str, audience: &str, ttl: chrono::Duration) -> String {
        let now = chrono::Utc::now();
        let claims = json!({
            "iss": self.issuer,
            "sub": sub,
            "aud": audience,
            "iat": (now - chrono::Duration::minutes(10)).timestamp(),
            "exp": (now + ttl).timestamp(),
        });
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(TEST_KEY_ID.to_string());
        let key = EncodingKey::from_ed_pem(TEST_KEY_PEM).expect("the test key parses");
        jsonwebtoken::encode(&header, &claims, &key).expect("sign the test token")
    }
}
