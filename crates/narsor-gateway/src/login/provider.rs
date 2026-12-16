//! The gateway as a confidential client of the identity provider:
//! `client_secret_basic`, PKCE and a nonce.
//!
//! The secret is a file that is read for every call, so a missing Secret
//! stops only the login and a rotated one needs no restart. Neither it nor a
//! code or token reaches a log or an error: a refusal is logged by its OAuth
//! error code only.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::Engine as _;
use narsor_shared::config::is_protected_url;
use narsor_shared::pkce;
use reqwest::header::{HeaderValue, AUTHORIZATION};
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{Mutex, Semaphore};

use super::sessions::{Attempt, Tokens};

/// All provider work of one request; the login client gives up after 10 s.
const DEADLINE: Duration = Duration::from_secs(9);
/// The discovery part of it, so that the call after it has time left.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the discovery document is believed.
const DISCOVERY_AGE: Duration = Duration::from_secs(3600);
/// How long no new attempt is made after discovery failed: without it every
/// call in an outage would wait for its own timeout, one after another.
const DISCOVERY_RETRY: Duration = Duration::from_secs(30);
/// Provider calls at the same time: anyone can ask for one.
const MAX_CALLS: usize = 32;
/// Clock-skew allowance for the ID token.
const LEEWAY_SECS: i64 = 30;

/// The client the administrator registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientSettings {
    pub issuer: String,
    pub client_id: String,
    pub secret_file: PathBuf,
    /// Non-empty, with `openid`.
    pub scopes: Vec<String>,
    pub extra_params: BTreeMap<String, String>,
    /// The registered redirect URI.
    pub callback: String,
}

/// Why the provider gave nothing. The details are in the gateway log.
#[derive(Debug, PartialEq, Eq)]
pub enum ProviderError {
    /// It refused this code or token.
    Refused,
    /// It refused the gateway, or cannot be used now.
    Unavailable,
}

#[derive(Debug, Clone, Deserialize)]
struct Metadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    revocation_endpoint: Option<String>,
}

/// The discovery document, and when to ask for it again.
#[derive(Default)]
struct Discovery {
    metadata: Option<Metadata>,
    next: Option<Instant>,
}

/// The provider, as this client sees it.
pub struct Provider {
    settings: ClientSettings,
    http: reqwest::Client,
    discovery: Mutex<Discovery>,
    calls: Semaphore,
}

impl Provider {
    pub fn new(settings: ClientSettings) -> Result<Self, String> {
        // No redirects: one could carry the secret or a token elsewhere.
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(DEADLINE)
            .build()
            .map_err(|error| format!("cannot build the HTTP client: {error}"))?;
        Ok(Self {
            settings,
            http,
            discovery: Mutex::default(),
            calls: Semaphore::new(MAX_CALLS),
        })
    }

    /// The issuer that a callback may name (RFC 9207).
    pub fn issuer(&self) -> &str {
        &self.settings.issuer
    }

    /// Where the browser of `attempt` signs in.
    pub async fn authorization_url(&self, attempt: &Attempt) -> Result<String, ProviderError> {
        let metadata = self.bounded(self.metadata()).await?;
        let mut url =
            Url::parse(&metadata.authorization_endpoint).map_err(|_| ProviderError::Unavailable)?;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair("client_id", &self.settings.client_id)
                .append_pair("redirect_uri", &self.settings.callback)
                .append_pair("scope", &self.settings.scopes.join(" "))
                .append_pair("state", &attempt.state)
                .append_pair("nonce", &attempt.nonce)
                .append_pair("code_challenge", &pkce::challenge(&attempt.verifier))
                .append_pair("code_challenge_method", "S256");
            for (key, value) in &self.settings.extra_params {
                query.append_pair(key, value);
            }
        }
        Ok(url.into())
    }

    /// The tokens for the provider's `code`; the ID token must carry `nonce`.
    pub async fn exchange(
        &self,
        code: &str,
        verifier: &str,
        nonce: &str,
    ) -> Result<Tokens, ProviderError> {
        self.bounded(async {
            let metadata = self.metadata().await?;
            let answer = self
                .call(
                    &metadata.token_endpoint,
                    &[
                        ("grant_type", "authorization_code"),
                        ("code", code),
                        ("redirect_uri", &self.settings.callback),
                        ("code_verifier", verifier),
                    ],
                )
                .await?;
            let checked = answer["id_token"]
                .as_str()
                .ok_or("the answer has no ID token")
                .and_then(|token| {
                    check_id_token(
                        token,
                        &self.settings.issuer,
                        &self.settings.client_id,
                        nonce,
                        chrono::Utc::now().timestamp(),
                    )
                });
            if let Err(problem) = checked {
                tracing::error!(problem, "login: the provider's ID token is not usable");
                return Err(ProviderError::Unavailable);
            }
            tokens_of(&answer)
        })
        .await
    }

    /// New tokens for `refresh_token`. No scope is sent: the granted one
    /// stays (RFC 6749 6).
    pub async fn refresh(&self, refresh_token: &str) -> Result<Tokens, ProviderError> {
        self.bounded(async {
            let metadata = self.metadata().await?;
            let answer = self
                .call(
                    &metadata.token_endpoint,
                    &[
                        ("grant_type", "refresh_token"),
                        ("refresh_token", refresh_token),
                    ],
                )
                .await?;
            tokens_of(&answer)
        })
        .await
    }

    /// Revokes `token`; `false` when the provider has no revocation endpoint.
    pub async fn revoke(&self, token: &str) -> Result<bool, ProviderError> {
        self.bounded(async {
            let Some(endpoint) = self.metadata().await?.revocation_endpoint else {
                return Ok(false);
            };
            self.call(
                &endpoint,
                &[("token", token), ("token_type_hint", "refresh_token")],
            )
            .await
            .map(|_| true)
        })
        .await
    }

    /// The client secret, or a problem that names the file.
    pub async fn secret(&self) -> Result<String, String> {
        let file = &self.settings.secret_file;
        let text = tokio::fs::read_to_string(file).await.map_err(|error| {
            format!("cannot read the client secret {}: {error}", file.display())
        })?;
        let secret = text.trim_end_matches(['\r', '\n']);
        if secret.is_empty() {
            return Err(format!("the client secret {} is empty", file.display()));
        }
        Ok(secret.to_string())
    }

    /// `work` with a free place and within [`DEADLINE`].
    async fn bounded<T>(
        &self,
        work: impl std::future::Future<Output = Result<T, ProviderError>>,
    ) -> Result<T, ProviderError> {
        let placed = async {
            let _place = self.calls.acquire().await;
            work.await
        };
        tokio::time::timeout(DEADLINE, placed)
            .await
            .unwrap_or_else(|_| {
                tracing::error!("login: the identity provider did not answer in time");
                Err(ProviderError::Unavailable)
            })
    }

    /// The discovery document: an hour old at most, or an older one while the
    /// provider does not answer.
    async fn metadata(&self) -> Result<Metadata, ProviderError> {
        let mut discovery = self.discovery.lock().await;
        if discovery.next.is_none_or(|next| Instant::now() >= next) {
            let age = match self.discover().await {
                Ok(metadata) => {
                    discovery.metadata = Some(metadata);
                    DISCOVERY_AGE
                }
                Err(error) => {
                    tracing::error!(%error, "login: no usable discovery document");
                    DISCOVERY_RETRY
                }
            };
            discovery.next = Some(Instant::now() + age);
        }
        discovery.metadata.clone().ok_or(ProviderError::Unavailable)
    }

    async fn discover(&self) -> Result<Metadata, String> {
        let issuer = &self.settings.issuer;
        let url = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        let response = self
            .http
            .get(&url)
            .timeout(DISCOVERY_TIMEOUT)
            .send()
            .await
            .map_err(|error| causes(&error))?;
        if !response.status().is_success() {
            return Err(format!("{url} answered {}", response.status()));
        }
        let metadata: Metadata = response.json().await.map_err(|error| causes(&error))?;
        if metadata.issuer != *issuer {
            return Err(format!(
                "{url} names the issuer {:?}, not the configured {issuer:?}",
                metadata.issuer
            ));
        }
        let loopback_allowed = issuer.starts_with("http://");
        for endpoint in [&metadata.authorization_endpoint, &metadata.token_endpoint]
            .into_iter()
            .chain(&metadata.revocation_endpoint)
        {
            if !Url::parse(endpoint).is_ok_and(|url| is_protected_url(&url, loopback_allowed)) {
                return Err(format!("the endpoint {endpoint:?} is not an https:// URL"));
            }
        }
        Ok(metadata)
    }

    /// A form POST with the client authentication; the JSON of a success
    /// (`null` for an empty one).
    async fn call(&self, endpoint: &str, form: &[(&str, &str)]) -> Result<Value, ProviderError> {
        let secret = self.secret().await.map_err(|error| {
            tracing::error!(%error, "login: no client secret");
            ProviderError::Unavailable
        })?;
        let response = self
            .http
            .post(endpoint)
            .header(AUTHORIZATION, basic(&self.settings.client_id, &secret))
            .form(form)
            .send()
            .await
            .map_err(|error| {
                tracing::error!(error = %causes(&error), "login: the identity provider is unreachable");
                ProviderError::Unavailable
            })?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        // Only the code: a description may repeat what was sent.
        let error: String = body["error"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
            .take(64)
            .collect();
        match error.as_str() {
            // `invalid_request` too: the gateway's requests are well-formed,
            // so it can only be about the code or token in them.
            "invalid_grant" | "invalid_request" if status != StatusCode::TOO_MANY_REQUESTS => {
                tracing::warn!(%status, error, "login: the identity provider refused a code or token");
                Err(ProviderError::Refused)
            }
            "invalid_client" | "unauthorized_client" => Err(self.client_refused(status, &error)),
            _ if status == StatusCode::UNAUTHORIZED => Err(self.client_refused(status, &error)),
            // A rate limit or an outage: the user's login is still good.
            _ => {
                tracing::error!(%status, error, "login: the identity provider did not do a request");
                Err(ProviderError::Unavailable)
            }
        }
    }

    fn client_refused(&self, status: StatusCode, error: &str) -> ProviderError {
        tracing::error!(
            %status, error, client_id = self.settings.client_id,
            "login: the identity provider refuses the client: check the client id and secret"
        );
        ProviderError::Unavailable
    }
}

/// `error` with its causes: a timeout, DNS and a refusal look different.
fn causes(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

/// HTTP Basic with both parts form-encoded first (RFC 6749 2.3.1).
fn basic(client_id: &str, secret: &str) -> HeaderValue {
    let credentials = format!("{}:{}", form_encoded(client_id), form_encoded(secret));
    let encoded = base64::engine::general_purpose::STANDARD.encode(credentials);
    let mut value =
        HeaderValue::from_str(&format!("Basic {encoded}")).expect("base64 is a header value");
    value.set_sensitive(true);
    value
}

fn form_encoded(text: &str) -> String {
    serde_urlencoded::to_string([(text, "")])
        .map(|pair| pair.trim_end_matches('=').to_string())
        .unwrap_or_default()
}

fn tokens_of(answer: &Value) -> Result<Tokens, ProviderError> {
    let text = |name: &str| {
        answer[name]
            .as_str()
            .filter(|token| !token.is_empty())
            .map(str::to_string)
    };
    let Some(access_token) = text("access_token") else {
        tracing::error!("login: the provider's token answer has no access token");
        return Err(ProviderError::Unavailable);
    };
    Ok(Tokens {
        access_token,
        refresh_token: text("refresh_token"),
        expires_in: answer["expires_in"]
            .as_i64()
            .or_else(|| answer["expires_in"].as_str()?.parse().ok()),
    })
}

/// Checks the claims of an ID token. Its signature is not checked: the token
/// comes straight from the provider's token endpoint over TLS, which OIDC
/// Core 3.1.3.7 accepts in place of the signature.
fn check_id_token(
    token: &str,
    issuer: &str,
    client_id: &str,
    nonce: &str,
    now: i64,
) -> Result<(), &'static str> {
    let claims: Value = token
        .split('.')
        .nth(1)
        .and_then(|payload| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(payload.trim_end_matches('='))
                .ok()
        })
        .and_then(|payload| serde_json::from_slice(&payload).ok())
        .ok_or("the ID token is not a JWT")?;
    if claims["iss"] != issuer {
        return Err("the ID token names another issuer");
    }
    let for_client = match &claims["aud"] {
        Value::Array(audiences) => audiences.iter().any(|audience| audience == client_id),
        audience => audience == client_id,
    };
    if !for_client || claims.get("azp").is_some_and(|azp| azp != client_id) {
        return Err("the ID token is for another client");
    }
    if claims["exp"]
        .as_i64()
        .is_none_or(|exp| exp + LEEWAY_SECS <= now)
    {
        return Err("the ID token has expired");
    }
    if claims["nonce"] != nonce {
        return Err("the ID token does not carry the nonce of this login");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_id_token_of_another_login_client_or_time_is_refused() {
        let nonce = pkce::random_token();
        let good = json!({"iss": "https://i.example", "aud": "gw", "exp": 1000, "nonce": nonce});
        let check = |claims: &Value| {
            let payload = pkce::base64url(claims.to_string().as_bytes());
            check_id_token(
                &format!("h.{payload}.s"),
                "https://i.example",
                "gw",
                &nonce,
                900,
            )
        };
        assert_eq!(check(&good), Ok(()));
        for (claim, value) in [
            ("iss", json!("https://other.example")),
            ("aud", json!(["other"])),
            ("azp", json!("other")),
            ("exp", json!(800)),
            ("nonce", json!("other")),
            ("nonce", Value::Null),
        ] {
            let mut bad = good.clone();
            bad[claim] = value;
            assert!(check(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_credentials_are_form_encoded_before_base64() {
        let value = basic("narsor-gateway", "a+b%c:d=");
        assert!(value.is_sensitive());
        let encoded = value.to_str().unwrap().strip_prefix("Basic ").unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(decoded, b"narsor-gateway:a%2Bb%25c%3Ad%3D");
    }
}
