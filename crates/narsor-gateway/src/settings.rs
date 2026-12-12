//! The gateway's command line (every flag also `NARSOR_GATEWAY_<NAME>`) and
//! its checked form.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Duration;

use clap::Parser;
use ipnet::IpNet;
use narsor_auth::proxy::ProxyPolicy;
use narsor_protocol::api::OidcClientConfig;
use narsor_shared::config::duration::parse_duration;
use narsor_shared::config::{
    parse_extra_param, parse_issuer, parse_proxy, parse_redirect_uri, parse_scope,
};

use crate::decision::Timing;

/// The private address ranges: the default trusted proxies.
pub const PRIVATE_RANGES: &str = "10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,fc00::/7";

/// `narsor-gateway`'s command line.
#[derive(Debug, Clone, Parser)]
#[command(name = "narsor-gateway", version = narsor_protocol::VERSION, about = "Routes /u/<user>/… to the user's Narsor instance and lets idle instances sleep")]
pub struct Args {
    /// How a request names its instance: `host` (`<user>.<base-domain>`,
    /// one origin per user) or `path` (`/u/<user>/…`, one origin shared by
    /// every user: only for a single user or users who trust each other).
    #[arg(long, env = "NARSOR_GATEWAY_ROUTE_MODE", default_value = "host", value_parser = ["host", "path"])]
    pub route_mode: String,
    /// The domain below which every user has a host (`--route-mode host`).
    #[arg(long, env = "NARSOR_GATEWAY_BASE_DOMAIN")]
    pub base_domain: Option<String>,
    /// Address to listen on.
    #[arg(long, env = "NARSOR_GATEWAY_BIND", default_value = "0.0.0.0:8080")]
    pub bind: String,
    /// The gateway's namespace (default: the Pod's own).
    #[arg(long, env = "NARSOR_GATEWAY_NAMESPACE")]
    pub namespace: Option<String>,
    /// The ConfigMap that maps users to instance namespaces.
    #[arg(
        long,
        env = "NARSOR_GATEWAY_INSTANCES_CONFIGMAP",
        default_value = "narsor-instances"
    )]
    pub instances_configmap: String,
    /// The OIDC issuer the instances trust.
    #[arg(long, env = "NARSOR_GATEWAY_OIDC_ISSUER")]
    pub oidc_issuer: String,
    /// The audience every token must name.
    #[arg(long, env = "NARSOR_GATEWAY_OIDC_AUDIENCE")]
    pub oidc_audience: String,
    /// The public login client id, answered on `/auth/v1/client-config`
    /// while an instance sleeps.
    #[arg(long, env = "NARSOR_GATEWAY_OIDC_CLIENT_ID")]
    pub oidc_client_id: Option<String>,
    /// The scopes a login asks for, comma-separated.
    #[arg(long, env = "NARSOR_GATEWAY_OIDC_CLIENT_SCOPES", value_delimiter = ',')]
    pub oidc_client_scopes: Vec<String>,
    /// Extra authorization parameters, `k=v,…`.
    #[arg(
        long,
        env = "NARSOR_GATEWAY_OIDC_CLIENT_EXTRA_PARAMS",
        value_delimiter = ','
    )]
    pub oidc_client_extra_params: Vec<String>,
    /// The fixed loopback redirect URI a provider needs, if any.
    #[arg(long, env = "NARSOR_GATEWAY_OIDC_CLIENT_REDIRECT_URI")]
    pub oidc_client_redirect_uri: Option<String>,
    /// Peers allowed to connect (the ingress controller), CIDRs.
    #[arg(long, env = "NARSOR_GATEWAY_TRUSTED_PROXIES", value_delimiter = ',', default_value = PRIVATE_RANGES)]
    pub trusted_proxies: Vec<String>,
    /// No client request for this long before an instance may sleep.
    #[arg(long, env = "NARSOR_GATEWAY_IDLE_PERIOD", default_value = "15m")]
    pub idle_period: String,
    /// An instance sleeps only when its next timer is further away.
    #[arg(long, env = "NARSOR_GATEWAY_MIN_SLEEP_WINDOW", default_value = "10m")]
    pub min_sleep_window: String,
    /// A sleeping instance wakes this long before its next timer.
    #[arg(long, env = "NARSOR_GATEWAY_START_MARGIN", default_value = "2m")]
    pub start_margin: String,
    /// How long a request waits for a waking instance.
    #[arg(long, env = "NARSOR_GATEWAY_WAKE_WAIT", default_value = "60s")]
    pub wake_wait: String,
    /// The `Retry-After` of a `503 instance_waking`.
    #[arg(long, env = "NARSOR_GATEWAY_RETRY_AFTER", default_value = "5s")]
    pub retry_after: String,
    /// How often the instances are checked.
    #[arg(long, env = "NARSOR_GATEWAY_POLL_INTERVAL", default_value = "30s")]
    pub poll_interval: String,
    /// `false`: only proxy, never scale an instance.
    #[arg(long, env = "NARSOR_GATEWAY_SLEEP", default_value_t = true, action = clap::ArgAction::Set)]
    pub sleep: bool,
    /// The instance server's public port.
    #[arg(long, env = "NARSOR_GATEWAY_PUBLIC_PORT", default_value_t = 8080)]
    pub public_port: u16,
    /// The instance server's internal port.
    #[arg(long, env = "NARSOR_GATEWAY_INTERNAL_PORT", default_value_t = 8081)]
    pub internal_port: u16,
    /// The instance server's URL; `{namespace}` and `{port}` are replaced.
    #[arg(
        long,
        env = "NARSOR_GATEWAY_UPSTREAM_TEMPLATE",
        default_value = "http://narsor-server.{namespace}.svc:{port}",
        hide = true
    )]
    pub upstream_template: String,
}

/// How a request names its instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Routing {
    /// `<user>.<base_domain>`: one origin per user.
    Host { base_domain: String },
    /// `/u/<user>/…`: one origin for every user.
    Path,
}

/// The checked settings.
#[derive(Debug, Clone)]
pub struct GatewaySettings {
    pub routing: Routing,
    pub bind: SocketAddr,
    pub namespace: Option<String>,
    pub instances_configmap: String,
    pub oidc_issuer: String,
    pub oidc_audience: String,
    /// What `/auth/v1/client-config` answers while an instance sleeps;
    /// `None` without a client id (then `404`, as the server does).
    pub client_config: Option<OidcClientConfig>,
    pub proxy: ProxyPolicy,
    pub timing: Timing,
    pub wake_wait: Duration,
    pub retry_after: Duration,
    pub poll_interval: Duration,
    pub sleep: bool,
    pub public_port: u16,
    pub internal_port: u16,
    pub upstream_template: String,
}

impl GatewaySettings {
    /// Checks `args`; every problem is named.
    pub fn from_args(args: Args) -> Result<Self, Vec<String>> {
        let mut problems = Vec::new();
        let mut check = |what: &str, result: Result<(), String>| {
            if let Err(message) = result {
                problems.push(format!("{what}: {message}"));
            }
        };
        let bind = args.bind.trim().parse::<SocketAddr>();
        check(
            "--bind",
            bind.as_ref()
                .map(|_| ())
                .map_err(|e| format!("'{}': {e}", args.bind)),
        );
        check("--oidc-issuer", parse_issuer(&args.oidc_issuer).map(|_| ()));
        if args.oidc_audience.trim().is_empty() {
            check("--oidc-audience", Err("must not be empty".to_string()));
        }
        let mut trusted: Vec<IpNet> = Vec::new();
        for item in &args.trusted_proxies {
            match parse_proxy(item) {
                Ok(range) => trusted.push(range),
                Err(message) => check("--trusted-proxies", Err(message)),
            }
        }
        if trusted.is_empty() {
            check("--trusted-proxies", Err("names no proxy".to_string()));
        }
        let mut duration = |flag: &str, text: &str| match parse_duration(text) {
            Ok(secs) => Duration::from_secs(secs),
            Err(error) => {
                check(flag, Err(error.to_string()));
                Duration::ZERO
            }
        };
        let idle_period = duration("--idle-period", &args.idle_period);
        let min_sleep_window = duration("--min-sleep-window", &args.min_sleep_window);
        let start_margin = duration("--start-margin", &args.start_margin);
        let wake_wait = duration("--wake-wait", &args.wake_wait);
        let retry_after = duration("--retry-after", &args.retry_after);
        let poll_interval = duration("--poll-interval", &args.poll_interval);
        if poll_interval.is_zero() {
            check("--poll-interval", Err("must be longer than 0s".to_string()));
        }
        let template = &args.upstream_template;
        if !(template.starts_with("http://") || template.starts_with("https://"))
            || !template.contains("{port}")
        {
            check(
                "--upstream-template",
                Err("must be an http(s) URL with {port}".to_string()),
            );
        }
        if retry_after < Duration::from_secs(1) {
            check("--retry-after", Err("must be at least 1s".to_string()));
        }
        let routing = match args.route_mode.as_str() {
            "path" => Some(Routing::Path),
            _ => match args
                .base_domain
                .as_deref()
                .map(|domain| domain.trim().trim_end_matches('.').to_ascii_lowercase())
            {
                Some(domain)
                    if !domain.is_empty()
                        && domain.split('.').all(narsor_shared::dns_name::is_dns_label) =>
                {
                    Some(Routing::Host {
                        base_domain: domain,
                    })
                }
                _ => {
                    check(
                        "--base-domain",
                        Err(
                            "--route-mode host needs a DNS name (for example narsor.example.com)"
                                .to_string(),
                        ),
                    );
                    None
                }
            },
        };
        let client_config = client_config(&args, &mut problems);
        if !problems.is_empty() {
            return Err(problems);
        }
        let chrono = |duration: Duration| {
            chrono::Duration::from_std(duration).unwrap_or(chrono::Duration::MAX)
        };
        Ok(Self {
            routing: routing.expect("checked"),
            bind: bind.expect("checked"),
            namespace: args
                .namespace
                .filter(|namespace| !namespace.trim().is_empty()),
            instances_configmap: args.instances_configmap,
            oidc_issuer: args.oidc_issuer.trim().to_string(),
            oidc_audience: args.oidc_audience.trim().to_string(),
            client_config,
            proxy: ProxyPolicy { trusted },
            timing: Timing {
                idle_period: chrono(idle_period),
                min_sleep_window: chrono(min_sleep_window),
                start_margin: chrono(start_margin),
            },
            wake_wait,
            retry_after,
            poll_interval,
            sleep: args.sleep,
            public_port: args.public_port,
            internal_port: args.internal_port,
            upstream_template: args.upstream_template,
        })
    }
}

/// The login configuration, checked as the server checks it: `None` without
/// a client id, and then no other client value may be set.
fn client_config(args: &Args, problems: &mut Vec<String>) -> Option<OidcClientConfig> {
    let Some(client_id) = args
        .oidc_client_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        if !args.oidc_client_scopes.is_empty()
            || !args.oidc_client_extra_params.is_empty()
            || args.oidc_client_redirect_uri.is_some()
        {
            problems.push(
                "--oidc-client-scopes, --oidc-client-extra-params and \
                 --oidc-client-redirect-uri need --oidc-client-id"
                    .to_string(),
            );
        }
        return None;
    };
    let mut scopes = Vec::new();
    for scope in &args.oidc_client_scopes {
        match parse_scope(scope) {
            Ok(scope) => scopes.push(scope),
            Err(message) => problems.push(format!("--oidc-client-scopes: {message}")),
        }
    }
    let mut extra_params = BTreeMap::new();
    for item in &args.oidc_client_extra_params {
        match parse_extra_param(item) {
            Ok((key, value)) => {
                extra_params.insert(key, value);
            }
            Err(message) => problems.push(format!("--oidc-client-extra-params: {message}")),
        }
    }
    let redirect_uri = match &args.oidc_client_redirect_uri {
        Some(uri) => match parse_redirect_uri(uri) {
            Ok(uri) => Some(uri),
            Err(message) => {
                problems.push(format!("--oidc-client-redirect-uri: {message}"));
                None
            }
        },
        None => None,
    };
    Some(OidcClientConfig {
        issuer: args.oidc_issuer.trim().to_string(),
        client_id: client_id.to_string(),
        scopes,
        extra_params,
        redirect_uri,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(extra: &[&str]) -> Args {
        let mut argv = vec![
            "narsor-gateway",
            "--oidc-issuer",
            "https://issuer.example",
            "--oidc-audience",
            "narsor",
            "--base-domain",
            "narsor.example",
        ];
        argv.extend_from_slice(extra);
        Args::try_parse_from(argv).expect("the arguments parse")
    }

    #[test]
    fn defaults_follow_the_platform_values() {
        let settings = GatewaySettings::from_args(args(&[])).expect("valid");
        assert_eq!(settings.timing, Timing::default());
        assert_eq!(settings.wake_wait, Duration::from_secs(60));
        assert_eq!(settings.retry_after, Duration::from_secs(5));
        assert_eq!(settings.proxy.trusted.len(), 4);
        assert!(settings.sleep);
        assert!(settings.client_config.is_none());
        let off = GatewaySettings::from_args(args(&["--sleep=false"])).expect("valid");
        assert!(!off.sleep);
    }

    #[test]
    fn args_reject_a_wildcard_trusted_proxy() {
        let problems = GatewaySettings::from_args(args(&["--trusted-proxies", "0.0.0.0/0"]))
            .expect_err("a wildcard proxy is refused");
        assert!(
            problems.iter().any(|p| p.contains("0.0.0.0/0")),
            "{problems:?}"
        );
    }

    #[test]
    fn the_client_config_has_the_servers_shape() {
        let settings = GatewaySettings::from_args(args(&[
            "--oidc-client-id",
            "narsor-cli",
            "--oidc-client-scopes",
            "openid,offline_access",
            "--oidc-client-extra-params",
            "audience=narsor",
        ]))
        .expect("valid");
        let config = serde_json::to_value(settings.client_config.unwrap()).unwrap();
        assert_eq!(
            config,
            serde_json::json!({
                "issuer": "https://issuer.example",
                "client_id": "narsor-cli",
                "scopes": ["openid", "offline_access"],
                "extra_params": {"audience": "narsor"},
            })
        );
        let problems = GatewaySettings::from_args(args(&["--oidc-client-scopes", "openid"]))
            .expect_err("scopes without a client id");
        assert!(
            problems.iter().any(|p| p.contains("client")),
            "{problems:?}"
        );
    }

    #[test]
    fn routing_defaults_to_one_host_per_user() {
        let settings = GatewaySettings::from_args(args(&[])).expect("valid");
        assert_eq!(
            settings.routing,
            Routing::Host {
                base_domain: "narsor.example".to_string()
            }
        );
        let path = GatewaySettings::from_args(args(&["--route-mode", "path"])).expect("valid");
        assert_eq!(path.routing, Routing::Path);
        let no_domain = Args::try_parse_from([
            "narsor-gateway",
            "--oidc-issuer",
            "https://issuer.example",
            "--oidc-audience",
            "narsor",
        ])
        .unwrap();
        let problems = GatewaySettings::from_args(no_domain).expect_err("host mode needs a domain");
        assert!(
            problems.iter().any(|p| p.contains("--base-domain")),
            "{problems:?}"
        );
        let zero = GatewaySettings::from_args(args(&["--retry-after", "0s"])).expect_err("0s");
        assert!(zero.iter().any(|p| p.contains("--retry-after")), "{zero:?}");
    }
}
