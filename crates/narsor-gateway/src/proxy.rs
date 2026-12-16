//! The reverse proxy: `/u/<user>/…` to the public port of `<user>`'s
//! instance, the prefix stripped, nothing buffered.
//!
//! In front of everything, the TLS-termination rule of the server itself:
//! only a trusted proxy may connect, and only for requests every hop says
//! arrived over HTTPS. An awake instance gets the request as it came
//! (`Authorization` unchanged, hop-by-hop and `X-Forwarded-*` headers
//! dropped, `X-Forwarded-Proto: https` set). A sleeping one is woken only
//! for its owner; the request waits up to `min(--wake-wait, Prefer: wait)`
//! and is then forwarded, or answered `503 instance_waking` and never
//! forwarded — so a client may retry any method.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures::StreamExt as _;
use narsor_auth::oidc::{OidcSettings, OidcVerifier};
use narsor_auth::proxy::forwarded_https;
use narsor_protocol::internal::{INSTANCE_WAKING_CODE, INSTANCE_WAKING_MESSAGE};
use serde_json::json;

use crate::fleet::{Phase, RequestGuard, WakeResult};
use crate::instance_api::instance_url;
use crate::login::routes::conflict_answer;
use crate::login::Login;
use crate::route::{route, route_host, RouteError};
use crate::settings::{GatewaySettings, Routing};
use crate::supervisor::Supervisor;
use crate::wake_gate::{may_wake, WakeRefusal};

/// The login configuration route, answered by the gateway while an
/// instance sleeps, and always when the login host is on.
const CLIENT_CONFIG_PATH: &str = "/auth/v1/client-config";

/// `Retry-After` of a `503 instance_unavailable`.
const UNAVAILABLE_RETRY_SECS: u64 = 30;

/// Longest a connection to an instance may take to open; an answer, an
/// event stream above all, has no bound.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Headers of one connection, never forwarded (RFC 9110 7.6.1).
const HOP_BY_HOP: [&str; 8] = [
    "connection",
    "keep-alive",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "proxy-authorization",
    "proxy-authenticate",
];

/// What the proxy works with.
pub struct GatewayState {
    settings: GatewaySettings,
    verifier: OidcVerifier,
    login: Option<Login>,
    supervisor: Supervisor,
    http: reqwest::Client,
}

impl GatewayState {
    /// The state of a gateway with `settings` acting through `supervisor`.
    pub fn new(settings: GatewaySettings, supervisor: Supervisor) -> Result<Self, String> {
        let verifier = OidcVerifier::new(OidcSettings::new(
            settings.oidc_issuer.clone(),
            settings.oidc_audience.clone(),
        ))?;
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|error| format!("cannot build the HTTP client: {error}"))?;
        let login = settings.login.clone().map(Login::new).transpose()?;
        Ok(Self {
            settings,
            verifier,
            login,
            supervisor,
            http,
        })
    }

    /// Logs what would stop every login, when the login host is on.
    pub async fn check_login(&self) {
        if let Some(login) = &self.login {
            login
                .check(&self.settings.routing, self.supervisor.fleet())
                .await;
        }
    }

    /// The supervisor.
    pub fn supervisor(&self) -> &Supervisor {
        &self.supervisor
    }
}

/// The gateway's routes: `GET /healthz` and the proxy.
pub fn router(state: Arc<GatewayState>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { StatusCode::OK }))
        .fallback(proxy)
        .with_state(state)
}

async fn proxy(
    State(state): State<Arc<GatewayState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
) -> Response {
    if !state.settings.proxy.allows(peer.ip()) || !forwarded_https(request.headers()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let target = request.uri().path_and_query().map_or_else(
        || request.uri().path().to_string(),
        |pq| pq.as_str().to_string(),
    );
    // A service worker registered by one instance could take over the
    // requests of everything below its scope: its script is never fetched.
    if request.headers().contains_key("service-worker") {
        return StatusCode::FORBIDDEN.into_response();
    }
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| request.uri().authority().map(|a| a.as_str()))
        .unwrap_or_default();
    // Before any instance: in path mode too, the login host serves no
    // instance, whose page could then read a login.
    if let Some(login) = state.login.as_ref().filter(|login| login.serves(host)) {
        let fleet = state.supervisor.fleet();
        if login.conflict(&state.settings.routing, fleet).is_some() {
            return conflict_answer();
        }
        return login.handle(request).await;
    }
    let routed = match &state.settings.routing {
        Routing::Path => route(&target),
        Routing::Host { base_domain } => route_host(host, base_domain, &target),
    };
    let path = match routed {
        Ok(path) => path,
        Err(RouteError::NotInstance) => return StatusCode::NOT_FOUND.into_response(),
        Err(RouteError::Malformed) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let fleet = state.supervisor.fleet();
    let (Some(namespace), Some(mut guard)) = (
        fleet.namespace_of(&path.user),
        fleet.open_request(&path.user),
    ) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let asks_client_config = request.method() == Method::GET
        && path.upstream.split('?').next() == Some(CLIENT_CONFIG_PATH);
    // With a login host the gateway is the only source: an instance cannot
    // know it, and must not name another one.
    if asks_client_config && state.login.is_some() {
        return client_config(&state.settings);
    }
    // Only the owner's verified requests are activity: a scanner's
    // tokenless 200 or 404 must not keep the instance awake.
    let owner_request = may_wake(
        &state.verifier,
        request.headers().get(header::AUTHORIZATION),
        fleet.owner(&path.user).as_ref(),
    )
    .await
    .is_ok();
    guard.count_as_activity(owner_request);
    let wait = wait_of(request.headers(), state.settings.wake_wait);
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match guard.phase() {
            Phase::Awake => break,
            phase => {
                if asks_client_config {
                    return client_config(&state.settings);
                }
                let Phase::Asleep { owner, .. } = &phase else {
                    // A sleep or a wake in progress: only a verified token
                    // waits for its end (then looks again: a stranger must
                    // not ride a sleep's end into a wake); others are told
                    // to come back.
                    if !owner_request {
                        return waking(state.settings.retry_after);
                    }
                    let settled = tokio::time::timeout_at(deadline, fleet.settled(&path.user));
                    if settled.await.is_err() {
                        return waking(state.settings.retry_after);
                    }
                    continue;
                };
                let authorization = request.headers().get(header::AUTHORIZATION);
                match may_wake(&state.verifier, authorization, owner.as_ref()).await {
                    Ok(()) => {}
                    Err(WakeRefusal::Unauthenticated) => {
                        return StatusCode::UNAUTHORIZED.into_response()
                    }
                    Err(WakeRefusal::NotOwner) => return StatusCode::FORBIDDEN.into_response(),
                }
                if !state.settings.sleep {
                    return unavailable("the instance is scaled down");
                }
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                match state.supervisor.wake(&path.user, left).await {
                    WakeResult::Ready => {}
                    WakeResult::Waking => return waking(state.settings.retry_after),
                    WakeResult::Failed(error) => {
                        tracing::warn!(user = ?path.user, %error, "gateway: wake failed");
                        return unavailable("the instance cannot be woken right now");
                    }
                }
            }
        }
    }
    forward(&state, &namespace, &path.upstream, request, guard).await
}

/// The login configuration, as the server answers it.
fn client_config(settings: &GatewaySettings) -> Response {
    match &settings.client_config {
        Some(config) => (
            [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Json(config.clone()),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// `min(--wake-wait, Prefer: wait=<seconds>)` (RFC 7240); an invalid
/// preference is ignored.
fn wait_of(headers: &HeaderMap, wake_wait: Duration) -> Duration {
    let preferred = headers
        .get_all("prefer")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split([',', ';']))
        .filter_map(|item| {
            let (name, value) = item.split_once('=')?;
            if !name.trim().eq_ignore_ascii_case("wait") {
                return None;
            }
            value.trim().trim_matches('"').parse::<u64>().ok()
        })
        .next();
    preferred.map_or(wake_wait, |secs| wake_wait.min(Duration::from_secs(secs)))
}

fn waking(retry_after: Duration) -> Response {
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"code": INSTANCE_WAKING_CODE, "message": INSTANCE_WAKING_MESSAGE})),
    )
        .into_response();
    response.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from(retry_after.as_secs()),
    );
    response
}

fn unavailable(message: &str) -> Response {
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"code": "instance_unavailable", "message": message})),
    )
        .into_response();
    response.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from(UNAVAILABLE_RETRY_SECS),
    );
    response
}

/// Whether a header is never forwarded: hop-by-hop (including those the
/// `Connection` header names), `Host`, or any `X-Forwarded-*`.
fn dropped(name: &HeaderName, connection: &[String]) -> bool {
    let name = name.as_str();
    HOP_BY_HOP.contains(&name)
        || name == "host"
        || name.starts_with("x-forwarded-")
        || name.starts_with("proxy-")
        || name == "forwarded"
        || name == "x-real-ip"
        || connection.iter().any(|listed| listed == name)
}

fn connection_tokens(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect()
}

async fn forward(
    state: &GatewayState,
    namespace: &str,
    upstream: &str,
    request: Request,
    mut guard: RequestGuard,
) -> Response {
    let url = format!(
        "{}{upstream}",
        instance_url(
            &state.settings.upstream_template,
            namespace,
            state.settings.public_port
        )
    );
    let (parts, body) = request.into_parts();
    let connection = connection_tokens(&parts.headers);
    let mut headers = HeaderMap::new();
    for (name, value) in &parts.headers {
        if !dropped(name, &connection) {
            headers.append(name.clone(), value.clone());
        }
    }
    headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
    let answer = state
        .http
        .request(parts.method, url)
        .headers(headers)
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await;
    let answer = match answer {
        Ok(answer) => answer,
        Err(error) => {
            tracing::warn!(namespace = ?namespace, %error, "gateway: the instance is unreachable");
            return StatusCode::BAD_GATEWAY.into_response();
        }
    };
    let status = answer.status();
    guard.answered(status, chrono::Utc::now());
    let connection = connection_tokens(answer.headers());
    let mut response_headers = HeaderMap::new();
    for (name, value) in answer.headers() {
        // Every instance shares the gateway's origin and the API sets no
        // cookie: an instance must not set one for the others.
        if !dropped(name, &connection)
            && name != header::SET_COOKIE
            && name.as_str() != "service-worker-allowed"
        {
            response_headers.append(name.clone(), value.clone());
        }
    }
    let event_stream = response_headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"));
    if event_stream {
        response_headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    }
    if state.settings.routing == Routing::Path {
        // Every user shares this origin: no worker of one may run in it.
        response_headers.append(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("worker-src 'none'"),
        );
    }
    // The guard lives as long as the body: an open event stream counts.
    let body = answer.bytes_stream().map(move |chunk| {
        let _counted = &guard;
        chunk
    });
    let mut response = Response::new(Body::from_stream(body));
    *response.status_mut() = status;
    *response.headers_mut() = response_headers;
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_is_the_shorter_of_the_setting_and_the_preference() {
        let sixty = Duration::from_secs(60);
        let cases = [
            (None, 60),
            (Some("wait=5"), 5),
            (Some("respond-async, wait=10"), 10),
            (Some("wait=600"), 60),
            (Some("wait=soon"), 60),
        ];
        for (prefer, expected) in cases {
            let mut headers = HeaderMap::new();
            if let Some(prefer) = prefer {
                headers.insert("prefer", HeaderValue::from_static(prefer));
            }
            assert_eq!(
                wait_of(&headers, sixty),
                Duration::from_secs(expected),
                "{prefer:?}"
            );
        }
    }
}
