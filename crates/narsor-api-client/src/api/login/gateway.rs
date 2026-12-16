//! The login through the gateway, which is a confidential client of the
//! provider: this program never talks to the provider. The browser brings a
//! one-time code to the loopback address, or the person types it; with the
//! PKCE verifier it becomes tokens. Refresh and revocation then go to the
//! gateway's endpoints like to those of any provider.

use std::time::Duration;

use futures::future::BoxFuture;
use narsor_protocol::api::{
    GatewayLogin, GatewayLoginRedirect, GatewayLoginRequest, GatewayLoginStarted,
    GATEWAY_LOGIN_PATH, GATEWAY_TOKEN_PATH, GATEWAY_WRONG_CODE,
};
use narsor_shared::config::is_protected_url;
use narsor_shared::pkce;
use reqwest::Url;
use serde_json::Value;

use super::flows::{oauth_error, oauth_failure, token_call, TokenFailure, TokenSet};
use super::loopback::Loopback;
use super::{issuer_http, FlowEnvironment, LoginError};

/// The longest lifetime of a login believed.
const MAX_LIFETIME: Duration = Duration::from_secs(3600);

/// How the one-time code reaches this program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeDelivery {
    /// The browser on this computer brings it to this redirect URI.
    Loopback(String),
    /// The person types it from the gateway's page.
    Typed,
}

impl CodeDelivery {
    /// Typed when asked for, or when there is no display for a browser;
    /// a given redirect URI always means loopback.
    pub fn choose(typed: bool, redirect_uri: Option<String>, env: &FlowEnvironment) -> Self {
        match redirect_uri {
            _ if typed => Self::Typed,
            Some(uri) => Self::Loopback(uri),
            None if env.display => Self::Loopback(super::DEFAULT_REDIRECT_URI.to_string()),
            None => Self::Typed,
        }
    }
}

/// Sends the person to the gateway's page and asks for the code it shows.
pub trait CodePrompt: Send {
    /// The typed text; `again` after a wrong code. `None`: nobody can answer.
    fn ask(&mut self, login_url: &str, again: bool) -> BoxFuture<'_, Option<String>>;
}

/// The URL of a gateway login route. The login host must be HTTPS (or HTTP
/// on a loopback host): codes and tokens go there.
pub fn gateway_endpoint(login: &GatewayLogin, path: &str) -> Result<String, LoginError> {
    Url::parse(&login.url)
        .ok()
        .filter(|url| is_protected_url(url, true))
        .map(|url| format!("{}{path}", url.origin().ascii_serialization()))
        .ok_or_else(|| {
            LoginError::Config("the gateway's login address is not an https:// URL".to_string())
        })
}

/// Signs in through the gateway. The login URL goes to `open` (the caller
/// also prints it), or to `prompt` with [`CodeDelivery::Typed`].
pub async fn gateway_login(
    login: &GatewayLogin,
    delivery: &CodeDelivery,
    open: &(dyn Fn(&str) + Send + Sync),
    prompt: &mut dyn CodePrompt,
) -> Result<TokenSet, LoginError> {
    let token_endpoint = gateway_endpoint(login, GATEWAY_TOKEN_PATH)?;
    let verifier = pkce::random_token();
    let state = pkce::random_token();
    let loopback = match delivery {
        CodeDelivery::Loopback(uri) => Some(Loopback::bind(uri).await?),
        CodeDelivery::Typed => None,
    };
    let started = start(
        login,
        &GatewayLoginRequest {
            code_challenge: pkce::challenge(&verifier),
            redirect: loopback.as_ref().map(|loopback| GatewayLoginRedirect {
                uri: loopback.redirect_uri.clone(),
                state: state.clone(),
            }),
        },
    )
    .await?;
    let finish = async {
        if let Some(loopback) = loopback {
            open(&started.login_url);
            let code = loopback.wait_for_code(&state).await?;
            return redeem(&token_endpoint, &code, &verifier)
                .await
                .map_err(LoginError::from);
        }
        let mut again = false;
        loop {
            let typed = prompt.ask(&started.login_url, again).await.ok_or_else(|| {
                LoginError::Denied("no code was entered in the terminal".to_string())
            })?;
            again = true;
            if typed.trim().is_empty() {
                continue;
            }
            match redeem(&token_endpoint, typed.trim(), &verifier).await {
                Err(TokenFailure::OAuth { error, .. }) if error == GATEWAY_WRONG_CODE => {}
                result => return result.map_err(LoginError::from),
            }
        }
    };
    let lifetime = Duration::from_secs(started.expires_in).min(MAX_LIFETIME);
    tokio::time::timeout(lifetime, finish)
        .await
        .map_err(|_| LoginError::TimedOut)?
}

async fn start(
    login: &GatewayLogin,
    request: &GatewayLoginRequest,
) -> Result<GatewayLoginStarted, LoginError> {
    let endpoint = gateway_endpoint(login, GATEWAY_LOGIN_PATH)?;
    let response = issuer_http()?
        .post(&endpoint)
        .json(request)
        .send()
        .await
        .map_err(|error| LoginError::Gateway(format!("cannot reach {endpoint}: {error}")))?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(match oauth_failure(&body) {
            Some(LoginError::Issuer(detail)) => LoginError::Gateway(detail),
            _ => LoginError::Gateway(format!("{endpoint} answered {status}")),
        });
    }
    let started: GatewayLoginStarted = serde_json::from_value(body)
        .map_err(|error| LoginError::Gateway(format!("unreadable login answer: {error}")))?;
    // The browser opens it: it must be a page of the login host itself.
    let own = Url::parse(&started.login_url)
        .is_ok_and(|url| Url::parse(&endpoint).is_ok_and(|host| url.origin() == host.origin()));
    if !own || started.login_url.chars().any(char::is_control) {
        return Err(LoginError::Gateway(
            "the login URL is not on the gateway's login host".to_string(),
        ));
    }
    Ok(started)
}

async fn redeem(endpoint: &str, code: &str, verifier: &str) -> Result<TokenSet, TokenFailure> {
    token_call(
        endpoint,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", verifier),
        ],
    )
    .await
}

impl From<TokenFailure> for LoginError {
    fn from(failure: TokenFailure) -> Self {
        match failure {
            TokenFailure::OAuth { error, description } => oauth_error(&error, &description),
            TokenFailure::Other(error) => error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_code_is_typed_where_no_browser_can_reach_this_program() {
        let env = |display| FlowEnvironment {
            ssh_session: false,
            display,
        };
        let fixed = || Some("http://127.0.0.1:8400/callback".to_string());
        let loopback = |uri: &str| CodeDelivery::Loopback(uri.to_string());
        for (typed, redirect, display, expected) in [
            (false, None, true, loopback("http://127.0.0.1/callback")),
            (false, None, false, CodeDelivery::Typed),
            (true, fixed(), true, CodeDelivery::Typed),
            // `ssh -L` with a fixed port.
            (
                false,
                fixed(),
                false,
                loopback("http://127.0.0.1:8400/callback"),
            ),
        ] {
            assert_eq!(
                CodeDelivery::choose(typed, redirect, &env(display)),
                expected
            );
        }
    }

    #[test]
    fn codes_and_tokens_go_only_to_a_protected_login_host() {
        for (url, accepted) in [
            ("https://auth.narsor.example", true),
            ("http://127.0.0.1:8080", true),
            ("http://auth.narsor.example", false),
            ("ftp://auth.narsor.example", false),
        ] {
            let login = GatewayLogin {
                url: url.to_string(),
            };
            assert_eq!(
                gateway_endpoint(&login, "/v1/token").ok(),
                accepted.then(|| format!("{url}/v1/token"))
            );
        }
    }
}
