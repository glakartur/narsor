//! `narsor-egress-filter run`: the `egress-filter` sidecar.
//!
//! Wires the inputs to the network: the transparent TCP input on
//! `127.0.0.1:15001`, the resolver on `127.0.0.1:15053` (UDP and TCP), the
//! allowlist file poll and the reporter. The filter's own traffic (upstream
//! DNS, allowed connections, reports) leaves directly, because the nftables
//! rules exempt the filter's UID.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use narsor_model::domain::task_egress::{
    EgressServerEndpoint, ALLOWLIST_FILE_ENV, CONTROL_PLANE_URL_ENV, DEFAULT_ALLOWLIST_FILE,
    DEFAULT_REPORTER_CREDENTIAL_FILE, EGRESS_FILTER_DNS_PORT, EGRESS_FILTER_TCP_PORT,
    REPORTER_CREDENTIAL_FILE_ENV, TASK_ID_ENV,
};
use tokio::net::{TcpListener, UdpSocket};

use crate::allowlist_file::{AllowlistFile, CurrentAllowlist};
use crate::dns::{Lookup, NetworkUpstream, ResolvConf, Resolver, RESOLV_CONF};
use crate::filter::Filter;
use crate::report::{HttpReportSender, Reporter};
use crate::transparent::{TcpConnector, Transparent};

/// Runs the sidecar until the Pod stops it. Returns the process exit code:
/// 0 after SIGTERM, 1 when the sidecar cannot start.
pub fn run() -> i32 {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("narsor-egress-filter run: the async runtime cannot start: {error}");
            return 1;
        }
    };
    match runtime.block_on(serve()) {
        Ok(()) => 0,
        Err(reason) => {
            tracing::error!("the egress filter cannot start: {reason}");
            1
        }
    }
}

async fn serve() -> Result<(), String> {
    let task = std::env::var(TASK_ID_ENV).unwrap_or_else(|_| "unknown".to_string());
    let control_plane_url = std::env::var(CONTROL_PLANE_URL_ENV)
        .map_err(|_| format!("{CONTROL_PLANE_URL_ENV} is not set"))?;
    let server = server_of(&control_plane_url)?;
    let allowlist_file = path_from_env(ALLOWLIST_FILE_ENV, DEFAULT_ALLOWLIST_FILE);
    let credential_file = path_from_env(
        REPORTER_CREDENTIAL_FILE_ENV,
        DEFAULT_REPORTER_CREDENTIAL_FILE,
    );
    let conf = ResolvConf::read(RESOLV_CONF)
        .map_err(|error| format!("{RESOLV_CONF} cannot be read: {error}"))?;
    let nameserver = conf
        .nameserver
        .ok_or_else(|| format!("{RESOLV_CONF} names no IPv4 nameserver"))?;

    let upstream = Arc::new(NetworkUpstream::new(SocketAddr::from((nameserver, 53))));
    let lookup = Arc::new(Lookup::new(upstream.clone(), conf.clone()));
    let current = Arc::new(CurrentAllowlist::new(server));
    let mut file = AllowlistFile::new(allowlist_file, Arc::clone(&current));
    file.poll();
    let reporter = Arc::new(Reporter::default());
    let client = reqwest::Client::builder()
        .dns_resolver(Arc::new(LookupResolver(Arc::clone(&lookup))))
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|error| format!("the HTTP client cannot start: {error}"))?;
    let sender = HttpReportSender::new(client, &control_plane_url, credential_file);
    let filter = Arc::new(Filter::new(current, Arc::clone(&reporter)));
    let resolver = Arc::new(Resolver::new(Arc::clone(&filter), upstream, &conf));
    let transparent = Arc::new(Transparent::new(filter, lookup, Arc::new(TcpConnector)));

    let tcp = bind_tcp(EGRESS_FILTER_TCP_PORT).await?;
    let dns_udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, EGRESS_FILTER_DNS_PORT))
        .await
        .map_err(|error| format!("UDP port {EGRESS_FILTER_DNS_PORT} cannot be bound: {error}"))?;
    let dns_tcp = bind_tcp(EGRESS_FILTER_DNS_PORT).await?;

    tokio::spawn(file.watch());
    tokio::spawn(reporter.run(Arc::new(sender)));
    tokio::spawn(transparent.serve(tcp));
    tokio::spawn(Arc::clone(&resolver).serve_udp(dns_udp));
    tokio::spawn(resolver.serve_tcp(dns_tcp));
    tracing::info!(%task, nameserver = %nameserver, "the egress filter is running");

    stopped().await;
    tracing::info!(%task, "the egress filter stops");
    Ok(())
}

/// `narsor-egress-filter ready`, the startup probe of the sidecar: 0 when
/// the listeners are bound, else 1. The kubelet starts the next container
/// only after this passes, so no task code runs before the filter listens.
///
/// It connects to the resolver's TCP port only. [`serve`] binds that port
/// last, so it is bound only when the other listeners are bound too. A
/// connection to the transparent TCP port would count as a blocked attempt.
pub fn ready() -> i32 {
    ready_at(SocketAddr::from((
        Ipv4Addr::LOCALHOST,
        EGRESS_FILTER_DNS_PORT,
    )))
}

fn ready_at(address: SocketAddr) -> i32 {
    match std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_secs(1)) {
        Ok(_) => 0,
        Err(error) => {
            eprintln!("narsor-egress-filter ready: {address} does not accept connections: {error}");
            1
        }
    }
}

/// The Narsor server's host and port from the control-plane URL.
fn server_of(control_plane_url: &str) -> Result<EgressServerEndpoint, String> {
    let url = reqwest::Url::parse(control_plane_url)
        .map_err(|error| format!("{CONTROL_PLANE_URL_ENV} is not a URL: {error}"))?;
    let host = url
        .host_str()
        .ok_or_else(|| format!("{CONTROL_PLANE_URL_ENV} has no host"))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| format!("{CONTROL_PLANE_URL_ENV} has no port"))?;
    Ok(EgressServerEndpoint {
        host: host.to_string(),
        port,
    })
}

fn path_from_env(name: &str, default: &str) -> PathBuf {
    PathBuf::from(std::env::var(name).unwrap_or_else(|_| default.to_string()))
}

async fn bind_tcp(port: u16) -> Result<TcpListener, String> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|error| format!("TCP port {port} cannot be bound: {error}"))
}

/// Resolves when the Pod asks the sidecar to stop (SIGTERM) or on Ctrl-C.
async fn stopped() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// Lets the HTTP client of the reports resolve names as the filter does,
/// with the search list of the Pod.
struct LookupResolver(Arc<Lookup>);

impl reqwest::dns::Resolve for LookupResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let lookup = Arc::clone(&self.0);
        let name = name.as_str().to_string();
        Box::pin(async move {
            let ips = lookup.resolve(&name).await?;
            let addresses: reqwest::dns::Addrs =
                Box::new(ips.into_iter().map(|ip| SocketAddr::from((ip, 0))));
            Ok(addresses)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_startup_probe_passes_only_while_the_listener_is_bound() {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();

        assert_eq!(ready_at(address), 0);
        drop(listener);
        assert_eq!(ready_at(address), 1);
    }
}
