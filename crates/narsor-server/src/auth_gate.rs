//! The HTTP side of authentication: the owner gate, the observer run and
//! observer worker gates, the claim, identity and login-configuration
//! endpoints, the trusted-proxy policy, CORS and the stream guard.
//!
//! The trusted-proxy policy and CORS cover the public listener only. The
//! internal listener (`server.internal.bind`) has neither: it serves only
//! routes that check their own credential (D91).
//!
//! # Refusals
//!
//! Like every other gate of this API, refusals carry no body: `401` when the
//! caller is not authenticated (no token, a wrong one, an expired one, an
//! untrusted issuer — indistinguishable on purpose), `403` when an
//! authenticated identity is not the installation owner. Neither reveals
//! anything about tasks.
//!
//! # Streams end with the credential
//!
//! A request is authorized once, when it arrives; an SSE stream then lives
//! on. So the gate wraps every event-stream response it lets through: the
//! stream ends when the token that opened it expires, and as soon as that
//! token stops being the owner's (R33's rebinding). A former owner keeps
//! nothing — reconnecting with an old cursor goes through the gate again.

use std::future::Future as _;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use futures::Stream;
use tower_http::cors::{AllowOrigin, CorsLayer};

use narsor_engine::controller_protocol::credentials::constant_time_eq;
use narsor_engine::controller_protocol::service::ProtocolService;
use narsor_engine::controller_protocol::{WorkerScope, LOCAL_OWNER};
use narsor_engine::observers::RunId;
use narsor_engine::orchestration::OwnerRef;

use narsor_engine::auth::oidc::{OidcIdentity, OidcVerifier, VerifiedToken};
use narsor_engine::auth::owner::{Authorization, ClaimOutcome, OwnerRecord, OwnerStore};
use narsor_engine::auth::settings::{CorsPolicy, ProxyPolicy};
use narsor_protocol::api::{OidcClientConfig, OwnerRuleView};
use narsor_protocol::display::without_unsafe_chars;

pub use narsor_engine::auth::{ClaimRequest, OwnerBindingSource, OwnerView, WhoAmIResponse};

/// How often an open stream re-checks that its identity is still the owner.
const STREAM_RECHECK_INTERVAL: Duration = Duration::from_secs(1);

/// Marks a request whose caller may administer the installation: enroll,
/// list and revoke controllers. In v1 that is exactly the owner (R38); the
/// marker keeps the role separate from ownership of a task so it can
/// diverge later (R33).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Operator;

/// Who a gate let through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// Trusted mode's local token holder.
    LocalOperator,
    /// Network mode's installation owner.
    Owner {
        /// The verified identity.
        identity: OidcIdentity,
        /// When the token it presented expires.
        expires_at: DateTime<Utc>,
    },
    /// The script of one observer run, by the run's token: only the effect
    /// routes of that run ([`require_observer_run`]). The owner gate never
    /// lets it through.
    ObserverRun {
        /// The run the token belongs to.
        run_id: RunId,
    },
    /// An automation worker, by its credential: only the claim of a run,
    /// its result and its end ([`require_observer_worker`]), for the
    /// automations of every owner whose scripts it runs (`scope`). Neither
    /// the owner gate nor the run gate lets it through.
    ObserverWorker {
        /// Which runs it runs: every one for the server's worker, those of
        /// its automation runtime for a controller's.
        scope: WorkerScope,
    },
}

/// Network mode's user authentication: the token verifier and the owner.
#[derive(Debug)]
pub struct NetworkAuth {
    verifier: OidcVerifier,
    owners: OwnerStore,
}

impl NetworkAuth {
    /// Tokens verified by `verifier`, the owner kept by `owners`.
    pub fn new(verifier: OidcVerifier, owners: OwnerStore) -> Self {
        Self { verifier, owners }
    }

    /// The token verifier.
    pub fn verifier(&self) -> &OidcVerifier {
        &self.verifier
    }

    /// The installation owner.
    pub fn owners(&self) -> &OwnerStore {
        &self.owners
    }

    /// What `token` may do; a store that cannot record a binding refuses
    /// (and logs why).
    fn authorize(&self, token: &VerifiedToken) -> Option<OwnerRef> {
        match self.owners.authorize(token) {
            Ok(Authorization::Owner(owner)) => Some(owner),
            Ok(Authorization::NotOwner) => None,
            Err(error) => {
                tracing::warn!(error = %error, "auth: the owner decision failed");
                None
            }
        }
    }

    /// Verifies a bearer token. It takes the token by value, copied out of
    /// the request beforehand: a request body is not `Sync`, so a borrow of
    /// the request must not live across the verification's await.
    async fn authenticate(&self, token: Option<String>) -> Option<VerifiedToken> {
        match self.verifier.verify(&token?).await {
            Ok(verified) => Some(verified),
            Err(error) => {
                tracing::debug!(error = %error, "auth: refused a token");
                None
            }
        }
    }
}

/// How owner routes authenticate.
#[derive(Debug, Clone)]
pub enum OwnerAuth {
    /// The process's random token (trusted mode).
    Trusted {
        /// The token every request must present.
        token: String,
    },
    /// An OIDC token of the installation owner (network mode).
    Network(Arc<NetworkAuth>),
}

impl OwnerAuth {
    /// The mode's name, as clients see it.
    pub fn mode(&self) -> &'static str {
        match self {
            OwnerAuth::Trusted { .. } => narsor_engine::config::settings::SERVER_MODE_TRUSTED,
            OwnerAuth::Network(_) => narsor_engine::config::settings::SERVER_MODE_NETWORK,
        }
    }
}

fn bearer(request: &Request) -> Option<&str> {
    bearer_of(request.headers())
}

/// The bearer token of a request with `headers`.
pub fn bearer_of(headers: &header::HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
}

/// The owner gate, in front of every owner route.
///
/// An accepted request carries the caller's [`OwnerRef`] (which every
/// control-plane route scopes its tasks to), its [`Principal`] and — the
/// owner being the operator in v1 — [`Operator`].
pub async fn require_owner(
    State(auth): State<OwnerAuth>,
    request: Request,
    next: Next,
) -> Response {
    match auth {
        OwnerAuth::Trusted { token } => {
            let expected = format!("Bearer {token}");
            let presented = request
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok());
            match presented {
                Some(value) if constant_time_eq(value.as_bytes(), expected.as_bytes()) => {
                    let mut request = request;
                    let extensions = request.extensions_mut();
                    extensions.insert(OwnerRef::new(LOCAL_OWNER));
                    extensions.insert(Principal::LocalOperator);
                    extensions.insert(Operator);
                    next.run(request).await
                }
                _ => StatusCode::UNAUTHORIZED.into_response(),
            }
        }
        OwnerAuth::Network(network) => {
            let Some(verified) = network
                .authenticate(bearer(&request).map(str::to_owned))
                .await
            else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            let Some(owner) = network.authorize(&verified) else {
                return StatusCode::FORBIDDEN.into_response();
            };
            let mut request = request;
            let extensions = request.extensions_mut();
            extensions.insert(owner);
            extensions.insert(Principal::Owner {
                identity: verified.identity.clone(),
                expires_at: verified.expires_at,
            });
            extensions.insert(Operator);
            let response = next.run(request).await;
            if is_event_stream(&response) {
                let expires_at = verified.expires_at;
                guard_stream(response, expires_at, move || {
                    network.authorize(&verified).is_some()
                })
            } else {
                response
            }
        }
    }
}

/// The observer run gate, in front of the effect routes
/// (`/observer/v1/runs/{run}/…`): a bare `401` for anything but the token
/// of a run in progress before its deadline
/// ([`ProtocolService::authenticate_observer_run`]). An accepted request
/// carries [`Principal::ObserverRun`]; the handler still checks that the
/// run in the path is the token's.
pub async fn require_observer_run(
    State(service): State<Arc<ProtocolService>>,
    mut request: Request,
    next: Next,
) -> Response {
    match bearer(&request).and_then(|token| service.authenticate_observer_run(token)) {
        Some(run_id) => {
            request
                .extensions_mut()
                .insert(Principal::ObserverRun { run_id });
            next.run(request).await
        }
        None => StatusCode::UNAUTHORIZED.into_response(),
    }
}

/// The observer worker gate, in front of the worker routes
/// (`/observer/v1/worker/…`): a bare `401` for anything but the current
/// credential of a worker: the key the server gave its own worker at its
/// last start, or a controller's worker's
/// ([`ProtocolService::authenticate_observer_worker`]). An accepted request
/// carries [`Principal::ObserverWorker`] with the worker's scope.
pub async fn require_observer_worker(
    State(service): State<Arc<ProtocolService>>,
    mut request: Request,
    next: Next,
) -> Response {
    let scope = bearer(&request).and_then(|token| service.authenticate_observer_worker(token));
    if let Some(scope) = scope {
        request
            .extensions_mut()
            .insert(Principal::ObserverWorker { scope });
        next.run(request).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

fn is_event_stream(response: &Response) -> bool {
    response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
}

/// Ends `response`'s body at `expires_at`, or as soon as `still_valid`
/// turns false (checked every [`STREAM_RECHECK_INTERVAL`]).
pub fn guard_stream(
    response: Response,
    expires_at: DateTime<Utc>,
    still_valid: impl Fn() -> bool + Send + Sync + 'static,
) -> Response {
    let remaining = (expires_at - Utc::now()).to_std().unwrap_or(Duration::ZERO);
    let (parts, body) = response.into_parts();
    let guarded = GuardedStream {
        inner: Box::pin(body.into_data_stream()),
        deadline: Box::pin(tokio::time::sleep(remaining)),
        recheck: tokio::time::interval_at(
            tokio::time::Instant::now() + STREAM_RECHECK_INTERVAL,
            STREAM_RECHECK_INTERVAL,
        ),
        still_valid: Box::new(still_valid),
        done: false,
    };
    Response::from_parts(parts, Body::from_stream(guarded))
}

type DataStream = Pin<Box<dyn Stream<Item = Result<Bytes, axum::Error>> + Send>>;

struct GuardedStream {
    inner: DataStream,
    deadline: Pin<Box<tokio::time::Sleep>>,
    recheck: tokio::time::Interval,
    still_valid: Box<dyn Fn() -> bool + Send + Sync>,
    done: bool,
}

impl Stream for GuardedStream {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.done {
            return Poll::Ready(None);
        }
        if self.deadline.as_mut().poll(cx).is_ready() {
            self.done = true;
            return Poll::Ready(None);
        }
        while self.recheck.poll_tick(cx).is_ready() {
            if !(self.still_valid)() {
                self.done = true;
                return Poll::Ready(None);
            }
        }
        self.inner.as_mut().poll_next(cx)
    }
}

// ---------------------------------------------------------------------------
// Claim and identity
// ---------------------------------------------------------------------------

fn owner_view(record: OwnerRecord) -> OwnerView {
    OwnerView {
        issuer: record.issuer,
        subject: record.subject,
        bound_by: record.bound_by,
        bound_at: record.bound_at,
        revision: record.revision,
    }
}

/// The identity routes, each authenticating on its own: a caller who is
/// not (yet) the owner must still be able to claim and to ask who it is.
pub fn auth_routes<S>(auth: OwnerAuth) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/auth/v1/claim", post(post_claim))
        .route("/auth/v1/whoami", get(get_whoami))
        .with_state(auth)
}

/// `GET /auth/v1/client-config`: the public OIDC client settings
/// `narsor-cli auth login` reads, so a user needs only the instance URL.
/// Unauthenticated (it holds nothing secret: a public client has no
/// secret) and never cached; `404` with no body when the server publishes
/// none (trusted mode, or no `server.oidc.client_id`).
pub fn client_config_routes<S>(config: Option<OidcClientConfig>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/auth/v1/client-config", get(get_client_config))
        .with_state(config.map(Arc::new))
}

async fn get_client_config(State(config): State<Option<Arc<OidcClientConfig>>>) -> Response {
    match config {
        Some(config) => (
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Json(config.as_ref().clone()),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn post_claim(
    State(auth): State<OwnerAuth>,
    request: Request,
) -> Result<Json<OwnerView>, StatusCode> {
    let OwnerAuth::Network(network) = auth else {
        // Trusted mode has no owner to claim.
        return Err(StatusCode::NOT_FOUND);
    };
    let verified = network
        .authenticate(bearer(&request).map(str::to_owned))
        .await
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let body = axum::body::to_bytes(request.into_body(), 64 * 1024)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    let claim: ClaimRequest = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    match network
        .owners
        .claim(&verified.identity, claim.claim_code.trim())
    {
        Ok(ClaimOutcome::Claimed(record)) => {
            tracing::info!(subject = %record.subject, "auth: the installation was claimed");
            Ok(Json(owner_view(record)))
        }
        Ok(ClaimOutcome::AlreadyOwner(record)) => Ok(Json(owner_view(record))),
        Ok(ClaimOutcome::Refused) => Err(StatusCode::FORBIDDEN),
        Err(error) => {
            tracing::warn!(error = %error, "auth: a claim could not be recorded");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn get_whoami(
    State(auth): State<OwnerAuth>,
    request: Request,
) -> Result<Json<WhoAmIResponse>, StatusCode> {
    match &auth {
        OwnerAuth::Trusted { token } => {
            let presented = bearer(&request).unwrap_or_default();
            if !constant_time_eq(presented.as_bytes(), token.as_bytes()) {
                return Err(StatusCode::UNAUTHORIZED);
            }
            Ok(Json(WhoAmIResponse {
                mode: auth.mode().to_string(),
                issuer: None,
                subject: None,
                owner: true,
                claimed: true,
                expires_at: None,
                owner_rule: None,
            }))
        }
        OwnerAuth::Network(network) => {
            let verified = network
                .authenticate(bearer(&request).map(str::to_owned))
                .await
                .ok_or(StatusCode::UNAUTHORIZED)?;
            // The same decision as the owner gate: the first `whoami` of a
            // token that matches a `first_binding` rule binds it.
            let owner = network.authorize(&verified).is_some();
            let owners = &network.owners;
            let owner_rule =
                owners
                    .rule()
                    .zip(owners.rule_state())
                    .map(|(rule, state)| OwnerRuleView {
                        claim: rule.claim.clone(),
                        r#match: state.mode,
                        your_value: verified.claim(&rule.claim).map(without_unsafe_chars),
                        bound: state.bound,
                    });
            Ok(Json(WhoAmIResponse {
                mode: auth.mode().to_string(),
                owner,
                claimed: owners.is_claimed(),
                issuer: Some(verified.identity.issuer),
                subject: Some(verified.identity.subject),
                expires_at: Some(verified.expires_at),
                owner_rule,
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// Transport policy
// ---------------------------------------------------------------------------

/// The TLS-termination policy, in front of everything in network mode: a
/// bare `403` for a peer that is not a trusted proxy, or a request the proxy
/// does not say arrived over HTTPS.
pub async fn require_trusted_proxy(
    State(policy): State<Arc<ProxyPolicy>>,
    request: Request,
    next: Next,
) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(peer)| peer.ip());
    let https = narsor_auth::proxy::forwarded_https(request.headers());
    match peer {
        Some(peer) if policy.allows(peer) && https => next.run(request).await,
        _ => StatusCode::FORBIDDEN.into_response(),
    }
}

/// The CORS layer of `policy`, or `None` when it denies everything: then no
/// CORS header is ever sent and browsers refuse every cross-origin call.
pub fn cors_layer(policy: &CorsPolicy) -> Option<CorsLayer> {
    if policy.allowed_origins.is_empty() {
        return None;
    }
    let origins: Vec<HeaderValue> = policy
        .allowed_origins
        .iter()
        .filter_map(|origin| HeaderValue::from_str(origin).ok())
        .collect();
    Some(
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(origins))
            .allow_methods([
                Method::GET,
                Method::POST,
                Method::PUT,
                Method::PATCH,
                Method::DELETE,
            ])
            .allow_headers([
                header::AUTHORIZATION,
                header::CONTENT_TYPE,
                header::HeaderName::from_static("last-event-id"),
            ]),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use axum::body::{to_bytes, Body};
    use axum::http::{header, Request, StatusCode};
    use tower::ServiceExt as _;

    use super::*;

    fn config() -> OidcClientConfig {
        OidcClientConfig {
            issuer: "https://issuer.example".to_string(),
            client_id: "narsor-cli".to_string(),
            scopes: vec!["openid".to_string()],
            extra_params: BTreeMap::from([("audience".to_string(), "narsor".to_string())]),
            redirect_uri: None,
            gateway_login: None,
        }
    }

    #[tokio::test]
    async fn client_config_is_public_and_absent_without_a_client_id() {
        for published in [Some(config()), None] {
            let router: Router = client_config_routes(published.clone());
            let request = Request::get("/auth/v1/client-config")
                .body(Body::empty())
                .unwrap();
            assert!(request.headers().get(header::AUTHORIZATION).is_none());

            let response = router.oneshot(request).await.unwrap();

            let status = response.status();
            let cache = response.headers().get(header::CACHE_CONTROL).cloned();
            let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
            match published {
                Some(expected) => {
                    assert_eq!(status, StatusCode::OK);
                    assert_eq!(cache.unwrap(), "no-store");
                    let served: OidcClientConfig = serde_json::from_slice(&body).unwrap();
                    assert_eq!(served, expected);
                }
                None => {
                    assert_eq!(status, StatusCode::NOT_FOUND);
                    assert!(body.is_empty());
                }
            }
        }
    }

    mod owner_rule {
        use std::path::PathBuf;

        use axum::Extension;
        use narsor_auth::testing::FakeIssuer;
        use narsor_engine::auth::owner::{OwnerConfig, OwnerRule};
        use narsor_engine::auth::OidcSettings;
        use narsor_engine::persistence::ServerStatePaths;
        use narsor_protocol::api::OwnerMatch;
        use serde_json::json;

        use super::*;

        const AUDIENCE: &str = "narsor";
        const ALICE: &str = "alice@example.com";

        /// An owner route and the identity routes of a network server whose
        /// owner is the verified e-mail [`ALICE`] (`first_binding`).
        struct Gate {
            issuer: FakeIssuer,
            auth: Arc<NetworkAuth>,
            router: Router,
            root: PathBuf,
        }

        impl Drop for Gate {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        impl Gate {
            async fn start() -> Gate {
                let issuer = FakeIssuer::start().await;
                let root =
                    std::env::temp_dir().join(format!("narsor-gate-{}", uuid::Uuid::new_v4()));
                let rule = OwnerRule {
                    claim: "email".to_string(),
                    value: ALICE.to_string(),
                    mode: OwnerMatch::FirstBinding,
                };
                let (owners, _) = OwnerStore::open(
                    &ServerStatePaths::new(&root),
                    &issuer.issuer(),
                    &OwnerConfig::Rule(rule),
                )
                .expect("open the owner store");
                let verifier =
                    OidcVerifier::new(OidcSettings::new(issuer.issuer(), AUDIENCE)).unwrap();
                let auth = Arc::new(NetworkAuth::new(verifier, owners));
                let gate = OwnerAuth::Network(Arc::clone(&auth));
                let router = Router::new()
                    .route(
                        "/owner",
                        get(|Extension(owner): Extension<OwnerRef>| async move { owner.0 }),
                    )
                    .layer(axum::middleware::from_fn_with_state(
                        gate.clone(),
                        require_owner,
                    ))
                    .merge(auth_routes(gate));
                Gate {
                    issuer,
                    auth,
                    router,
                    root,
                }
            }

            fn token(&self, sub: &str, claims: serde_json::Value) -> String {
                self.issuer
                    .token_with_claims(sub, AUDIENCE, chrono::Duration::hours(1), claims)
            }

            async fn get(&self, path: &str, token: &str) -> (StatusCode, String) {
                let request = Request::get(path)
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap();
                let response = self.router.clone().oneshot(request).await.unwrap();
                let status = response.status();
                let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
                (status, String::from_utf8(body.to_vec()).unwrap())
            }

            async fn whoami(&self, token: &str) -> (WhoAmIResponse, String) {
                let (status, body) = self.get("/auth/v1/whoami", token).await;
                assert_eq!(status, StatusCode::OK, "{body}");
                (serde_json::from_str(&body).unwrap(), body)
            }
        }

        #[tokio::test]
        async fn the_first_whoami_of_a_matching_token_binds_the_owner() {
            let gate = Gate::start().await;
            let alice = gate.token("alice", json!({"email": ALICE, "email_verified": true}));

            let (whoami, _) = gate.whoami(&alice).await;

            assert!(whoami.owner && whoami.claimed);
            assert_eq!(
                whoami.owner_rule,
                Some(OwnerRuleView {
                    claim: "email".to_string(),
                    r#match: OwnerMatch::FirstBinding,
                    your_value: Some(ALICE.to_string()),
                    bound: true,
                })
            );
            let record = gate.auth.owners().owner().expect("the owner is recorded");
            assert_eq!(record.subject, "alice");
            assert_eq!(record.bound_by, OwnerBindingSource::Rule);
            let (status, owner) = gate.get("/owner", &alice).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                owner,
                OidcIdentity::new(gate.issuer.issuer(), "alice")
                    .owner_ref()
                    .0,
                "tasks are scoped to the bound identity"
            );
        }

        #[tokio::test]
        async fn a_token_that_does_not_match_the_rule_is_refused_and_sees_only_its_own_value() {
            let gate = Gate::start().await;
            // (case, token, the caller's own value)
            let cases = [
                (
                    "another address",
                    gate.token(
                        "carol",
                        json!({"email": "carol@example.com", "email_verified": true}),
                    ),
                    "carol@example.com",
                ),
                (
                    "an unverified address",
                    gate.token("mallory", json!({"email": ALICE, "email_verified": false})),
                    ALICE,
                ),
                (
                    "an address without verification",
                    gate.token("mallory", json!({"email": ALICE})),
                    ALICE,
                ),
            ];
            for (case, token, own_value) in cases {
                let (status, _) = gate.get("/owner", &token).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{case}");

                let (whoami, body) = gate.whoami(&token).await;

                assert!(!whoami.owner && !whoami.claimed, "{case}");
                let rule = whoami.owner_rule.expect(case);
                assert_eq!(rule.your_value.as_deref(), Some(own_value), "{case}");
                assert!(!rule.bound, "{case}");
                if own_value != ALICE {
                    assert!(!body.contains(ALICE), "{case}: the owner's value leaked");
                }
            }
            assert_eq!(gate.auth.owners().owner(), None, "nobody was bound");
        }
    }
}
