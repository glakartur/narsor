//! The instance's login configuration and the issuer's discovery document.

use narsor_protocol::api::OidcClientConfig;
use reqwest::{StatusCode, Url};
use serde::Deserialize;

use super::{issuer_http, printable, LoginError};
use crate::api::client::normalize_base_url;

/// The endpoints of the issuer, from its discovery document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderMetadata {
    /// The issuer, equal to the configured one.
    pub issuer: String,
    /// Where the browser signs in.
    pub authorization_endpoint: String,
    /// Where codes and refresh tokens become tokens.
    pub token_endpoint: String,
    /// The device authorization endpoint (RFC 8628), when offered.
    pub device_authorization_endpoint: Option<String>,
    /// The token revocation endpoint (RFC 7009), when offered.
    pub revocation_endpoint: Option<String>,
}

#[derive(Deserialize)]
struct Document {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    device_authorization_endpoint: Option<String>,
    #[serde(default)]
    revocation_endpoint: Option<String>,
}

/// Reads `GET {server}/auth/v1/client-config` without a token. The path
/// prefix of `server_url` is kept (`https://host/u/ann` reads
/// `/u/ann/auth/v1/client-config`); `404` means the instance publishes no
/// login configuration.
pub async fn fetch_client_config(server_url: &str) -> Result<Option<OidcClientConfig>, LoginError> {
    let base = normalize_base_url(server_url).map_err(LoginError::Config)?;
    let url = format!("{base}/auth/v1/client-config");
    let response = issuer_http()?
        .get(&url)
        .send()
        .await
        .map_err(|error| LoginError::Issuer(format!("cannot reach {url}: {error}")))?;
    match response.status() {
        StatusCode::NOT_FOUND => Ok(None),
        status if status.is_success() => response.json().await.map(Some).map_err(|error| {
            LoginError::Issuer(format!(
                "{url} sent an unreadable login configuration: {error}"
            ))
        }),
        status => Err(LoginError::Issuer(format!("{url} answered {status}"))),
    }
}

/// Reads `{issuer}/.well-known/openid-configuration`. The document must
/// name exactly `issuer`, and every endpoint must be `https://` (or
/// `http://` on a loopback host when the issuer is one).
pub async fn discover(issuer: &str) -> Result<ProviderMetadata, LoginError> {
    let issuer_url = parse_issuer(issuer)?;
    let url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let response = issuer_http()?
        .get(&url)
        .send()
        .await
        .map_err(|error| LoginError::Issuer(format!("cannot reach {url}: {error}")))?;
    if !response.status().is_success() {
        return Err(LoginError::Issuer(format!(
            "{url} answered {}",
            response.status()
        )));
    }
    let document: Document = response.json().await.map_err(|error| {
        LoginError::Issuer(format!("{url} is not a discovery document: {error}"))
    })?;
    if document.issuer != issuer {
        return Err(LoginError::Issuer(format!(
            "the discovery document names the issuer '{}', not the configured '{issuer}'",
            printable(&document.issuer)
        )));
    }
    let endpoint = |name: &str, value: String| -> Result<String, LoginError> {
        check_endpoint(&issuer_url, name, &value).map(|()| value)
    };
    Ok(ProviderMetadata {
        issuer: document.issuer,
        authorization_endpoint: endpoint(
            "authorization_endpoint",
            document.authorization_endpoint,
        )?,
        token_endpoint: endpoint("token_endpoint", document.token_endpoint)?,
        device_authorization_endpoint: document
            .device_authorization_endpoint
            .map(|value| endpoint("device_authorization_endpoint", value))
            .transpose()?,
        revocation_endpoint: document
            .revocation_endpoint
            .map(|value| endpoint("revocation_endpoint", value))
            .transpose()?,
    })
}

fn parse_issuer(issuer: &str) -> Result<Url, LoginError> {
    let url = Url::parse(issuer).map_err(|error| {
        LoginError::Config(format!("the issuer '{issuer}' is not a URL: {error}"))
    })?;
    match url.scheme() {
        "https" => Ok(url),
        "http" if narsor_shared::config::is_loopback_host(&url) => Ok(url),
        _ => Err(LoginError::Config(format!(
            "the issuer '{issuer}' must be an https:// URL (http:// only on a loopback host)"
        ))),
    }
}

fn check_endpoint(issuer: &Url, name: &str, value: &str) -> Result<(), LoginError> {
    let refused = || {
        LoginError::Issuer(format!(
            "the discovery document's {name} '{}' is not an https:// URL",
            printable(value)
        ))
    };
    let url = Url::parse(value).map_err(|_| refused())?;
    match url.scheme() {
        "https" => Ok(()),
        "http" if issuer.scheme() == "http" && narsor_shared::config::is_loopback_host(&url) => {
            Ok(())
        }
        _ => Err(refused()),
    }
}
