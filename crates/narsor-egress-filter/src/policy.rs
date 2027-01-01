//! The policy core: one decision for one attempt of the task.
//!
//! The module does no I/O. An input (today the transparent one, later
//! perhaps an explicit proxy) builds an [`Attempt`], asks [`decide`] and
//! carries out the [`Decision`].

use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Instant;

use narsor_model::domain::task_egress::{
    Allowlist, EgressCheckKind, EgressEntry, TaskEgressAllowlistFile,
};

use crate::resolved::ResolvedTable;

/// What the task tried to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attempt {
    /// A DNS query for `name`.
    Dns { name: String },
    /// A TLS connection with the server name `sni` to `port`. `original` is
    /// the destination that the task sent, when the input knows one.
    Tls {
        sni: String,
        port: u16,
        original: Option<SocketAddrV4>,
    },
    /// A plain HTTP request with the `Host` name `host` to `port`.
    /// `original` as for [`Attempt::Tls`].
    Http {
        host: String,
        port: u16,
        original: Option<SocketAddrV4>,
    },
    /// A TLS connection or HTTP request whose server name the filter cannot
    /// read: a ClientHello without a server name, or one that is malformed
    /// or does not end within the read limits, or an HTTP request head that
    /// does not end or that the filter refuses. `kind` is the check
    /// ([`EgressCheckKind::Tls`] or [`EgressCheckKind::Http`]). Only a CIDR
    /// entry allows it.
    Unnamed {
        kind: EgressCheckKind,
        original: SocketAddrV4,
    },
    /// Any other TCP connection, to the destination that the task sent.
    Tcp { original: SocketAddrV4 },
}

/// The verdict on one attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow {
        target: Target,
    },
    /// Refuse the attempt; `kind` is the check that refused it.
    Block {
        kind: EgressCheckKind,
    },
}

/// Where an allowed attempt goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Forward the query to the upstream resolver.
    Query { name: String },
    /// Connect to an address that the filter resolves itself for `host`,
    /// never to the destination that the task sent.
    Name { host: String, port: u16 },
    /// Connect to this address: a destination that a CIDR entry allows, or
    /// an IP that the filter resolved for a listed host.
    Address(SocketAddrV4),
}

/// The allowlist that the filter applies for `file`: its entries and the
/// Narsor server's host and port, which the task can always reach.
pub fn allowlist_of(file: &TaskEgressAllowlistFile) -> Allowlist {
    let server = &file.server;
    let ports = Some(vec![u32::from(server.port)]);
    let server_entry = match server.host.parse::<Ipv4Addr>() {
        Ok(ip) => EgressEntry::Cidr {
            cidr: format!("{ip}/32"),
            ports,
        },
        Err(_) => EgressEntry::Host {
            host: server.host.to_ascii_lowercase(),
            ports,
        },
    };
    Allowlist::new(file.entries.iter().chain(std::iter::once(&server_entry)))
}

/// Decides `attempt` against `allowlist` and the names that the filter has
/// resolved (`resolved`) at `now`.
pub fn decide(
    attempt: &Attempt,
    allowlist: &Allowlist,
    resolved: &ResolvedTable,
    now: Instant,
) -> Decision {
    match attempt {
        Attempt::Dns { name } => {
            if allowlist.listed_ports(name).is_empty() {
                block(EgressCheckKind::Dns)
            } else {
                allow(Target::Query { name: name.clone() })
            }
        }
        Attempt::Tls {
            sni: name,
            port,
            original,
        }
        | Attempt::Http {
            host: name,
            port,
            original,
        } => {
            if let Some(original) = original.filter(|original| allows_by_cidr(allowlist, original))
            {
                allow(Target::Address(original))
            } else if allowlist.allows_name(name, *port) {
                allow(Target::Name {
                    host: name.clone(),
                    port: *port,
                })
            } else if matches!(attempt, Attempt::Tls { .. }) {
                block(EgressCheckKind::Tls)
            } else {
                block(EgressCheckKind::Http)
            }
        }
        Attempt::Unnamed { kind, original } => {
            if allows_by_cidr(allowlist, original) {
                allow(Target::Address(*original))
            } else {
                block(*kind)
            }
        }
        Attempt::Tcp { original } => {
            let resolved_for_listed_host = || {
                resolved
                    .names_of(*original.ip(), now)
                    .any(|name| allowlist.allows_name(name, original.port()))
            };
            if allows_by_cidr(allowlist, original) || resolved_for_listed_host() {
                allow(Target::Address(*original))
            } else {
                block(EgressCheckKind::Tcp)
            }
        }
    }
}

fn allows_by_cidr(allowlist: &Allowlist, destination: &SocketAddrV4) -> bool {
    allowlist.allows_cidr(*destination.ip(), destination.port())
}

fn allow(target: Target) -> Decision {
    Decision::Allow { target }
}

fn block(kind: EgressCheckKind) -> Decision {
    Decision::Block { kind }
}

#[cfg(test)]
mod tests {
    use super::*;
    use narsor_model::domain::task_egress::EgressServerEndpoint;
    use std::time::Duration;

    fn file(entries: &[&str]) -> TaskEgressAllowlistFile {
        TaskEgressAllowlistFile {
            revision: "r1".to_string(),
            entries: entries
                .iter()
                .map(|entry| {
                    narsor_model::domain::task_egress::parse_shorthand(entry).expect("an entry")
                })
                .collect(),
            server: EgressServerEndpoint {
                host: "narsor-server.ns.svc".to_string(),
                port: 8081,
            },
        }
    }

    fn address(text: &str) -> SocketAddrV4 {
        text.parse().expect("an address")
    }

    fn blocked(kind: EgressCheckKind) -> Decision {
        Decision::Block { kind }
    }

    fn allowed(target: Target) -> Decision {
        Decision::Allow { target }
    }

    #[test]
    fn a_listed_name_is_answered_and_an_unlisted_name_is_blocked_by_dns() {
        let allowlist = allowlist_of(&file(&["api.example-model.com"]));
        let judge = |name: &str| {
            let attempt = Attempt::Dns {
                name: name.to_string(),
            };
            decide(
                &attempt,
                &allowlist,
                &ResolvedTable::default(),
                Instant::now(),
            )
        };

        assert_eq!(
            judge("api.example-model.com"),
            allowed(Target::Query {
                name: "api.example-model.com".to_string()
            })
        );
        assert_eq!(judge("other.example.com"), blocked(EgressCheckKind::Dns));
    }

    #[test]
    fn an_allowed_sni_connects_to_the_resolved_name_not_to_the_original_ip() {
        let allowlist = allowlist_of(&file(&["api.example-model.com"]));
        let attempt = Attempt::Tls {
            sni: "api.example-model.com".to_string(),
            port: 443,
            original: Some(address("203.0.113.9:443")),
        };

        let decision = decide(
            &attempt,
            &allowlist,
            &ResolvedTable::default(),
            Instant::now(),
        );

        assert_eq!(
            decision,
            allowed(Target::Name {
                host: "api.example-model.com".to_string(),
                port: 443
            })
        );
    }

    #[test]
    fn an_unlisted_host_header_is_blocked_as_http() {
        let allowlist = allowlist_of(&file(&["api.example-model.com"]));
        let attempt = Attempt::Http {
            host: "other.example.com".to_string(),
            port: 80,
            original: Some(address("203.0.113.9:80")),
        };

        let decision = decide(
            &attempt,
            &allowlist,
            &ResolvedTable::default(),
            Instant::now(),
        );

        assert_eq!(decision, blocked(EgressCheckKind::Http));
    }

    #[test]
    fn tcp_is_allowed_only_to_a_resolved_ip_of_a_listed_host_with_that_port() {
        let allowlist = allowlist_of(&file(&["git.internal.example:22"]));
        let start = Instant::now();
        let mut resolved = ResolvedTable::default();
        resolved.record(
            "git.internal.example",
            ["10.1.1.1".parse().unwrap()],
            Duration::from_secs(30),
            start,
        );
        let judge = |target: &str, now: Instant| {
            let attempt = Attempt::Tcp {
                original: address(target),
            };
            decide(&attempt, &allowlist, &resolved, now)
        };

        assert_eq!(
            judge("10.1.1.1:22", start),
            allowed(Target::Address(address("10.1.1.1:22")))
        );
        assert_eq!(judge("10.1.1.1:2222", start), blocked(EgressCheckKind::Tcp));
        assert_eq!(judge("10.9.9.9:22", start), blocked(EgressCheckKind::Tcp));
        // A ClientHello or request head without a readable name does not
        // get the plain TCP pass of a listed host's IP.
        let unnamed = Attempt::Unnamed {
            kind: EgressCheckKind::Tls,
            original: address("10.1.1.1:22"),
        };
        assert_eq!(
            decide(&unnamed, &allowlist, &resolved, start),
            blocked(EgressCheckKind::Tls)
        );
        // The answer lives 300 s at least, though its TTL was 30 s.
        assert_eq!(
            judge("10.1.1.1:22", start + Duration::from_secs(299)),
            allowed(Target::Address(address("10.1.1.1:22")))
        );
        assert_eq!(
            judge("10.1.1.1:22", start + Duration::from_secs(301)),
            blocked(EgressCheckKind::Tcp)
        );
    }

    #[test]
    fn a_cidr_entry_allows_its_range_whatever_the_content() {
        let allowlist = allowlist_of(&file(&["10.2.0.0/16:5432"]));
        let original = address("10.2.3.4:5432");
        let attempts = [
            Attempt::Tcp { original },
            Attempt::Tls {
                sni: "unlisted.example.com".to_string(),
                port: 5432,
                original: Some(original),
            },
            Attempt::Http {
                host: "unlisted.example.com".to_string(),
                port: 5432,
                original: Some(original),
            },
            Attempt::Unnamed {
                kind: EgressCheckKind::Tls,
                original,
            },
        ];

        for attempt in &attempts {
            assert_eq!(
                decide(
                    attempt,
                    &allowlist,
                    &ResolvedTable::default(),
                    Instant::now()
                ),
                allowed(Target::Address(original)),
                "{attempt:?}"
            );
        }
        let other_port = Attempt::Tcp {
            original: address("10.2.3.4:5433"),
        };
        assert_eq!(
            decide(
                &other_port,
                &allowlist,
                &ResolvedTable::default(),
                Instant::now()
            ),
            blocked(EgressCheckKind::Tcp)
        );
    }

    #[test]
    fn the_narsor_server_is_always_reachable() {
        let allowlist = allowlist_of(&file(&[]));
        let http = Attempt::Http {
            host: "narsor-server.ns.svc".to_string(),
            port: 8081,
            original: Some(address("10.96.0.10:8081")),
        };
        let dns = Attempt::Dns {
            name: "narsor-server.ns.svc".to_string(),
        };
        let resolved = ResolvedTable::default();

        assert_eq!(
            decide(&http, &allowlist, &resolved, Instant::now()),
            allowed(Target::Name {
                host: "narsor-server.ns.svc".to_string(),
                port: 8081
            })
        );
        assert_eq!(
            decide(&dns, &allowlist, &resolved, Instant::now()),
            allowed(Target::Query {
                name: "narsor-server.ns.svc".to_string()
            })
        );
    }
}
