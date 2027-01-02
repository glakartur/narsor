//! `narsor-cli auth login`: a small, provider-neutral OIDC client.
//!
//! The instance publishes its public client settings on
//! `GET /auth/v1/client-config` ([`fetch_client_config`]); the issuer's
//! discovery document ([`discover`]) names its endpoints. The login is the
//! authorization code flow with PKCE (`S256`) on a loopback redirect
//! ([`authorization_code_login`]), or the device code flow (RFC 8628,
//! [`device_login`]) when the issuer lists a device endpoint and the
//! browser cannot reach the loopback ([`choose_flow`]).
//!
//! A gateway may instead sign the person in itself, as a confidential client
//! ([`gateway_login`]); the instance then publishes the gateway's address.
//!
//! No identity provider is assumed: Entra ID, Auth0, CAS and Keycloak
//! differ only in the configured scopes and extra authorization
//! parameters. This client is public — it never has a client secret —
//! and the token sent to the server is the access token, never the ID
//! token. Tokens never appear in `Debug` output, an error or a log.

mod discovery;
mod flows;
mod gateway;
mod loopback;
mod store;

use std::fmt;

pub use discovery::{discover, fetch_client_config, ProviderMetadata};
pub use flows::{
    authorization_code_login, choose_flow, device_login, DevicePrompt, FlowEnvironment, LoginFlow,
    TokenSet, DEFAULT_REDIRECT_URI, DEFAULT_SCOPES,
};
pub use gateway::{gateway_endpoint, gateway_login, CodeDelivery, CodePrompt};
pub use store::{
    choose_token_source, default_login_dir, fresh_access_token, load_login, login_path,
    remove_login, revoke_login, save_login, StoredLogin,
};

/// Why a login (or a refresh) did not give a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginError {
    /// The login configuration is incomplete or unusable.
    Config(String),
    /// The issuer (or the server) answered something unusable.
    Issuer(String),
    /// The gateway did not start or finish the login.
    Gateway(String),
    /// The person or the provider refused, or the callback was forged.
    Denied(String),
    /// The refresh token is no longer accepted.
    Expired,
    /// A device code was asked for, but the issuer offers none.
    DeviceUnsupported,
    /// Nobody finished the login in time.
    TimedOut,
    /// A local file or socket failed.
    Io(String),
    /// There is no stored login in `path`: nobody signed in yet.
    Missing {
        /// The file of the login store that does not exist.
        path: std::path::PathBuf,
    },
    /// The stored login of `server` can no longer be refreshed.
    NeedsLogin {
        /// The server the login was for.
        server: String,
    },
}

impl fmt::Display for LoginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoginError::Config(detail) => {
                write!(f, "The login configuration is not usable: {detail}.")
            }
            LoginError::Issuer(detail) => {
                write!(f, "The identity provider answered unexpectedly: {detail}.")
            }
            LoginError::Gateway(detail) => write!(f, "The gateway did not sign you in: {detail}."),
            LoginError::Denied(detail) => write!(f, "The login was refused: {detail}."),
            LoginError::Expired => f.write_str("The login has expired or was revoked."),
            LoginError::DeviceUnsupported => f.write_str(
                "The identity provider offers no device code login; sign in with the browser \
                 instead (without --device).",
            ),
            LoginError::TimedOut => f.write_str("The login was not finished in time."),
            LoginError::Io(detail) => write!(f, "The login failed locally: {detail}."),
            LoginError::Missing { path } => write!(
                f,
                "The login configuration is not usable: there is no login in {}; run \
                 `narsor-cli auth login`.",
                path.display()
            ),
            LoginError::NeedsLogin { server } => write!(
                f,
                "The login for {server} has expired or was revoked; run `narsor-cli auth login`."
            ),
        }
    }
}

impl std::error::Error for LoginError {}

/// `text` without control characters: provider texts reach the terminal.
pub(crate) fn printable(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_control()).collect()
}

/// The HTTP client every issuer call uses: no redirects (a redirect could
/// carry a form with a code or a refresh token elsewhere), 10 s timeout.
pub(crate) fn issuer_http() -> Result<reqwest::Client, LoginError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|error| LoginError::Io(format!("cannot build the HTTP client: {error}")))
}
