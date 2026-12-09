//! An in-process fake OIDC issuer for the `narsor-cli auth login` tests:
//! discovery, authorization (with PKCE), token (authorization code, refresh
//! with optional rotation and reuse detection, device code), device
//! authorization and revocation. Ephemeral port, no global state.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use axum::extract::{Form, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use serde_json::{json, Value};
use sha2::Digest as _;

/// What the fake issuer offers.
#[derive(Debug, Clone)]
pub struct FakeIssuerOptions {
    /// Whether discovery lists a device authorization endpoint.
    pub device: bool,
    /// Whether a refresh answers a new refresh token and refuses a reused one
    /// (revoking the whole family, as Auth0 and Entra do).
    pub rotate_refresh_tokens: bool,
    /// The `expires_in` of every access token, in seconds.
    pub access_token_lifetime: i64,
    /// Appended to the issuer in the discovery document's `issuer`.
    pub document_issuer_suffix: &'static str,
}

impl Default for FakeIssuerOptions {
    fn default() -> Self {
        Self {
            device: false,
            rotate_refresh_tokens: false,
            access_token_lifetime: 3600,
            document_issuer_suffix: "",
        }
    }
}

#[derive(Default)]
struct IssuerState {
    authorize_params: Vec<BTreeMap<String, String>>,
    /// code → (challenge, redirect_uri)
    codes: HashMap<String, (String, String)>,
    token_calls: HashMap<String, usize>,
    /// refresh token → family
    refresh_tokens: HashMap<String, u64>,
    used_refresh_tokens: HashSet<String>,
    revoked_families: HashSet<u64>,
    refuse_refresh: bool,
    issued_access_tokens: Vec<String>,
    revocations: Vec<String>,
    device_polls: usize,
    device_approved: bool,
    counter: u64,
}

/// A running fake issuer; it stops with the test's runtime.
#[derive(Clone)]
pub struct FakeIssuer {
    issuer: String,
    state: Arc<Mutex<IssuerState>>,
}

#[derive(Clone)]
struct App {
    issuer: String,
    options: FakeIssuerOptions,
    state: Arc<Mutex<IssuerState>>,
}

impl FakeIssuer {
    pub async fn start(options: FakeIssuerOptions) -> FakeIssuer {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(IssuerState::default()));
        let app = App {
            issuer: issuer.clone(),
            options,
            state: Arc::clone(&state),
        };
        let router = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/authorize", get(authorize))
            .route("/token", post(token))
            .route("/device", post(device))
            .route("/revoke", post(revoke))
            .with_state(app);
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        FakeIssuer { issuer, state }
    }

    pub fn issuer(&self) -> String {
        self.issuer.clone()
    }

    /// The query of every authorization request, in order.
    pub fn authorize_params(&self) -> Vec<BTreeMap<String, String>> {
        self.state.lock().unwrap().authorize_params.clone()
    }

    /// How many token requests of this `grant_type` arrived.
    pub fn token_calls(&self, grant: &str) -> usize {
        *self
            .state
            .lock()
            .unwrap()
            .token_calls
            .get(grant)
            .unwrap_or(&0)
    }

    /// The person approves the device code on their phone.
    pub fn approve_device(&self) {
        self.state.lock().unwrap().device_approved = true;
    }

    /// Every refresh from now on answers `invalid_grant` (a revoked login).
    pub fn refuse_refresh(&self) {
        self.state.lock().unwrap().refuse_refresh = true;
    }

    /// Every access token issued so far.
    pub fn issued_access_tokens(&self) -> Vec<String> {
        self.state.lock().unwrap().issued_access_tokens.clone()
    }

    /// The tokens revoked on `/revoke`, in order.
    pub fn revocations(&self) -> Vec<String> {
        self.state.lock().unwrap().revocations.clone()
    }
}

/// The browser: GETs the authorization URL without following its redirect,
/// then GETs the `Location` (the loopback callback). Returns the callback's
/// status.
pub async fn follow(url: &str) -> StatusCode {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let response = http.get(url).send().await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::FOUND,
        "authorize did not redirect"
    );
    let location = response.headers()[header::LOCATION]
        .to_str()
        .unwrap()
        .to_string();
    http.get(location).send().await.unwrap().status()
}

fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

async fn discovery(State(app): State<App>) -> Json<Value> {
    let issuer = &app.issuer;
    let mut document = json!({
        "issuer": format!("{issuer}{}", app.options.document_issuer_suffix),
        "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"),
        "revocation_endpoint": format!("{issuer}/revoke"),
        "jwks_uri": format!("{issuer}/jwks"),
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
    });
    if app.options.device {
        document["device_authorization_endpoint"] = json!(format!("{issuer}/device"));
    }
    Json(document)
}

async fn authorize(
    State(app): State<App>,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    let mut state = app.state.lock().unwrap();
    state.authorize_params.push(params.clone());
    state.counter += 1;
    let code = format!("code-{}", state.counter);
    let challenge = params.get("code_challenge").cloned().unwrap_or_default();
    let redirect_uri = params.get("redirect_uri").cloned().unwrap_or_default();
    state
        .codes
        .insert(code.clone(), (challenge, redirect_uri.clone()));
    let mut location = reqwest::Url::parse(&redirect_uri).unwrap();
    location
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair(
            "state",
            params.get("state").map(String::as_str).unwrap_or(""),
        );
    (
        StatusCode::FOUND,
        [(header::LOCATION, location.to_string())],
    )
        .into_response()
}

fn oauth_error(error: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": error, "error_description": format!("fake issuer: {error}") })),
    )
        .into_response()
}

fn issue(app: &App, state: &mut IssuerState, family: Option<u64>) -> Response {
    state.counter += 1;
    let access = format!("at-{}", state.counter);
    let family = family.unwrap_or(state.counter);
    let refresh = format!("rt-{}", state.counter);
    state.refresh_tokens.insert(refresh.clone(), family);
    state.issued_access_tokens.push(access.clone());
    Json(json!({
        "access_token": access,
        "token_type": "Bearer",
        "expires_in": app.options.access_token_lifetime,
        "refresh_token": refresh,
        "id_token": "not-a-token-the-client-may-send",
    }))
    .into_response()
}

async fn token(State(app): State<App>, Form(form): Form<HashMap<String, String>>) -> Response {
    let grant = form.get("grant_type").cloned().unwrap_or_default();
    let mut state = app.state.lock().unwrap();
    *state.token_calls.entry(grant.clone()).or_default() += 1;
    if form.get("client_id").is_none_or(String::is_empty) {
        return oauth_error("invalid_client");
    }
    match grant.as_str() {
        "authorization_code" => {
            let code = form.get("code").cloned().unwrap_or_default();
            let Some((challenge, redirect_uri)) = state.codes.remove(&code) else {
                return oauth_error("invalid_grant");
            };
            let verifier = form.get("code_verifier").cloned().unwrap_or_default();
            if base64url(&sha2::Sha256::digest(verifier.as_bytes())) != challenge
                || form.get("redirect_uri") != Some(&redirect_uri)
            {
                return oauth_error("invalid_grant");
            }
            issue(&app, &mut state, None)
        }
        "refresh_token" => {
            if state.refuse_refresh {
                return oauth_error("invalid_grant");
            }
            let token = form.get("refresh_token").cloned().unwrap_or_default();
            let Some(&family) = state.refresh_tokens.get(&token) else {
                return oauth_error("invalid_grant");
            };
            if state.revoked_families.contains(&family) {
                return oauth_error("invalid_grant");
            }
            if app.options.rotate_refresh_tokens {
                if !state.used_refresh_tokens.insert(token) {
                    state.revoked_families.insert(family);
                    return oauth_error("invalid_grant");
                }
                issue(&app, &mut state, Some(family))
            } else {
                state.counter += 1;
                let access = format!("at-{}", state.counter);
                state.issued_access_tokens.push(access.clone());
                Json(json!({
                    "access_token": access,
                    "token_type": "Bearer",
                    "expires_in": app.options.access_token_lifetime,
                }))
                .into_response()
            }
        }
        "urn:ietf:params:oauth:grant-type:device_code" => {
            if form.get("device_code").map(String::as_str) != Some("device-1") {
                return oauth_error("invalid_grant");
            }
            state.device_polls += 1;
            match state.device_polls {
                1 => oauth_error("authorization_pending"),
                2 => oauth_error("slow_down"),
                _ if state.device_approved => issue(&app, &mut state, None),
                _ => oauth_error("authorization_pending"),
            }
        }
        _ => oauth_error("unsupported_grant_type"),
    }
}

async fn device(State(app): State<App>, Form(form): Form<HashMap<String, String>>) -> Response {
    if form.get("client_id").is_none_or(String::is_empty) {
        return oauth_error("invalid_client");
    }
    let issuer = &app.issuer;
    Json(json!({
        "device_code": "device-1",
        "user_code": "WDJB-MJHT",
        "verification_uri": format!("{issuer}/activate"),
        "verification_uri_complete": format!("{issuer}/activate?user_code=WDJB-MJHT"),
        "expires_in": 600,
        "interval": 1,
    }))
    .into_response()
}

async fn revoke(State(app): State<App>, Form(form): Form<HashMap<String, String>>) -> StatusCode {
    let mut state = app.state.lock().unwrap();
    if let Some(token) = form.get("token") {
        state.revocations.push(token.clone());
        if let Some(&family) = state.refresh_tokens.get(token) {
            state.revoked_families.insert(family);
        }
    }
    StatusCode::OK
}
