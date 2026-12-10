//! The TLS-termination rule: only trusted proxies may connect, and only for
//! requests every proxy hop says arrived over HTTPS.

use std::net::IpAddr;

use ipnet::IpNet;

/// The header a TLS-terminating proxy sets to the client's scheme.
pub const FORWARDED_PROTO: &str = "x-forwarded-proto";

/// The TLS-termination policy: only these peers, and only for requests the
/// proxy says arrived over HTTPS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyPolicy {
    /// Address ranges of the proxies.
    pub trusted: Vec<IpNet>,
}

impl ProxyPolicy {
    /// Whether a connection from `peer` comes from a trusted proxy. An
    /// IPv4-mapped IPv6 peer is judged as the IPv4 address it carries, so a
    /// dual-stack socket cannot dodge an IPv4 range.
    pub fn allows(&self, peer: IpAddr) -> bool {
        let peer = canonical(peer);
        self.trusted.iter().any(|range| range.contains(&peer))
    }
}

/// Whether the request arrived over HTTPS at every hop: true only when
/// every comma-separated entry of `X-Forwarded-Proto` is `https`.
///
/// A chain of proxies lists one scheme per hop, and a proxy that appends
/// lets the client forge the leading entries. Only a list in which every
/// hop is https cannot have been downgraded anywhere.
pub fn forwarded_https(headers: &http::HeaderMap) -> bool {
    headers
        .get(FORWARDED_PROTO)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .all(|scheme| scheme.trim().eq_ignore_ascii_case("https"))
        })
}

fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_all_https_chain_counts_as_https() {
        let cases = [
            (Some("https"), true),
            (Some("HTTPS, https"), true),
            (Some("http, https"), false),
            (Some("http"), false),
            (None, false),
        ];
        for (value, expected) in cases {
            let mut headers = http::HeaderMap::new();
            if let Some(value) = value {
                headers.insert(FORWARDED_PROTO, value.parse().unwrap());
            }
            assert_eq!(forwarded_https(&headers), expected, "{value:?}");
        }
    }
}
