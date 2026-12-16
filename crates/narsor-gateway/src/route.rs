//! Which instance a request belongs to: `/u/<user>/<rest>` goes to the
//! instance of `<user>` as `/<rest>`, byte for byte.
//!
//! The path is never decoded or normalized: anything that could make the
//! instance's own router see another path than the gateway checked — a dot
//! segment, an encoded dot, slash or backslash, a backslash, an empty
//! segment — is refused, so a request can never reach another instance or
//! the internal routes.

use narsor_shared::dns_name::is_dns_label;

/// The instance of a request and the request target it gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstancePath {
    /// The user (a DNS label: the suffix of the instance namespace).
    pub user: String,
    /// The rest of the raw path and the query, `/` when empty.
    pub upstream: String,
}

/// Why a request is not routed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteError {
    /// Not an instance path (`404`).
    NotInstance,
    /// An instance path with a trick in it (`400`).
    Malformed,
}

/// The instance `raw_path_and_query` belongs to.
pub fn route(raw_path_and_query: &str) -> Result<InstancePath, RouteError> {
    let (path, query) = match raw_path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (raw_path_and_query, None),
    };
    let rest = path.strip_prefix("/u/").ok_or(RouteError::NotInstance)?;
    let (user, rest) = match rest.find('/') {
        Some(slash) => rest.split_at(slash),
        None => (rest, ""),
    };
    if !is_dns_label(user) {
        return Err(RouteError::NotInstance);
    }
    let upstream = upstream_of(rest, query)?;
    Ok(InstancePath {
        user: user.to_string(),
        upstream,
    })
}

/// The instance of a request in host mode: `<user>.<base_domain>`, exactly
/// one DNS label before the base domain (case and a port ignored); the
/// whole request target goes upstream.
pub fn route_host(
    host: &str,
    base_domain: &str,
    raw_path_and_query: &str,
) -> Result<InstancePath, RouteError> {
    let name = host_name(host);
    let base = base_domain
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let user = name
        .strip_suffix(&base)
        .and_then(|rest| rest.strip_suffix('.'))
        .ok_or(RouteError::NotInstance)?;
    if !is_dns_label(user) {
        return Err(RouteError::NotInstance);
    }
    let (path, query) = match raw_path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (raw_path_and_query, None),
    };
    Ok(InstancePath {
        user: user.to_string(),
        upstream: upstream_of(path, query)?,
    })
}

/// The name of a `Host` value, in lower case. A port, and the root dot of a
/// fully qualified name, are not part of the name. An IPv6 literal never
/// names an instance.
pub fn host_name(host: &str) -> String {
    let host = host.trim();
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase()
}

/// The upstream target of `rest` (a path after the instance part) and its
/// query: `/` when empty; no trick, never `/internal`.
fn upstream_of(rest: &str, query: Option<&str>) -> Result<String, RouteError> {
    let rest = if rest.is_empty() { "/" } else { rest };
    if !rest.starts_with('/') || has_trick(rest) {
        return Err(RouteError::Malformed);
    }
    if rest == "/internal" || rest.starts_with("/internal/") {
        return Err(RouteError::NotInstance);
    }
    Ok(match query {
        Some(query) => format!("{rest}?{query}"),
        None => rest.to_string(),
    })
}

/// Whether the path (after the user) could be read as another path: a
/// backslash, an encoded dot, slash or backslash, a dot segment, or an
/// empty segment (`/` alone is the root, not an empty segment).
fn has_trick(path: &str) -> bool {
    if path.contains('\\') {
        return true;
    }
    let lower = path.to_ascii_lowercase();
    if ["%2e", "%2f", "%5c"]
        .iter()
        .any(|code| lower.contains(code))
    {
        return true;
    }
    if path == "/" {
        return false;
    }
    let segments: Vec<&str> = path[1..].split('/').collect();
    let last = segments.len() - 1;
    segments.iter().enumerate().any(|(index, segment)| {
        matches!(*segment, "." | "..") || (segment.is_empty() && index != last)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_maps_only_one_instance_prefix() {
        let routed = |user: &str, upstream: &str| {
            Ok(InstancePath {
                user: user.to_string(),
                upstream: upstream.to_string(),
            })
        };
        let cases = [
            (
                "/u/alice/control/v1/tasks?archived=true",
                routed("alice", "/control/v1/tasks?archived=true"),
            ),
            ("/u/alice", routed("alice", "/")),
            ("/u/alice/", routed("alice", "/")),
            ("/u/alice?x=1", routed("alice", "/?x=1")),
            (
                "/u/alice/control/v1/x%20y",
                routed("alice", "/control/v1/x%20y"),
            ),
            ("/u/Alice/control/v1/tasks", Err(RouteError::NotInstance)),
            ("/u/alice%2Fbob/control/v1", Err(RouteError::NotInstance)),
            ("/u/-alice/control/v1", Err(RouteError::NotInstance)),
            ("/healthz", Err(RouteError::NotInstance)),
            ("/u/", Err(RouteError::NotInstance)),
            ("/ux/alice", Err(RouteError::NotInstance)),
            (
                "/u/alice/../bob/control/v1/tasks",
                Err(RouteError::Malformed),
            ),
            ("/u/alice/%2e%2e/bob/control", Err(RouteError::Malformed)),
            ("/u/alice/%2E./bob/control", Err(RouteError::Malformed)),
            ("/u/alice/./control", Err(RouteError::Malformed)),
            ("/u/alice/a%2fb", Err(RouteError::Malformed)),
            ("/u/alice/a%5Cb", Err(RouteError::Malformed)),
            ("/u/alice/control\\v1", Err(RouteError::Malformed)),
            ("/u/alice//internal/v1/ready", Err(RouteError::Malformed)),
            (
                "/u/alice/internal/v1/sleep-status",
                Err(RouteError::NotInstance),
            ),
            ("/u/alice/internal", Err(RouteError::NotInstance)),
        ];
        for (path, expected) in cases {
            assert_eq!(route(path), expected, "{path}");
        }
    }

    #[test]
    fn route_host_maps_one_label_below_the_base_domain() {
        let routed = |user: &str, upstream: &str| {
            Ok(InstancePath {
                user: user.to_string(),
                upstream: upstream.to_string(),
            })
        };
        let base = "narsor.example";
        let cases = [
            (
                "alice.narsor.example",
                "/control/v1/tasks?x=1",
                routed("alice", "/control/v1/tasks?x=1"),
            ),
            ("ALICE.Narsor.Example", "/", routed("alice", "/")),
            ("alice.narsor.example:443", "/a", routed("alice", "/a")),
            ("alice.narsor.example.", "/a", routed("alice", "/a")),
            ("a.b.narsor.example", "/a", Err(RouteError::NotInstance)),
            ("narsor.example", "/a", Err(RouteError::NotInstance)),
            ("alice.other.example", "/a", Err(RouteError::NotInstance)),
            ("alicenarsor.example", "/a", Err(RouteError::NotInstance)),
            ("al_ice.narsor.example", "/a", Err(RouteError::NotInstance)),
            (
                "alice.narsor.example",
                "/internal/v1/ready",
                Err(RouteError::NotInstance),
            ),
            (
                "alice.narsor.example",
                "/a/../b",
                Err(RouteError::Malformed),
            ),
            ("alice.narsor.example", "/a%2fb", Err(RouteError::Malformed)),
            ("alice.narsor.example", "", routed("alice", "/")),
        ];
        for (host, target, expected) in cases {
            assert_eq!(route_host(host, base, target), expected, "{host} {target}");
        }
    }
}
