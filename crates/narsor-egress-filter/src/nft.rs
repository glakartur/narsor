//! The nftables ruleset of `egress-init`.
//!
//! For every UID except the filter's, IPv4 DNS (UDP and TCP port 53) goes to
//! the filter's resolver and other TCP that does not stay on loopback goes
//! to the filter's TCP port; every other IPv4 packet that leaves the Pod is
//! dropped. All IPv6 output except loopback is dropped for every UID. The
//! nat hook runs before the filter hook, so redirected traffic leaves
//! through `lo` and passes the drop.

/// The ruleset for a Pod whose filter runs as the numeric Linux user
/// `filter_user` and listens on
/// `tcp_port` (redirected TCP) and `dns_port` (redirected DNS).
pub fn ruleset(filter_user: u32, tcp_port: u16, dns_port: u16) -> String {
    format!(
        "\
# Replace an earlier copy of the tables, so that a second run is harmless.
table ip narsor_egress
delete table ip narsor_egress
table ip6 narsor_egress
delete table ip6 narsor_egress

table ip narsor_egress {{
\tchain redirect_output {{
\t\ttype nat hook output priority dstnat; policy accept;
\t\t# DNS first: a redirect ends the chain.
\t\tmeta skuid != {filter_user} udp dport 53 redirect to :{dns_port}
\t\tmeta skuid != {filter_user} tcp dport 53 redirect to :{dns_port}
\t\tmeta skuid != {filter_user} oifname != \"lo\" meta l4proto tcp redirect to :{tcp_port}
\t}}

\tchain filter_output {{
\t\ttype filter hook output priority filter; policy accept;
\t\t# Redirected traffic already leaves through lo; the rest of the task's
\t\t# IPv4 egress (other UDP, QUIC, ICMP, other protocols) is dropped.
\t\tmeta skuid != {filter_user} oifname != \"lo\" drop
\t}}
}}

table ip6 narsor_egress {{
\tchain filter_output {{
\t\ttype filter hook output priority filter; policy accept;
\t\toifname != \"lo\" drop
\t}}
}}
"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered() -> String {
        ruleset(65532, 15001, 15053)
    }

    fn position(text: &str, needle: &str) -> usize {
        text.find(needle)
            .unwrap_or_else(|| panic!("the ruleset has no '{needle}':\n{text}"))
    }

    /// The text of the `ip6` table, or of the `ip` table without it.
    fn table<'a>(text: &'a str, family: &str) -> &'a str {
        let start = position(text, &format!("table {family} narsor_egress {{"));
        let rest = &text[start..];
        let end = rest.find("\n}").map_or(rest.len(), |end| end + 2);
        &rest[..end]
    }

    #[test]
    fn the_ruleset_drops_all_non_loopback_output_and_all_ipv6_for_the_task() {
        let text = rendered();
        let ip = table(&text, "ip");
        let ip6 = table(&text, "ip6");

        assert!(ip.contains("type filter hook output"), "{ip}");
        assert!(
            ip.contains("meta skuid != 65532 oifname != \"lo\" drop"),
            "{ip}"
        );
        assert!(ip6.contains("type filter hook output"), "{ip6}");
        assert!(ip6.contains("\t\toifname != \"lo\" drop\n"), "{ip6}");
        assert!(
            !ip6.contains("skuid"),
            "ipv6 is dropped for every UID: {ip6}"
        );
    }

    #[test]
    fn the_ruleset_redirects_dns_before_tcp_except_for_the_filter_user() {
        let text = rendered();
        let ip = table(&text, "ip");
        let redirects: Vec<&str> = ip
            .lines()
            .filter(|line| line.contains("redirect to"))
            .collect();

        assert!(ip.contains("type nat hook output"), "{ip}");
        assert_eq!(redirects.len(), 3, "{ip}");
        assert!(
            redirects
                .iter()
                .all(|line| line.contains("meta skuid != 65532")),
            "{ip}"
        );
        assert!(
            redirects[0].contains("udp dport 53 redirect to :15053"),
            "{ip}"
        );
        assert!(
            redirects[1].contains("tcp dport 53 redirect to :15053"),
            "{ip}"
        );
        assert!(
            redirects[2].contains("oifname != \"lo\" meta l4proto tcp redirect to :15001"),
            "{ip}"
        );
    }
}
