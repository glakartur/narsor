//! The server's security configuration: which mode, where to listen and —
//! in network mode — whom to trust.
//!
//! The settings themselves live in the ordinary configuration registry
//! ([`crate::config::SettingKey`]), so they reach the daemon through the same
//! file, environment and `config show` as every other setting. Each value is
//! checked on its own there (with the parsers below); what only makes sense
//! across several of them — network mode needs an issuer, an audience and a
//! TLS policy; trusted mode must stay on loopback — is checked here, once, by
//! [`SecuritySettings::validate`], before the daemon touches anything.

use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};

use narsor_protocol::api::OidcClientConfig;

use ipnet::IpNet;
use reqwest::Url;

use crate::config::{
    parse_extra_param, parse_redirect_uri, parse_scope, settings, Problem, Resolved, SettingKey,
};

use super::oidc::OidcSettings;
use super::owner::{OwnerConfig, OwnerMatch, OwnerRule};

/// How the server authenticates its users (R35, R36).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerMode {
    /// One machine, one person: a random per-process token in a `0600`
    /// discovery file, served on loopback only.
    Trusted,
    /// OIDC users, one installation owner, TLS terminated by a trusted proxy.
    Network,
}

/// Who terminates TLS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsTermination {
    /// Nobody: acceptable only on loopback.
    None,
    /// A reverse proxy at one of the trusted addresses. The server itself
    /// speaks plain HTTP to it and refuses every other peer.
    Proxy,
}

/// The security settings as configured, before cross-checking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecuritySettings {
    /// The mode.
    pub mode: ServerMode,
    /// `host:port` to listen on.
    pub bind: String,
    /// `host:port` of the internal listener (network mode only); `None`
    /// when there is none.
    pub internal_bind: Option<String>,
    /// The trusted OIDC issuer, matched exactly.
    pub oidc_issuer: Option<String>,
    /// The audience every token must carry.
    pub oidc_audience: Option<String>,
    /// The installation owner's subject, when bound by deployment config.
    pub owner_subject: Option<String>,
    /// The claim of the owner rule; `None` is `sub`.
    pub owner_claim: Option<String>,
    /// The value of the owner rule; `None` is no rule.
    pub owner_value: Option<String>,
    /// How the owner rule applies; `None` is `first_binding`.
    pub owner_match: Option<String>,
    /// Who terminates TLS.
    pub tls_termination: TlsTermination,
    /// Addresses or CIDR ranges of the TLS-terminating proxies.
    pub trusted_proxies: Vec<String>,
    /// Browser origins allowed to call the API.
    pub cors_allowed_origins: Vec<String>,
    /// The public client id the CLI login uses; `None` publishes no login
    /// configuration.
    pub oidc_client_id: Option<String>,
    /// The scopes the login asks for.
    pub oidc_client_scopes: Vec<String>,
    /// Extra authorization parameters of the login, `key=value`.
    pub oidc_client_extra_params: Vec<String>,
    /// The login's loopback redirect URI.
    pub oidc_client_redirect_uri: Option<String>,
}

impl SecuritySettings {
    /// Trusted mode on a system-chosen loopback port: what an installation
    /// without any security setting gets, and what in-process tests use.
    pub fn trusted_loopback() -> Self {
        Self {
            mode: ServerMode::Trusted,
            bind: settings::DEFAULT_SERVER_BIND.to_string(),
            internal_bind: None,
            oidc_issuer: None,
            oidc_audience: None,
            owner_subject: None,
            owner_claim: None,
            owner_value: None,
            owner_match: None,
            tls_termination: TlsTermination::None,
            trusted_proxies: Vec::new(),
            cors_allowed_origins: Vec::new(),
            oidc_client_id: None,
            oidc_client_scopes: Vec::new(),
            oidc_client_extra_params: Vec::new(),
            oidc_client_redirect_uri: None,
        }
    }

    /// The settings the resolved configuration holds. Each value already
    /// passed its own check while the configuration was resolved.
    pub fn from_config(config: &Resolved) -> Self {
        let mode = match config.text(SettingKey::ServerMode) {
            Some(settings::SERVER_MODE_NETWORK) => ServerMode::Network,
            _ => ServerMode::Trusted,
        };
        let tls_termination = match config.text(SettingKey::TlsTermination) {
            Some(settings::TLS_TERMINATION_PROXY) => TlsTermination::Proxy,
            _ => TlsTermination::None,
        };
        Self {
            mode,
            bind: config
                .text(SettingKey::ServerBind)
                .unwrap_or(settings::DEFAULT_SERVER_BIND)
                .to_string(),
            internal_bind: config
                .text(SettingKey::ServerInternalBind)
                .filter(|text| !text.trim().is_empty())
                .map(str::to_string),
            oidc_issuer: config.text(SettingKey::OidcIssuer).map(str::to_string),
            oidc_audience: config.text(SettingKey::OidcAudience).map(str::to_string),
            owner_subject: config.text(SettingKey::OwnerSubject).map(str::to_string),
            owner_claim: config.text(SettingKey::OwnerClaim).map(str::to_string),
            owner_value: config.text(SettingKey::OwnerValue).map(str::to_string),
            owner_match: config.text(SettingKey::OwnerMatch).map(str::to_string),
            tls_termination,
            trusted_proxies: config.list(SettingKey::TrustedProxies),
            cors_allowed_origins: config.list(SettingKey::CorsAllowedOrigins),
            oidc_client_id: config.text(SettingKey::OidcClientId).map(str::to_string),
            oidc_client_scopes: config.list(SettingKey::OidcClientScopes),
            oidc_client_extra_params: config.list(SettingKey::OidcClientExtraParams),
            oidc_client_redirect_uri: config
                .text(SettingKey::OidcClientRedirectUri)
                .map(str::to_string),
        }
    }

    /// Cross-checks the settings and resolves the bind address.
    ///
    /// Every problem is reported at once, so an operator fixing a
    /// deployment does not discover them one restart at a time.
    pub fn validate(&self) -> Result<SecurityPlan, SecurityConfigError> {
        let mut problems = Vec::new();
        let cors = match self
            .cors_allowed_origins
            .iter()
            .map(|origin| parse_origin(origin))
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(origins) => CorsPolicy {
                allowed_origins: origins,
            },
            Err(message) => {
                problems.push(Problem::at(
                    SettingKey::CorsAllowedOrigins,
                    format!("{}: {message}", SettingKey::CorsAllowedOrigins),
                ));
                CorsPolicy::deny()
            }
        };
        let bind = match resolve_bind(&self.bind) {
            Ok(addresses) => Some(addresses),
            Err(message) => {
                problems.push(Problem::at(
                    SettingKey::ServerBind,
                    format!("{}: {message}", SettingKey::ServerBind),
                ));
                None
            }
        };

        let plan = match self.mode {
            ServerMode::Trusted => self.trusted_plan(bind, cors, &mut problems),
            ServerMode::Network => self.network_plan(bind, cors, &mut problems),
        };
        match plan {
            Some(plan) if problems.is_empty() => Ok(plan),
            _ => Err(SecurityConfigError { problems }),
        }
    }

    fn trusted_plan(
        &self,
        bind: Option<Vec<SocketAddr>>,
        cors: CorsPolicy,
        problems: &mut Vec<Problem>,
    ) -> Option<SecurityPlan> {
        // Settings that only mean something in network mode are refused
        // rather than ignored: an operator who set an issuer believes users
        // are authenticated, and a trusted daemon would prove them wrong.
        let network_only = [
            (SettingKey::OidcIssuer, self.oidc_issuer.is_some()),
            (SettingKey::OidcAudience, self.oidc_audience.is_some()),
            (SettingKey::OwnerSubject, self.owner_subject.is_some()),
            (SettingKey::OwnerValue, self.owner_value.is_some()),
            (
                SettingKey::OwnerClaim,
                self.owner_claim
                    .as_deref()
                    .is_some_and(|claim| claim.trim() != settings::DEFAULT_OWNER_CLAIM),
            ),
            (
                SettingKey::OwnerMatch,
                self.owner_match
                    .as_deref()
                    .is_some_and(|mode| mode.trim() != settings::OWNER_MATCH_FIRST_BINDING),
            ),
            (SettingKey::OidcClientId, self.oidc_client_id.is_some()),
            (
                SettingKey::OidcClientScopes,
                !self.oidc_client_scopes.is_empty(),
            ),
            (
                SettingKey::OidcClientExtraParams,
                !self.oidc_client_extra_params.is_empty(),
            ),
            (
                SettingKey::OidcClientRedirectUri,
                self.oidc_client_redirect_uri.is_some(),
            ),
            (SettingKey::ServerInternalBind, self.internal_bind.is_some()),
            (SettingKey::TrustedProxies, !self.trusted_proxies.is_empty()),
            (
                SettingKey::TlsTermination,
                self.tls_termination != TlsTermination::None,
            ),
        ];
        let mode = SettingKey::ServerMode;
        for (key, set) in network_only {
            if set {
                problems.push(Problem::at(
                    key,
                    format!(
                        "{key} is set, but {mode} is 'trusted', which ignores it; set \
                         {mode}: network to authenticate users, or remove {key}"
                    ),
                ));
            }
        }
        let addresses = bind?;
        for address in &addresses {
            if let Err(reason) = loopback_only(address) {
                problems.push(Problem::at(
                    SettingKey::ServerBind,
                    format!(
                        "{} '{}' resolves to {address}, {reason}; trusted mode has no user \
                         authentication beyond a local token and must listen on loopback \
                         (127.0.0.1 or [::1]) only — use {}: network to serve other hosts",
                        SettingKey::ServerBind,
                        self.bind,
                        SettingKey::ServerMode
                    ),
                ));
            }
        }
        Some(SecurityPlan::Trusted {
            bind: *addresses.first()?,
            cors,
        })
    }

    fn network_plan(
        &self,
        bind: Option<Vec<SocketAddr>>,
        cors: CorsPolicy,
        problems: &mut Vec<Problem>,
    ) -> Option<SecurityPlan> {
        let mode = SettingKey::ServerMode;
        let issuer = match &self.oidc_issuer {
            Some(issuer) => match parse_issuer(issuer) {
                Ok(_) => Some(issuer.trim().to_string()),
                Err(message) => {
                    problems.push(Problem::at(
                        SettingKey::OidcIssuer,
                        format!("{}: {message}", SettingKey::OidcIssuer),
                    ));
                    None
                }
            },
            None => {
                problems.push(Problem::at(
                    SettingKey::OidcIssuer,
                    format!(
                        "{mode} is 'network' but {} is not set; network mode authenticates \
                         every user with the configured OIDC issuer",
                        SettingKey::OidcIssuer
                    ),
                ));
                None
            }
        };
        let audience = match &self.oidc_audience {
            Some(audience) => Some(audience.trim().to_string()),
            None => {
                problems.push(Problem::at(
                    SettingKey::OidcAudience,
                    format!(
                        "{mode} is 'network' but {} is not set; without it a token issued for \
                         any other application of the issuer would be accepted",
                        SettingKey::OidcAudience
                    ),
                ));
                None
            }
        };
        if self.tls_termination != TlsTermination::Proxy {
            problems.push(Problem::at(
                SettingKey::TlsTermination,
                format!(
                    "{mode} is 'network' but no TLS policy is configured; set {}: proxy and \
                     list the TLS-terminating proxies in {} (the server does not serve TLS \
                     itself)",
                    SettingKey::TlsTermination,
                    SettingKey::TrustedProxies
                ),
            ));
        }
        let proxies = self
            .trusted_proxies
            .iter()
            .map(|proxy| parse_proxy(proxy))
            .collect::<Result<Vec<_>, _>>();
        let proxy = match proxies {
            Ok(proxies) if proxies.is_empty() => {
                problems.push(Problem::at(
                    SettingKey::TrustedProxies,
                    format!(
                        "{mode} is 'network' but {} is empty; list the addresses of the \
                         proxies that terminate TLS in front of the server",
                        SettingKey::TrustedProxies
                    ),
                ));
                None
            }
            Ok(trusted) => Some(ProxyPolicy { trusted }),
            Err(message) => {
                problems.push(Problem::at(
                    SettingKey::TrustedProxies,
                    format!("{}: {message}", SettingKey::TrustedProxies),
                ));
                None
            }
        };
        let internal_bind = self.internal_bind_address(bind.as_deref(), problems);
        let client = self.client_config(issuer.as_deref(), problems);
        let owner = self.owner_config(problems);
        let bind = *bind?.first()?;
        Some(SecurityPlan::Network(NetworkPlan {
            bind,
            internal_bind: internal_bind?,
            client: client?,
            oidc: OidcSettings::new(issuer?, audience?),
            owner: owner?,
            proxy: proxy?,
            cors,
        }))
    }
}

impl SecuritySettings {
    /// Who owns the installation, `None` when a value is unusable (the
    /// problems are recorded). The claim and the mode are checked even
    /// without a value, so a typo surfaces before the rule is used.
    ///
    /// A `sub` rule in `first_binding` mode is the subject form (KTD2): the
    /// `(iss, sub)` is known without a token, so it binds at start, exactly
    /// like `server.owner_subject`.
    fn owner_config(&self, problems: &mut Vec<Problem>) -> Option<OwnerConfig> {
        let before = problems.len();
        let claim = match self.owner_claim.as_deref().map(str::trim) {
            None => settings::DEFAULT_OWNER_CLAIM.to_string(),
            Some("") => {
                problems.push(Problem::at(
                    SettingKey::OwnerClaim,
                    format!("{} must name a token claim", SettingKey::OwnerClaim),
                ));
                String::new()
            }
            Some(claim) => claim.to_string(),
        };
        let mode = match self.owner_match.as_deref().map(str::trim) {
            None | Some(settings::OWNER_MATCH_FIRST_BINDING) => OwnerMatch::FirstBinding,
            Some(settings::OWNER_MATCH_EVERY_REQUEST) => OwnerMatch::EveryRequest,
            Some(other) => {
                problems.push(Problem::at(
                    SettingKey::OwnerMatch,
                    format!(
                        "{}: unknown owner match mode '{other}'; allowed values are: {}, {}",
                        SettingKey::OwnerMatch,
                        settings::OWNER_MATCH_FIRST_BINDING,
                        settings::OWNER_MATCH_EVERY_REQUEST
                    ),
                ));
                OwnerMatch::FirstBinding
            }
        };
        let subject = self.owner_subject.as_deref().map(str::trim);
        let value = self.owner_value.as_deref().map(str::trim);
        if subject.is_some() && value.is_some() {
            problems.push(Problem::at(
                SettingKey::OwnerValue,
                format!(
                    "{} and {} are both set; configure the owner with one of them",
                    SettingKey::OwnerSubject,
                    SettingKey::OwnerValue
                ),
            ));
        }
        if problems.len() != before {
            return None;
        }
        Some(match (subject, value) {
            (Some(subject), _) => OwnerConfig::Subject(subject.to_string()),
            (None, Some(value))
                if claim == settings::DEFAULT_OWNER_CLAIM && mode == OwnerMatch::FirstBinding =>
            {
                OwnerConfig::Subject(value.to_string())
            }
            (None, Some(value)) => OwnerConfig::Rule(OwnerRule {
                claim,
                value: value.to_string(),
                mode,
            }),
            (None, None) => OwnerConfig::None,
        })
    }

    /// The login configuration the server publishes: `Some(None)` without a
    /// client id, `None` when a value is unusable (the problems are
    /// recorded). Each value was checked on its own while the configuration
    /// was resolved; they are checked again here because `SecuritySettings`
    /// is public and may be built by hand.
    fn client_config(
        &self,
        issuer: Option<&str>,
        problems: &mut Vec<Problem>,
    ) -> Option<Option<OidcClientConfig>> {
        let Some(client_id) = &self.oidc_client_id else {
            let without_id = [
                (
                    SettingKey::OidcClientScopes,
                    !self.oidc_client_scopes.is_empty(),
                ),
                (
                    SettingKey::OidcClientExtraParams,
                    !self.oidc_client_extra_params.is_empty(),
                ),
                (
                    SettingKey::OidcClientRedirectUri,
                    self.oidc_client_redirect_uri.is_some(),
                ),
            ];
            let id = SettingKey::OidcClientId;
            let mut refused = false;
            for (key, set) in without_id {
                if set {
                    refused = true;
                    problems.push(Problem::at(
                        key,
                        format!(
                            "{key} is set, but {id} is not; the login configuration is \
                             published only with a client id — set {id} or remove {key}"
                        ),
                    ));
                }
            }
            return if refused { None } else { Some(None) };
        };
        let before = problems.len();
        let mut scopes = Vec::with_capacity(self.oidc_client_scopes.len());
        for scope in &self.oidc_client_scopes {
            match parse_scope(scope) {
                Ok(scope) => scopes.push(scope),
                Err(message) => problems.push(Problem::at(
                    SettingKey::OidcClientScopes,
                    format!("{}: {message}", SettingKey::OidcClientScopes),
                )),
            }
        }
        let mut extra_params = BTreeMap::new();
        for item in &self.oidc_client_extra_params {
            match parse_extra_param(item) {
                Ok((key, value)) => {
                    extra_params.insert(key, value);
                }
                Err(message) => problems.push(Problem::at(
                    SettingKey::OidcClientExtraParams,
                    format!("{}: {message}", SettingKey::OidcClientExtraParams),
                )),
            }
        }
        let redirect_uri = match &self.oidc_client_redirect_uri {
            Some(uri) => match parse_redirect_uri(uri) {
                Ok(uri) => Some(uri),
                Err(message) => {
                    problems.push(Problem::at(
                        SettingKey::OidcClientRedirectUri,
                        format!("{}: {message}", SettingKey::OidcClientRedirectUri),
                    ));
                    None
                }
            },
            None => None,
        };
        if problems.len() != before {
            return None;
        }
        Some(Some(OidcClientConfig {
            issuer: issuer?.to_string(),
            client_id: client_id.trim().to_string(),
            scopes,
            extra_params,
            redirect_uri,
            gateway_login: None,
        }))
    }

    /// The internal listener's address: `Some(None)` when there is none,
    /// `None` when the value is unusable (the problem is recorded).
    fn internal_bind_address(
        &self,
        public: Option<&[SocketAddr]>,
        problems: &mut Vec<Problem>,
    ) -> Option<Option<SocketAddr>> {
        let Some(text) = &self.internal_bind else {
            return Some(None);
        };
        let key = SettingKey::ServerInternalBind;
        let address = match resolve_bind(text) {
            Ok(addresses) => *addresses.first()?,
            Err(message) => {
                problems.push(Problem::at(key, format!("{key}: {message}")));
                return None;
            }
        };
        let public_port = public
            .and_then(|addresses| addresses.first())
            .map(|a| a.port());
        if address.port() != 0 && public_port == Some(address.port()) {
            problems.push(Problem::at(
                key,
                format!(
                    "{key} must name another port than {}",
                    SettingKey::ServerBind
                ),
            ));
            return None;
        }
        Some(Some(address))
    }
}

/// The security configuration did not hold up; the daemon refuses to start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "the server's security configuration is not usable: {}",
    problems.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
)]
pub struct SecurityConfigError {
    /// Every problem found.
    pub problems: Vec<Problem>,
}

/// What the server will do, after validation.
#[derive(Debug, Clone)]
pub enum SecurityPlan {
    /// Loopback with a random token.
    Trusted {
        /// A loopback address.
        bind: SocketAddr,
        /// Browser origins allowed (usually none).
        cors: CorsPolicy,
    },
    /// OIDC users behind a TLS-terminating proxy.
    Network(NetworkPlan),
}

/// The validated network-mode configuration.
#[derive(Debug, Clone)]
pub struct NetworkPlan {
    /// Where to listen.
    pub bind: SocketAddr,
    /// Where the internal listener (controller, runner and observer routes,
    /// no trusted-proxy check) listens, when there is one.
    pub internal_bind: Option<SocketAddr>,
    /// The trusted issuer and audience.
    pub oidc: OidcSettings,
    /// The login configuration published on `GET /auth/v1/client-config`,
    /// `Some` exactly when `server.oidc.client_id` is set.
    pub client: Option<OidcClientConfig>,
    /// Who owns the installation, as configured.
    pub owner: OwnerConfig,
    /// Which peers may connect.
    pub proxy: ProxyPolicy,
    /// Which browser origins may call.
    pub cors: CorsPolicy,
}

pub use narsor_auth::proxy::ProxyPolicy;

/// The explicit CORS policy. Empty denies: no CORS header is ever sent, so
/// a browser refuses every cross-origin call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CorsPolicy {
    /// Exact origins (`scheme://host[:port]`), never a wildcard.
    pub allowed_origins: Vec<String>,
}

impl CorsPolicy {
    /// Deny every cross-origin request.
    pub fn deny() -> Self {
        Self::default()
    }
}

/// Checks the shape of a bind address: `host:port`.
pub fn parse_bind(text: &str) -> Result<(), String> {
    let text = text.trim();
    let (host, port) = text
        .rsplit_once(':')
        .ok_or_else(|| format!("'{text}' is not host:port (for example 127.0.0.1:7400)"))?;
    if host.is_empty() {
        return Err(format!("'{text}' names no host"));
    }
    port.parse::<u16>()
        .map_err(|_| format!("'{text}' has no valid port number"))?;
    Ok(())
}

/// Resolves a bind address to every socket address it names.
///
/// Resolution, not parsing, is what decides whether a name like `localhost`
/// is loopback: the check has to see what the socket will actually bind.
pub fn resolve_bind(text: &str) -> Result<Vec<SocketAddr>, String> {
    parse_bind(text)?;
    let addresses: Vec<SocketAddr> = text
        .trim()
        .to_socket_addrs()
        .map_err(|error| format!("'{}' does not resolve: {error}", text.trim()))?
        .collect();
    if addresses.is_empty() {
        return Err(format!("'{}' resolves to no address", text.trim()));
    }
    Ok(addresses)
}

/// Whether `address` keeps the socket on this machine: a loopback address,
/// and neither a wildcard nor an IPv4-mapped IPv6 one (a mapped address
/// binds an IPv6 socket whose dual-stack behaviour depends on the host).
fn loopback_only(address: &SocketAddr) -> Result<(), &'static str> {
    let ip = address.ip();
    if ip.is_unspecified() {
        return Err("a wildcard address that listens on every interface");
    }
    if let IpAddr::V6(v6) = ip {
        if v6.to_ipv4_mapped().is_some() {
            return Err("an IPv4-mapped IPv6 address");
        }
    }
    if !ip.is_loopback() {
        return Err("which is not a loopback address");
    }
    Ok(())
}

/// Checks an OIDC issuer URL: HTTPS without query, fragment or user info —
/// or plain HTTP to a loopback host, for a local test issuer only.
pub fn parse_issuer(text: &str) -> Result<Url, String> {
    let url = Url::parse(text.trim()).map_err(|error| format!("'{text}' is not a URL: {error}"))?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err(format!(
            "'{text}' must not carry a query or a fragment (OIDC issuer identifiers never do)"
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("'{text}' must not carry user information"));
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" if is_loopback_host(&url) => Ok(url),
        "http" => Err(format!(
            "'{text}' uses plain HTTP; an issuer must be reached over HTTPS (plain HTTP is \
             accepted only for a loopback test issuer)"
        )),
        other => Err(format!("'{text}' uses the unsupported scheme '{other}'")),
    }
}

/// Whether `url` points at this machine. Used to allow a plain-HTTP issuer
/// (and its JWKS) only where no network can see the traffic.
pub(crate) fn is_loopback_host(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    match bare.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => bare.eq_ignore_ascii_case("localhost"),
    }
}

/// Checks one trusted proxy: an IP address or a CIDR range, never "every
/// address".
pub fn parse_proxy(text: &str) -> Result<IpNet, String> {
    let text = text.trim();
    let range = match text.parse::<IpNet>() {
        Ok(range) => range,
        Err(_) => text
            .parse::<IpAddr>()
            .map(IpNet::from)
            .map_err(|_| format!("'{text}' is neither an IP address nor a CIDR range"))?,
    };
    if range.prefix_len() == 0 {
        return Err(format!(
            "'{text}' trusts every address, which would let any client claim to have \
             arrived over HTTPS"
        ));
    }
    Ok(range)
}

/// Checks one CORS origin and returns its canonical form: `scheme://host`
/// with a port only when it is not the scheme's default. A wildcard is
/// refused on purpose — the API carries bearer credentials.
pub fn parse_origin(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text == "*" || text.eq_ignore_ascii_case("null") {
        return Err(format!(
            "'{text}' is not allowed; list the exact origins that may call the API"
        ));
    }
    let url = Url::parse(text).map_err(|error| format!("'{text}' is not an origin: {error}"))?;
    if !matches!(url.scheme(), "https" | "http") {
        return Err(format!("'{text}' is not an http(s) origin"));
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err(format!(
            "'{text}' is not a bare origin (scheme://host[:port], no path)"
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("'{text}' must not carry user information"));
    }
    Ok(url.origin().ascii_serialization())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trusted(bind: &str) -> SecuritySettings {
        SecuritySettings {
            bind: bind.to_string(),
            ..SecuritySettings::trusted_loopback()
        }
    }

    fn network() -> SecuritySettings {
        SecuritySettings {
            mode: ServerMode::Network,
            bind: "0.0.0.0:8080".to_string(),
            internal_bind: None,
            oidc_issuer: Some("https://issuer.example".to_string()),
            oidc_audience: Some("narsor".to_string()),
            owner_subject: None,
            owner_claim: None,
            owner_value: None,
            owner_match: None,
            tls_termination: TlsTermination::Proxy,
            trusted_proxies: vec!["10.0.0.0/8".to_string()],
            cors_allowed_origins: Vec::new(),
            oidc_client_id: None,
            oidc_client_scopes: Vec::new(),
            oidc_client_extra_params: Vec::new(),
            oidc_client_redirect_uri: None,
        }
    }

    #[test]
    fn trusted_mode_accepts_loopback_and_refuses_everything_else() {
        assert!(trusted("127.0.0.1:0").validate().is_ok());
        assert!(trusted("[::1]:0").validate().is_ok());
        assert!(trusted("localhost:0").validate().is_ok());
        for refused in ["0.0.0.0:0", "[::]:0", "[::ffff:127.0.0.1]:0", "192.0.2.1:0"] {
            let error = trusted(refused).validate().expect_err(refused);
            assert!(error.to_string().contains("loopback"), "{error}");
        }
    }

    #[test]
    fn trusted_mode_refuses_network_only_settings() {
        let settings = SecuritySettings {
            oidc_issuer: Some("https://issuer.example".to_string()),
            ..trusted("127.0.0.1:0")
        };
        let error = settings.validate().expect_err("issuer in trusted mode");
        assert!(error.to_string().contains("server.oidc.issuer"), "{error}");
    }

    #[test]
    fn network_mode_needs_issuer_audience_and_a_tls_policy() {
        assert!(network().validate().is_ok());
        let bare = SecuritySettings {
            oidc_issuer: None,
            oidc_audience: None,
            tls_termination: TlsTermination::None,
            trusted_proxies: Vec::new(),
            ..network()
        };
        let error = bare.validate().expect_err("nothing configured").to_string();
        for named in [
            "server.oidc.issuer",
            "server.oidc.audience",
            "server.tls.termination",
            "server.tls.trusted_proxies",
        ] {
            assert!(error.contains(named), "{named} missing from: {error}");
        }
    }

    #[test]
    fn the_internal_listener_is_network_only_and_needs_its_own_port() {
        // (mode settings, internal bind, Ok(expected) or Err(substring))
        for (settings, internal, expected) in [
            (network(), Some("0.0.0.0:8081"), Ok(Some("0.0.0.0:8081"))),
            (network(), None, Ok(None)),
            (network(), Some("0.0.0.0:8080"), Err("server.internal.bind")),
            (network(), Some("no-port"), Err("server.internal.bind")),
            (
                trusted("127.0.0.1:0"),
                Some("127.0.0.1:8081"),
                Err("server.internal.bind"),
            ),
        ] {
            let settings = SecuritySettings {
                internal_bind: internal.map(str::to_string),
                ..settings
            };
            match (settings.validate(), expected) {
                (Ok(SecurityPlan::Network(plan)), Ok(want)) => {
                    assert_eq!(plan.internal_bind, want.map(|a: &str| a.parse().unwrap()))
                }
                (Err(error), Err(named)) => {
                    assert!(error.to_string().contains(named), "{error}")
                }
                (other, want) => panic!("{internal:?}: {other:?}, expected {want:?}"),
            }
        }
    }

    #[test]
    fn the_owner_settings_give_one_owner_configuration() {
        let owner = |subject: Option<&str>,
                     claim: Option<&str>,
                     value: Option<&str>,
                     mode: Option<&str>| {
            SecuritySettings {
                owner_subject: subject.map(str::to_string),
                owner_claim: claim.map(str::to_string),
                owner_value: value.map(str::to_string),
                owner_match: mode.map(str::to_string),
                ..network()
            }
            .validate()
        };
        let rule = |claim: &str, value: &str, mode| {
            OwnerConfig::Rule(OwnerRule {
                claim: claim.to_string(),
                value: value.to_string(),
                mode,
            })
        };
        // (subject, claim, value, match, Ok(owner) or Err(named keys))
        for (subject, claim, value, mode, expected) in [
            (None, None, None, None, Ok(OwnerConfig::None)),
            (
                None,
                Some("email"),
                Some("a@x"),
                None,
                Ok(rule("email", "a@x", OwnerMatch::FirstBinding)),
            ),
            (
                None,
                Some("email"),
                Some("a@x"),
                Some("every_request"),
                Ok(rule("email", "a@x", OwnerMatch::EveryRequest)),
            ),
            // KTD2: a `sub` rule in first-binding mode is `owner_subject`.
            (
                None,
                Some("sub"),
                Some("abc"),
                Some("first_binding"),
                Ok(OwnerConfig::Subject("abc".to_string())),
            ),
            (
                Some("abc"),
                None,
                None,
                None,
                Ok(OwnerConfig::Subject("abc".to_string())),
            ),
            (
                Some("abc"),
                None,
                Some("abc"),
                None,
                Err(&["server.owner_subject", "server.owner_value"][..]),
            ),
            // Checked even without a value.
            (
                None,
                None,
                None,
                Some("sometimes"),
                Err(&["server.owner_match", "first_binding, every_request"][..]),
            ),
            (
                None,
                Some(" "),
                None,
                None,
                Err(&["server.owner_claim"][..]),
            ),
        ] {
            match (owner(subject, claim, value, mode), expected) {
                (Ok(SecurityPlan::Network(plan)), Ok(want)) => assert_eq!(plan.owner, want),
                (Err(error), Err(named)) => {
                    let error = error.to_string();
                    for name in named {
                        assert!(error.contains(name), "{name} missing from: {error}");
                    }
                }
                (other, want) => panic!("{value:?}/{mode:?}: {other:?}, expected {want:?}"),
            }
        }
    }

    #[test]
    fn trusted_mode_refuses_an_owner_rule_but_not_the_defaults() {
        let defaults = SecuritySettings {
            owner_claim: Some("sub".to_string()),
            owner_match: Some("first_binding".to_string()),
            ..trusted("127.0.0.1:0")
        };
        assert!(defaults.validate().is_ok());
        let ruled = SecuritySettings {
            owner_value: Some("a@x".to_string()),
            ..defaults
        };
        let error = ruled.validate().expect_err("an owner rule in trusted mode");
        assert!(error.to_string().contains("server.owner_value"), "{error}");
    }

    #[test]
    fn issuers_must_be_https_unless_loopback() {
        assert!(parse_issuer("https://issuer.example/realms/a").is_ok());
        assert!(parse_issuer("http://127.0.0.1:8080").is_ok());
        assert!(parse_issuer("http://issuer.example").is_err());
        assert!(parse_issuer("https://issuer.example/?a=b").is_err());
        assert!(parse_issuer("https://issuer.example/#frag").is_err());
    }

    #[test]
    fn proxies_and_origins_are_explicit() {
        assert!(parse_proxy("10.1.2.3").is_ok());
        assert!(parse_proxy("10.0.0.0/8").is_ok());
        assert!(parse_proxy("0.0.0.0/0").is_err());
        assert!(parse_proxy("proxy.example").is_err());
        assert_eq!(
            parse_origin("https://app.example").unwrap(),
            "https://app.example"
        );
        assert!(parse_origin("*").is_err());
        assert!(parse_origin("https://app.example/path").is_err());

        let policy = ProxyPolicy {
            trusted: vec![parse_proxy("10.0.0.0/8").unwrap()],
        };
        assert!(policy.allows("10.9.9.9".parse().unwrap()));
        assert!(policy.allows("::ffff:10.9.9.9".parse().unwrap()));
        assert!(!policy.allows("192.0.2.1".parse().unwrap()));
    }
}
