//! The login host: the gateway signs a user in at the identity provider as a
//! confidential client and hands the result to the program that asked.
//!
//! It is a host of its own, so no page of an instance shares its origin in
//! either routing mode. The program (`narsor-cli auth login`) starts a login
//! with a PKCE challenge and opens the returned URL in a browser; the browser
//! signs in and brings a one-time code to the program's loopback address, or
//! shows it to be typed; the program redeems it with its PKCE verifier. The
//! result always goes to the person who signed in, so a login URL sent to
//! somebody else gives the sender nothing.
//!
//! * [`sessions`] — the logins in progress;
//! * [`provider`] — the calls to the identity provider;
//! * [`routes`] — the HTTP routes and pages.

pub mod provider;
pub mod routes;
pub mod sessions;

use std::sync::Mutex;
use std::time::{Duration, Instant};

use provider::{ClientSettings, Provider};
use sessions::Logins;

use crate::fleet::Fleet;
use crate::route::{host_name, route_host};
use crate::settings::Routing;

/// The route of the provider's redirect; the administrator registers it.
pub const CALLBACK_PATH: &str = "/callback";

/// How often a name conflict is logged: every request could repeat it.
const CONFLICT_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// The checked login settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSettings {
    /// The login host's origin, without a trailing slash.
    pub origin: String,
    /// Its host name, as [`host_name`] gives it.
    pub host: String,
    pub client: ClientSettings,
}

/// The login host.
pub struct Login {
    settings: LoginSettings,
    logins: Logins,
    provider: Provider,
    conflict_logged: Mutex<Option<Instant>>,
}

impl Login {
    pub fn new(settings: LoginSettings) -> Result<Self, String> {
        Ok(Self {
            provider: Provider::new(settings.client.clone())?,
            settings,
            logins: Logins::default(),
            conflict_logged: Mutex::new(None),
        })
    }

    /// Whether a request with this `Host` is for the login host.
    pub fn serves(&self, host: &str) -> bool {
        host_name(host) == self.settings.host
    }

    /// The user whose instance has the login host's address. Then the address
    /// serves neither: the login must not take it from the instance, and the
    /// instance must not receive refresh tokens meant for the gateway.
    pub(crate) fn conflict(&self, routing: &Routing, fleet: &Fleet) -> Option<String> {
        let Routing::Host { base_domain } = routing else {
            return None;
        };
        let user = route_host(&self.settings.host, base_domain, "/").ok()?.user;
        fleet.namespace_of(&user)?;
        let mut logged = self
            .conflict_logged
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if logged.is_none_or(|at| at.elapsed() >= CONFLICT_LOG_INTERVAL) {
            *logged = Some(Instant::now());
            tracing::error!(
                user,
                host = self.settings.host,
                "login: an instance has the name of the login host; neither is served there: \
                 choose another login host or remove the instance"
            );
        }
        Some(user)
    }

    /// Logs at startup what would stop every login.
    pub(crate) async fn check(&self, routing: &Routing, fleet: &Fleet) {
        self.conflict(routing, fleet);
        match self.provider.secret().await {
            Ok(_) => tracing::info!(origin = self.settings.origin, "login: serving"),
            Err(error) => tracing::error!(%error, "login: no login works until this is fixed"),
        }
    }
}
