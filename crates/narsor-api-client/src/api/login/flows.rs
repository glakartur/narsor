//! The two login flows and the token endpoint.

use std::fmt;
use std::time::Duration;

use base64::Engine as _;
use chrono::{DateTime, Utc};
use narsor_protocol::api::OidcClientConfig;
use narsor_shared::pkce;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::discovery::ProviderMetadata;
use super::loopback::Loopback;
use super::{issuer_http, printable, LoginError};

/// The scopes asked for when the configuration names none: an ID token and
/// a refresh token.
pub const DEFAULT_SCOPES: [&str; 2] = ["openid", "offline_access"];

/// The redirect URI when the configuration names none; the port is an
/// ephemeral one.
pub const DEFAULT_REDIRECT_URI: &str = "http://127.0.0.1/callback";

/// How long an access token is assumed to live when the provider says
/// nothing and it is not a JWT.
const FALLBACK_LIFETIME_SECS: i64 = 300;

/// The longest `expires_in` believed: one year.
const MAX_LIFETIME_SECS: i64 = 31_536_000;

/// The device code grant type (RFC 8628).
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// Which flow a login uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginFlow {
    /// Authorization code with PKCE on a loopback redirect.
    AuthorizationCode,
    /// Device code (RFC 8628).
    DeviceCode,
}

/// What [`choose_flow`] knows about where the CLI runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlowEnvironment {
    /// The CLI runs in an SSH session.
    pub ssh_session: bool,
    /// A graphical display is there to open a browser on.
    pub display: bool,
}

impl FlowEnvironment {
    /// From this process's environment: `SSH_CONNECTION` (or `SSH_TTY`),
    /// and `DISPLAY` or `WAYLAND_DISPLAY`; macOS and Windows always have a
    /// display.
    pub fn from_process() -> Self {
        let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        Self {
            ssh_session: set("SSH_CONNECTION") || set("SSH_TTY"),
            display: cfg!(any(target_os = "macos", target_os = "windows"))
                || set("DISPLAY")
                || set("WAYLAND_DISPLAY"),
        }
    }
}

/// The flow of a login: the device code when asked for (and offered), or
/// when the CLI runs over SSH without a display and the issuer offers it;
/// otherwise the browser.
pub fn choose_flow(
    device_requested: bool,
    metadata: &ProviderMetadata,
    env: &FlowEnvironment,
) -> Result<LoginFlow, LoginError> {
    let offered = metadata.device_authorization_endpoint.is_some();
    match (device_requested, offered) {
        (true, false) => Err(LoginError::DeviceUnsupported),
        (true, true) => Ok(LoginFlow::DeviceCode),
        (false, true) if env.ssh_session && !env.display => Ok(LoginFlow::DeviceCode),
        _ => Ok(LoginFlow::AuthorizationCode),
    }
}

/// The tokens of a login. `Debug` shows neither token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenSet {
    /// The access token: what the server gets.
    pub access_token: String,
    /// The refresh token, when the provider issued one.
    pub refresh_token: Option<String>,
    /// When the access token expires (from `expires_in`, else its `exp`
    /// claim, else five minutes).
    pub expires_at: DateTime<Utc>,
}

impl fmt::Debug for TokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenSet")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// What the person sees for a device code login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevicePrompt {
    /// Where to enter the code.
    pub verification_uri: String,
    /// The same page with the code filled in, when offered.
    pub verification_uri_complete: Option<String>,
    /// The code to enter.
    pub user_code: String,
}

/// The scope parameter: the configured scopes, or [`DEFAULT_SCOPES`].
pub(crate) fn scope_of(scopes: &[String]) -> String {
    if scopes.is_empty() {
        DEFAULT_SCOPES.join(" ")
    } else {
        scopes.join(" ")
    }
}

/// The authorization code flow with PKCE on a loopback redirect. `open` gets
/// the authorization URL (the caller also prints it); the login ends with
/// the callback, or with [`LoginError::TimedOut`] after `timeout`.
pub async fn authorization_code_login(
    metadata: &ProviderMetadata,
    client: &OidcClientConfig,
    open: &(dyn Fn(&str) + Send + Sync),
    timeout: Duration,
) -> Result<TokenSet, LoginError> {
    let loopback = Loopback::bind(
        client
            .redirect_uri
            .as_deref()
            .unwrap_or(DEFAULT_REDIRECT_URI),
    )
    .await?;
    let redirect_uri = loopback.redirect_uri.clone();
    let verifier = pkce::random_token();
    let state = pkce::random_token();
    let mut url = Url::parse(&metadata.authorization_endpoint).map_err(|error| {
        LoginError::Issuer(format!("the authorization endpoint is not a URL: {error}"))
    })?;
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", &client.client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("scope", &scope_of(&client.scopes))
            .append_pair("state", &state)
            .append_pair("code_challenge", &pkce::challenge(&verifier))
            .append_pair("code_challenge_method", "S256");
        for (key, value) in &client.extra_params {
            query.append_pair(key, value);
        }
    }
    open(url.as_str());
    let code = tokio::time::timeout(timeout, loopback.wait_for_code(&state))
        .await
        .map_err(|_| LoginError::TimedOut)??;
    token_request(
        &metadata.token_endpoint,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &redirect_uri),
            ("client_id", &client.client_id),
            ("code_verifier", &verifier),
        ],
    )
    .await
}

#[derive(Deserialize)]
struct DeviceAuthorization {
    device_code: String,
    user_code: String,
    #[serde(alias = "verification_url")]
    verification_uri: String,
    #[serde(default)]
    verification_uri_complete: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    interval: Option<u64>,
}

/// The device code flow (RFC 8628): `show` gets the code to enter; the
/// token endpoint is polled at the announced interval (5 s by default),
/// slower on `slow_down`, until approval, refusal, expiry or `timeout`.
pub async fn device_login(
    metadata: &ProviderMetadata,
    client: &OidcClientConfig,
    show: &(dyn Fn(&DevicePrompt) + Send + Sync),
    timeout: Duration,
) -> Result<TokenSet, LoginError> {
    let endpoint = metadata
        .device_authorization_endpoint
        .as_deref()
        .ok_or(LoginError::DeviceUnsupported)?;
    let scope = scope_of(&client.scopes);
    let mut form: Vec<(&str, &str)> = vec![("client_id", &client.client_id), ("scope", &scope)];
    for (key, value) in &client.extra_params {
        form.push((key, value));
    }
    let response = issuer_http()?
        .post(endpoint)
        .form(&form)
        .send()
        .await
        .map_err(|error| LoginError::Issuer(format!("cannot reach {endpoint}: {error}")))?;
    if !response.status().is_success() {
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        return Err(oauth_failure(&body).unwrap_or_else(|| {
            LoginError::Issuer(format!(
                "the device authorization endpoint answered {status}"
            ))
        }));
    }
    let authorization: DeviceAuthorization = response.json().await.map_err(|error| {
        LoginError::Issuer(format!("unreadable device authorization answer: {error}"))
    })?;
    show(&DevicePrompt {
        verification_uri: printable(&authorization.verification_uri),
        verification_uri_complete: authorization
            .verification_uri_complete
            .as_deref()
            .map(printable),
        user_code: printable(&authorization.user_code),
    });
    let lifetime = authorization
        .expires_in
        .map(Duration::from_secs)
        .map_or(timeout, |expires| expires.min(timeout));
    let mut interval = Duration::from_secs(authorization.interval.unwrap_or(5).max(1));
    let poll = async {
        loop {
            tokio::time::sleep(interval).await;
            let answer = token_call(
                &metadata.token_endpoint,
                &[
                    ("grant_type", DEVICE_GRANT),
                    ("device_code", &authorization.device_code),
                    ("client_id", &client.client_id),
                ],
            )
            .await;
            match answer {
                Ok(tokens) => return Ok(tokens),
                Err(TokenFailure::OAuth { error, description }) => match error.as_str() {
                    "authorization_pending" => {}
                    "slow_down" => interval += Duration::from_secs(5),
                    "access_denied" => return Err(LoginError::Denied(with(&error, &description))),
                    "expired_token" => return Err(LoginError::TimedOut),
                    _ => return Err(oauth_error(&error, &description)),
                },
                Err(TokenFailure::Other(error)) => return Err(error),
            }
        }
    };
    tokio::time::timeout(lifetime, poll)
        .await
        .map_err(|_| LoginError::TimedOut)?
}

/// A form POST to the token endpoint: no redirects, 10 s timeout. An OAuth
/// `invalid_grant` is [`LoginError::Expired`].
pub(crate) async fn token_request(
    endpoint: &str,
    form: &[(&str, &str)],
) -> Result<TokenSet, LoginError> {
    token_call(endpoint, form)
        .await
        .map_err(|failure| match failure {
            TokenFailure::OAuth { error, description } => oauth_error(&error, &description),
            TokenFailure::Other(error) => error,
        })
}

enum TokenFailure {
    OAuth { error: String, description: String },
    Other(LoginError),
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<Value>,
}

async fn token_call(endpoint: &str, form: &[(&str, &str)]) -> Result<TokenSet, TokenFailure> {
    let response = issuer_http()
        .map_err(TokenFailure::Other)?
        .post(endpoint)
        .form(form)
        .send()
        .await
        .map_err(|error| {
            TokenFailure::Other(LoginError::Issuer(format!(
                "cannot reach the token endpoint {endpoint}: {error}"
            )))
        })?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(match (body.get("error").and_then(Value::as_str), &body) {
            (Some(error), body) => TokenFailure::OAuth {
                error: printable(error),
                description: body
                    .get("error_description")
                    .and_then(Value::as_str)
                    .map(printable)
                    .unwrap_or_default(),
            },
            _ => TokenFailure::Other(LoginError::Issuer(format!(
                "the token endpoint answered {status}"
            ))),
        });
    }
    let answer: TokenAnswer = serde_json::from_value(body).map_err(|error| {
        TokenFailure::Other(LoginError::Issuer(format!(
            "the token endpoint sent no usable access token: {error}"
        )))
    })?;
    let lifetime = expires_at(Utc::now(), answer.expires_in.as_ref(), &answer.access_token);
    Ok(TokenSet {
        access_token: answer.access_token,
        refresh_token: answer.refresh_token.filter(|token| !token.is_empty()),
        expires_at: lifetime,
    })
}

fn oauth_failure(body: &Value) -> Option<LoginError> {
    let error = body.get("error")?.as_str()?;
    let description = body
        .get("error_description")
        .and_then(Value::as_str)
        .unwrap_or_default();
    Some(oauth_error(&printable(error), &printable(description)))
}

fn oauth_error(error: &str, description: &str) -> LoginError {
    if error == "invalid_grant" {
        LoginError::Expired
    } else {
        LoginError::Issuer(with(error, description))
    }
}

fn with(error: &str, description: &str) -> String {
    if description.is_empty() {
        error.to_string()
    } else {
        format!("{error}: {description}")
    }
}

/// When an access token issued at `now` expires: `now + expires_in` (0 s
/// to one year), else its `exp` claim when it is a JWT, else five minutes.
fn expires_at(now: DateTime<Utc>, expires_in: Option<&Value>, access_token: &str) -> DateTime<Utc> {
    expires_in
        .and_then(|value| value.as_i64().or_else(|| value.as_str()?.parse().ok()))
        .and_then(|seconds| {
            // A year at most; a negative or absurd answer is not trusted.
            if !(0..=MAX_LIFETIME_SECS).contains(&seconds) {
                return None;
            }
            now.checked_add_signed(chrono::Duration::try_seconds(seconds)?)
        })
        .or_else(|| jwt_expiry(access_token))
        .unwrap_or(now + chrono::Duration::seconds(FALLBACK_LIFETIME_SECS))
}

/// The `exp` claim of a JWT access token, decoded without verification:
/// only to schedule the refresh. `None` for an opaque token.
fn jwt_expiry(token: &str) -> Option<DateTime<Utc>> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    DateTime::from_timestamp(claims.get("exp")?.as_i64()?, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unusable_expires_in_falls_back_to_five_minutes() {
        let now = Utc::now();
        for (expires_in, expected) in [
            (serde_json::json!(3600), 3600),
            (serde_json::json!("3600"), 3600),
            (serde_json::json!(i64::MAX), FALLBACK_LIFETIME_SECS),
            (serde_json::json!(-30), FALLBACK_LIFETIME_SECS),
        ] {
            let expiry = expires_at(now, Some(&expires_in), "opaque");
            assert_eq!((expiry - now).num_seconds(), expected, "{expires_in}");
        }
    }

    #[test]
    fn the_expiry_of_a_jwt_access_token_is_its_exp_claim() {
        let payload = pkce::base64url(br#"{"exp":2000000000}"#);
        let token = format!("eyJhbGciOiJub25lIn0.{payload}.sig");
        assert_eq!(jwt_expiry(&token).unwrap().timestamp(), 2_000_000_000);
        assert_eq!(jwt_expiry("opaque-token"), None);
    }
}
