//! The IPs that the filter's resolver returned for listed names.
//!
//! Plain TCP carries no name, so the filter allows it only to an IP that it
//! resolved itself for a listed host. This table remembers those answers.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

/// How long an answer stays usable at least, whatever its TTL.
pub const MIN_RESOLVED_LIFETIME: Duration = Duration::from_secs(300);

/// For each IP, the names it was an answer for and until when.
///
/// The table keeps names, not ports: the current allowlist decides which
/// ports a name allows, so a change of the list applies at once.
#[derive(Debug, Clone, Default)]
pub struct ResolvedTable {
    answers: HashMap<Ipv4Addr, HashMap<String, Instant>>,
}

impl ResolvedTable {
    /// Records that the resolver answered `name` with `ips` at `now`. Each
    /// answer stays for `max(ttl, MIN_RESOLVED_LIFETIME)`. Expired answers
    /// are dropped.
    pub fn record(
        &mut self,
        name: &str,
        ips: impl IntoIterator<Item = Ipv4Addr>,
        ttl: Duration,
        now: Instant,
    ) {
        self.answers.retain(|_, names| {
            names.retain(|_, expires| *expires > now);
            !names.is_empty()
        });
        let expires = now + ttl.max(MIN_RESOLVED_LIFETIME);
        let name = normalise(name);
        for ip in ips {
            let slot = self
                .answers
                .entry(ip)
                .or_default()
                .entry(name.clone())
                .or_insert(expires);
            *slot = (*slot).max(expires);
        }
    }

    /// The names that `ip` is a current answer for at `now`.
    pub fn names_of(&self, ip: Ipv4Addr, now: Instant) -> impl Iterator<Item = &str> {
        self.answers
            .get(&ip)
            .into_iter()
            .flatten()
            .filter(move |(_, expires)| **expires > now)
            .map(|(name, _)| name.as_str())
    }
}

fn normalise(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    name.strip_suffix('.').unwrap_or(&name).to_string()
}
