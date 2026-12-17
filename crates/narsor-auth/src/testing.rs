//! An in-process OIDC issuer for tests (feature `test-support`): discovery
//! and the JWKS of one fixed EdDSA test key, tokens signed with it, and the
//! login of one confidential client (`client_secret_basic` and PKCE).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use axum::extract::{Form, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use narsor_shared::pkce;
use serde_json::{json, Value};

/// The fixed EdDSA test key (PKCS#8). Never used outside tests.
const TEST_KEY_PEM: &[u8] = include_bytes!("../tests/fixtures/ed25519-test-key.pem");
/// The public half of [`TEST_KEY_PEM`], base64url (the JWK `x`).
const TEST_KEY_X: &str = "azdoMEdTZv_OJ-X_yUHirT_YKjU14ptcJR2IC30LvVo";
const TEST_KEY_ID: &str = "narsor-test-key";

/// The confidential client of every fake issuer.
pub const CLIENT_ID: &str = "narsor-gateway";
pub const CLIENT_SECRET: &str = "fake-issuer-client-secret";
/// Who signs in, and the audience of their access tokens.
pub const LOGIN_SUBJECT: &str = "alice";
pub const LOGIN_AUDIENCE: &str = "narsor";

/// How the issuer treats the next logins; change it with
/// [`FakeIssuer::login`].
#[derive(Debug)]
pub struct FakeLogin {
    /// Whether a login gives a refresh token.
    pub refresh_tokens: bool,
    /// The user presses "cancel".
    pub denies: bool,
    /// The ID token lacks the nonce of the authorization request.
    pub forgets_nonce: bool,
    /// The answer to every refresh, instead of new tokens.
    pub refresh_error: Option<(StatusCode, &'static str)>,
    /// The answer of the revocation endpoint; `None`: there is none.
    pub revocation: Option<StatusCode>,
    /// The query of every authorization request.
    pub authorizations: Vec<BTreeMap<String, String>>,
    /// Every form the token endpoint got, with right credentials or not.
    pub token_forms: Vec<BTreeMap<String, String>>,
    /// Every revoked token.
    pub revoked: Vec<String>,
    codes: HashMap<String, BTreeMap<String, String>>,
    counter: u32,
}

/// A running fake issuer on `127.0.0.1:<ephemeral>`; it stops with the
/// test's runtime.
#[derive(Debug, Clone)]
pub struct FakeIssuer {
    issuer: String,
    login: Arc<Mutex<FakeLogin>>,
}

impl FakeIssuer {
    /// Starts the issuer.
    pub async fn start() -> FakeIssuer {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the fake issuer");
        let issuer = FakeIssuer {
            issuer: format!("http://{}", listener.local_addr().expect("local address")),
            login: Arc::new(Mutex::new(FakeLogin {
                refresh_tokens: true,
                denies: false,
                forgets_nonce: false,
                refresh_error: None,
                revocation: Some(StatusCode::OK),
                authorizations: Vec::new(),
                token_forms: Vec::new(),
                revoked: Vec::new(),
                codes: HashMap::new(),
                counter: 0,
            })),
        };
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
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(move || async move { Json::<Value>(jwks) }))
            .route("/authorize", get(authorize))
            .route("/token", post(token))
            .route("/revoke", post(revoke))
            .with_state(issuer.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        issuer
    }

    /// The issuer identifier (`http://127.0.0.1:<port>`).
    pub fn issuer(&self) -> String {
        self.issuer.clone()
    }

    /// The login's switches and records.
    pub fn login(&self) -> MutexGuard<'_, FakeLogin> {
        self.login.lock().expect("the fake login")
    }

    /// An access token for `sub` and `audience` that expires after `ttl`
    /// (a negative `ttl` gives an expired token).
    pub fn token(&self, sub: &str, audience: &str, ttl: chrono::Duration) -> String {
        self.sign(sub, audience, ttl, json!({}))
    }

    /// Like [`FakeIssuer::token`], with `extra` claims (a JSON object) in
    /// the payload.
    pub fn token_with_claims(
        &self,
        sub: &str,
        audience: &str,
        ttl: chrono::Duration,
        extra: Value,
    ) -> String {
        self.sign(sub, audience, ttl, extra)
    }

    fn sign(&self, sub: &str, audience: &str, ttl: chrono::Duration, extra: Value) -> String {
        let now = chrono::Utc::now();
        let mut claims = json!({
            "iss": self.issuer,
            "sub": sub,
            "aud": audience,
            "iat": (now - chrono::Duration::minutes(10)).timestamp(),
            "exp": (now + ttl).timestamp(),
        });
        for (name, value) in extra.as_object().into_iter().flatten() {
            claims[name] = value.clone();
        }
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(TEST_KEY_ID.to_string());
        let key = EncodingKey::from_ed_pem(TEST_KEY_PEM).expect("the test key parses");
        jsonwebtoken::encode(&header, &claims, &key).expect("sign the test token")
    }
}

async fn discovery(State(issuer): State<FakeIssuer>) -> Json<Value> {
    let url = &issuer.issuer;
    let mut document = json!({
        "issuer": url,
        "jwks_uri": format!("{url}/jwks"),
        "authorization_endpoint": format!("{url}/authorize"),
        "token_endpoint": format!("{url}/token"),
        "token_endpoint_auth_methods_supported": ["client_secret_basic"],
    });
    if issuer.login().revocation.is_some() {
        document["revocation_endpoint"] = json!(format!("{url}/revoke"));
    }
    Json(document)
}

/// Signs [`LOGIN_SUBJECT`] in at once and sends the browser back.
async fn authorize(
    State(issuer): State<FakeIssuer>,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    let mut login = issuer.login();
    login.counter += 1;
    let code = format!("provider-code-{}", login.counter);
    let outcome = if login.denies {
        "error=access_denied".to_string()
    } else {
        format!("code={code}")
    };
    let location = format!(
        "{}?{outcome}&state={}",
        params["redirect_uri"], params["state"]
    );
    login.authorizations.push(params.clone());
    login.codes.insert(code, params);
    (StatusCode::FOUND, [(header::LOCATION, location)]).into_response()
}

fn authenticated(headers: &HeaderMap) -> bool {
    let expected =
        base64::engine::general_purpose::STANDARD.encode(format!("{CLIENT_ID}:{CLIENT_SECRET}"));
    headers
        .get(header::AUTHORIZATION)
        .is_some_and(|value| *value == format!("Basic {expected}"))
}

fn oauth_error(status: StatusCode, error: &str) -> Response {
    (status, Json(json!({ "error": error }))).into_response()
}

async fn token(
    State(issuer): State<FakeIssuer>,
    headers: HeaderMap,
    Form(form): Form<BTreeMap<String, String>>,
) -> Response {
    let mut login = issuer.login();
    login.token_forms.push(form.clone());
    if !authenticated(&headers) {
        return oauth_error(StatusCode::UNAUTHORIZED, "invalid_client");
    }
    let field = |name: &str| form.get(name).map(String::as_str).unwrap_or_default();
    let hour = chrono::Duration::hours(1);
    let mut answer = json!({"token_type": "Bearer", "expires_in": 3600});
    if let (Some((status, error)), "refresh_token") = (login.refresh_error, field("grant_type")) {
        return oauth_error(status, error);
    }
    match field("grant_type") {
        "authorization_code" => {
            let Some(asked) = login.codes.remove(field("code")) else {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant");
            };
            if asked["code_challenge"] != pkce::challenge(field("code_verifier"))
                || asked["redirect_uri"] != field("redirect_uri")
            {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant");
            }
            let nonce = if login.forgets_nonce {
                json!({})
            } else {
                json!({ "nonce": asked["nonce"] })
            };
            answer["id_token"] = json!(issuer.sign(LOGIN_SUBJECT, CLIENT_ID, hour, nonce));
            if login.refresh_tokens {
                answer["refresh_token"] = json!("refresh-1");
            }
        }
        "refresh_token" if field("refresh_token") == "refresh-1" => {}
        _ => return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant"),
    }
    login.counter += 1;
    let unique = json!({ "jti": login.counter });
    answer["access_token"] = json!(issuer.sign(LOGIN_SUBJECT, LOGIN_AUDIENCE, hour, unique));
    Json(answer).into_response()
}

async fn revoke(
    State(issuer): State<FakeIssuer>,
    headers: HeaderMap,
    Form(form): Form<BTreeMap<String, String>>,
) -> Response {
    let mut login = issuer.login();
    if !authenticated(&headers) {
        return oauth_error(StatusCode::UNAUTHORIZED, "invalid_client");
    }
    match login.revocation {
        Some(status) if status.is_success() => {
            login.revoked.extend(form.get("token").cloned());
            status.into_response()
        }
        Some(status) => oauth_error(status, "unsupported_token_type"),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
