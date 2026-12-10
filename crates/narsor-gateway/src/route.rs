//! Which instance a request belongs to: `/u/<user>/<rest>` goes to the
//! instance of `<user>` as `/<rest>`, byte for byte.
//!
//! The path is never decoded or normalized: anything that could make the
//! instance's own router see another path than the gateway checked — a dot
//! segment, an encoded dot, slash or backslash, a backslash, an empty
//! segment — is refused, so a request can never reach another instance or
//! the internal routes.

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
    let rest = if rest.is_empty() { "/" } else { rest };
    if has_trick(rest) {
        return Err(RouteError::Malformed);
    }
    if rest == "/internal" || rest.starts_with("/internal/") {
        return Err(RouteError::NotInstance);
    }
    let upstream = match query {
        Some(query) => format!("{rest}?{query}"),
        None => rest.to_string(),
    };
    Ok(InstancePath {
        user: user.to_string(),
        upstream,
    })
}

/// `^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$`: the suffix of a namespace name.
fn is_dns_label(text: &str) -> bool {
    let bytes = text.as_bytes();
    let alnum = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    !bytes.is_empty()
        && bytes.len() <= 63
        && bytes.first().is_some_and(alnum)
        && bytes.last().is_some_and(alnum)
        && bytes.iter().all(|b| alnum(b) || *b == b'-')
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
}
