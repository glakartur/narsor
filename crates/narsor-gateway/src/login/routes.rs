//! The routes of the login host. A failure tells the caller only what to do
//! next; the reason is in the gateway log.

use std::time::Instant;

use axum::body::to_bytes;
use axum::extract::Request;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use narsor_protocol::api::{
    GatewayLoginRedirect, GatewayLoginRequest, GatewayLoginStarted, GATEWAY_LOGIN_PATH,
    GATEWAY_REVOKE_PATH, GATEWAY_TOKEN_PATH, GATEWAY_WRONG_CODE,
};
use narsor_shared::config::parse_redirect_uri;
use narsor_shared::pkce;
use reqwest::Url;
use serde_json::json;
use sha2::Digest as _;

use super::provider::ProviderError;
use super::sessions::{RedeemError, Tokens, CODE_LIFETIME, SIGN_IN_LIFETIME};
use super::{Login, CALLBACK_PATH};

/// The page a program sends its user to.
const OPEN_PATH: &str = "/login";
/// The largest request body: a form with one token.
const MAX_BODY: usize = 32 * 1024;
/// The longest loopback address and state of a program.
const MAX_REDIRECT: usize = 512;

const UNAVAILABLE: &str =
    "the gateway cannot use the identity provider right now; tell the administrator";
const STYLE: &str = "body{font:1.1em/1.5 sans-serif;max-width:36em;margin:4em auto;padding:0 1em}\
                     .code{font:bold 2em monospace;letter-spacing:.1em}";

/// Why a sign-in gave no code: the OAuth `error` its program gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignInError {
    /// The user or the provider refused.
    Denied,
    /// The reason is in the log.
    Failed,
}

impl SignInError {
    fn code(self) -> &'static str {
        match self {
            Self::Denied => "access_denied",
            Self::Failed => "server_error",
        }
    }
}

impl Login {
    /// Answers a request to the login host. Nothing here reaches an instance.
    pub(crate) async fn handle(&self, request: Request) -> Response {
        let path = request.uri().path().to_string();
        let mut response = match (request.method().clone(), path.as_str()) {
            (Method::POST, GATEWAY_LOGIN_PATH) => self.start(request).await,
            (Method::GET, OPEN_PATH) => self.open(query_of(&request)).await,
            (Method::GET, CALLBACK_PATH) => {
                self.callback(query_of(&request), request.headers().clone())
                    .await
            }
            (Method::POST, GATEWAY_TOKEN_PATH) => self.token(request).await,
            (Method::POST, GATEWAY_REVOKE_PATH) => self.revoke(request).await,
            _ => StatusCode::NOT_FOUND.into_response(),
        };
        let headers = response.headers_mut();
        for (name, value) in [
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::X_FRAME_OPTIONS, "DENY"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        response
    }

    async fn start(&self, request: Request) -> Response {
        let Some(body) = body_of(request, "application/json").await else {
            return refused("invalid_request", "send a JSON login request");
        };
        let Ok(login) = serde_json::from_slice::<GatewayLoginRequest>(&body) else {
            return refused("invalid_request", "send a JSON login request");
        };
        // An S256 challenge is 32 bytes in base64url.
        if login.code_challenge.len() != 43 || !is_url_safe(&login.code_challenge) {
            return refused("invalid_request", "code_challenge is not an S256 challenge");
        }
        let redirect = match login.redirect.map(checked_redirect).transpose() {
            Ok(redirect) => redirect,
            Err(problem) => return refused("invalid_request", problem),
        };
        match self
            .logins
            .start(login.code_challenge, redirect, Instant::now())
        {
            Some(id) => Json(GatewayLoginStarted {
                login_url: format!("{}{OPEN_PATH}?id={id}", self.settings.origin),
                expires_in: (SIGN_IN_LIFETIME + CODE_LIFETIME).as_secs(),
            })
            .into_response(),
            None => failed(
                StatusCode::SERVICE_UNAVAILABLE,
                "temporarily_unavailable",
                "too many logins are in progress; try again in a few minutes",
            ),
        }
    }

    async fn open(&self, params: Vec<(String, String)>) -> Response {
        let attempt = single(&params, "id").and_then(|id| self.logins.open(id, Instant::now()));
        let Some(attempt) = attempt else {
            return stale_page();
        };
        let Ok(url) = self.provider.authorization_url(&attempt).await else {
            return failure_page();
        };
        let cookie = format!(
            "{}={}; Path=/; Max-Age={}; Secure; HttpOnly; SameSite=Lax",
            cookie_name(&attempt.state),
            attempt.cookie,
            SIGN_IN_LIFETIME.as_secs()
        );
        redirect_to(&url, &cookie)
    }

    async fn callback(&self, params: Vec<(String, String)>, headers: HeaderMap) -> Response {
        let callback = single(&params, "state").and_then(|state| {
            let name = cookie_name(state);
            let cookie = cookie_of(&headers, &name)?;
            self.logins
                .callback(state, cookie, Instant::now())
                .map(|callback| (callback, name))
        });
        // Not a login of this browser: no redirect, and no login ends.
        let Some((callback, cookie)) = callback else {
            return stale_page();
        };
        let forget = format!("{cookie}=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Lax");
        let outcome = match self.provider_code(&params) {
            Ok(code) => self
                .provider
                .exchange(code, &callback.verifier, &callback.nonce)
                .await
                .map_err(|_| SignInError::Failed),
            Err(error) => Err(error),
        };
        let delivered = match outcome {
            Ok(tokens) => match self.logins.finish(&callback, tokens, Instant::now()) {
                Some(code) => Ok(code),
                // The login ended, or another browser finished it.
                None => return with_cookie(stale_page(), &forget),
            },
            Err(error) => {
                self.logins.fail(&callback, Instant::now());
                Err(error)
            }
        };
        match (&callback.redirect, delivered) {
            (Some(redirect), Ok(code)) => {
                redirect_to(&loopback_url(redirect, "code", &code), &forget)
            }
            (Some(redirect), Err(error)) => {
                redirect_to(&loopback_url(redirect, "error", error.code()), &forget)
            }
            (None, Ok(code)) => with_cookie(code_page(&code), &forget),
            (None, Err(SignInError::Denied)) => with_cookie(
                page(
                    StatusCode::OK,
                    "Login refused",
                    "<p>The identity provider refused the login. Press Ctrl+C in the terminal \
                     and start again.</p>",
                ),
                &forget,
            ),
            (None, Err(SignInError::Failed)) => with_cookie(failure_page(), &forget),
        }
    }

    /// The provider's code, or the OAuth error the program gets.
    fn provider_code<'a>(&self, params: &'a [(String, String)]) -> Result<&'a str, SignInError> {
        let other_issuer = params
            .iter()
            .any(|(name, value)| name == "iss" && value != self.provider.issuer());
        if other_issuer {
            tracing::error!("login: the callback names another issuer");
            return Err(SignInError::Failed);
        }
        if let Some((_, error)) = params.iter().find(|(name, _)| name == "error") {
            if error == "access_denied" {
                return Err(SignInError::Denied);
            }
            tracing::error!(error = ?error.chars().take(64).collect::<String>(), "login: the identity provider answered an error");
            return Err(SignInError::Failed);
        }
        single(params, "code").ok_or(SignInError::Failed)
    }

    /// Only these two grants, and only their own fields, reach the provider:
    /// the route adds the client's authentication for anyone who calls it.
    async fn token(&self, request: Request) -> Response {
        let Some(form) = form_of(request).await else {
            return refused("invalid_request", "send a form");
        };
        match single(&form, "grant_type") {
            Some("authorization_code") => {
                let (Some(code), Some(verifier)) =
                    (single(&form, "code"), single(&form, "code_verifier"))
                else {
                    return refused("invalid_request", "send code and code_verifier once");
                };
                match self.logins.redeem(verifier, code, Instant::now()) {
                    Ok(tokens) => tokens_answer(tokens),
                    Err(RedeemError::WrongCode) => refused(GATEWAY_WRONG_CODE, "the code is wrong"),
                    Err(RedeemError::Ended) => {
                        refused("invalid_grant", "the login has ended; start again")
                    }
                }
            }
            Some("refresh_token") => {
                let Some(token) = single(&form, "refresh_token") else {
                    return refused("invalid_request", "send refresh_token once");
                };
                match self.provider.refresh(token).await {
                    Ok(tokens) => tokens_answer(tokens),
                    Err(error) => provider_failed(error),
                }
            }
            _ => refused(
                "unsupported_grant_type",
                "only authorization_code and refresh_token are served",
            ),
        }
    }

    async fn revoke(&self, request: Request) -> Response {
        let Some(form) = form_of(request).await else {
            return refused("invalid_request", "send a form");
        };
        let Some(token) = single(&form, "token") else {
            return refused("invalid_request", "send token once");
        };
        match self.provider.revoke(token).await {
            Ok(true) => StatusCode::OK.into_response(),
            Ok(false) => StatusCode::NOT_IMPLEMENTED.into_response(),
            Err(error) => provider_failed(error),
        }
    }
}

/// The answer of an address that an instance and the login host both have.
pub(crate) fn conflict_answer() -> Response {
    failed(
        StatusCode::SERVICE_UNAVAILABLE,
        "login_host_conflict",
        "an instance has the name of the login host; tell the administrator",
    )
}

/// A loopback address the result may go to: `http://` on a loopback host
/// with a port and a path. The parsed form is kept, so the browser gets
/// exactly what was checked.
fn checked_redirect(redirect: GatewayLoginRedirect) -> Result<GatewayLoginRedirect, &'static str> {
    const NOT_LOOPBACK: &str = "redirect.uri is not http:// on a loopback host with port and path";
    if redirect.uri.len() > MAX_REDIRECT {
        return Err(NOT_LOOPBACK);
    }
    let uri = parse_redirect_uri(&redirect.uri)
        .ok()
        .and_then(|uri| Url::parse(&uri).ok())
        .filter(|uri| uri.port().is_some())
        .ok_or(NOT_LOOPBACK)?;
    if redirect.state.is_empty()
        || redirect.state.len() > MAX_REDIRECT
        || !is_url_safe(&redirect.state)
    {
        return Err("redirect.state is not a base64url value");
    }
    Ok(GatewayLoginRedirect {
        uri: uri.into(),
        state: redirect.state,
    })
}

fn is_url_safe(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn loopback_url(redirect: &GatewayLoginRedirect, name: &str, value: &str) -> String {
    format!("{}?{name}={value}&state={}", redirect.uri, redirect.state)
}

/// One cookie for each attempt, so two logins in one browser do not disturb
/// each other. `__Host-`: no instance host can set it.
fn cookie_name(state: &str) -> String {
    format!("__Host-narsor-login-{}", &pkce::challenge(state)[..16])
}

fn cookie_of<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

/// The body of a request with this content type, within [`MAX_BODY`].
async fn body_of(request: Request, content_type: &str) -> Option<axum::body::Bytes> {
    let sent = request.headers().get(header::CONTENT_TYPE)?.to_str().ok()?;
    if !sent
        .split(';')
        .next()?
        .trim()
        .eq_ignore_ascii_case(content_type)
    {
        return None;
    }
    to_bytes(request.into_body(), MAX_BODY).await.ok()
}

async fn form_of(request: Request) -> Option<Vec<(String, String)>> {
    let body = body_of(request, "application/x-www-form-urlencoded").await?;
    serde_urlencoded::from_bytes(&body).ok()
}

fn query_of(request: &Request) -> Vec<(String, String)> {
    serde_urlencoded::from_str(request.uri().query().unwrap_or_default()).unwrap_or_default()
}

/// The value of a parameter that is there exactly once.
fn single<'a>(params: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let mut values = params.iter().filter(|(key, _)| key == name);
    let (_, value) = values.next()?;
    values.next().is_none().then_some(value.as_str())
}

fn tokens_answer(tokens: Tokens) -> Response {
    let mut answer = json!({"access_token": tokens.access_token, "token_type": "Bearer"});
    if let Some(refresh_token) = tokens.refresh_token {
        answer["refresh_token"] = json!(refresh_token);
    }
    if let Some(expires_in) = tokens.expires_in {
        answer["expires_in"] = json!(expires_in);
    }
    Json(answer).into_response()
}

fn provider_failed(error: ProviderError) -> Response {
    match error {
        ProviderError::Refused => {
            refused("invalid_grant", "the identity provider refused the token")
        }
        ProviderError::Unavailable => failed(StatusCode::BAD_GATEWAY, "server_error", UNAVAILABLE),
    }
}

fn refused(error: &str, description: &str) -> Response {
    failed(StatusCode::BAD_REQUEST, error, description)
}

fn failed(status: StatusCode, error: &str, description: &str) -> Response {
    (
        status,
        Json(json!({"error": error, "error_description": description})),
    )
        .into_response()
}

fn redirect_to(url: &str, cookie: &str) -> Response {
    match HeaderValue::from_str(url) {
        Ok(location) => with_cookie(
            (StatusCode::FOUND, [(header::LOCATION, location)]).into_response(),
            cookie,
        ),
        Err(_) => failure_page(),
    }
}

fn with_cookie(mut response: Response, cookie: &str) -> Response {
    if let Ok(cookie) = HeaderValue::from_str(cookie) {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

fn code_page(code: &str) -> Response {
    let (first, second) = code.split_at(code.len() / 2);
    page(
        StatusCode::OK,
        "Finish the login in your terminal",
        &format!(
            "<p>Type this code in the terminal where you started the login:</p>\
             <p class=\"code\">{first}-{second}</p>\
             <p><strong>Did somebody send you the link to this login? Then close this page.\
             </strong> Enter the code only in a terminal where you started the login yourself, \
             and send it to nobody: who has it can act as you.</p>\
             <p>The code works once, for {} minutes.</p>",
            CODE_LIFETIME.as_secs() / 60
        ),
    )
}

fn stale_page() -> Response {
    page(
        StatusCode::BAD_REQUEST,
        "This login is not open",
        "<p>The login has ended, or it was opened in another browser. Start it again from the \
         terminal.</p>",
    )
}

fn failure_page() -> Response {
    page(
        StatusCode::BAD_GATEWAY,
        "Login failed",
        "<p>The gateway cannot use the identity provider right now. Start the login again from \
         the terminal. If it fails again, tell the administrator.</p>",
    )
}

/// A page without scripts, forms or anything loaded; `body` is never text of
/// a request.
fn page(status: StatusCode, title: &str, body: &str) -> Response {
    let style = base64::engine::general_purpose::STANDARD.encode(sha2::Sha256::digest(STYLE));
    (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8".to_string()),
            (
                header::CONTENT_SECURITY_POLICY,
                format!(
                    "default-src 'none'; style-src 'sha256-{style}'; base-uri 'none'; \
                     form-action 'none'; frame-ancestors 'none'"
                ),
            ),
        ],
        format!(
            "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
             <title>Narsor: {title}</title><style>{STYLE}</style></head>\
             <body><h1>{title}</h1>{body}</body></html>"
        ),
    )
        .into_response()
}
