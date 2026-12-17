use std::net::IpAddr;

use ipnet::IpNet;
use reqwest::Url;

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

/// Checks and normalizes the URL of a Narsor server (`--server`,
/// `NARSOR_SERVER`, `client.server`): `https://`, plain `http://` only to a
/// loopback host, no credentials, query or fragment, no trailing slash.
pub fn normalize_server_url(raw: &str) -> Result<String, String> {
    let url = Url::parse(raw.trim()).map_err(|error| format!("'{raw}' is not a URL: {error}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("the server URL must not carry credentials".to_string());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("the server URL must not have a query or a fragment".to_string());
    }
    match url.scheme() {
        "https" => {}
        "http" if is_loopback_host(&url) => {}
        "http" => {
            return Err(format!(
                "'{raw}' is plain http to a non-loopback host; the control plane must be \
                 reached over https so the token is never sent in clear text"
            ))
        }
        other => return Err(format!("unsupported URL scheme '{other}'")),
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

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
        "http" => Err(format!("'{text}' uses plain HTTP; an issuer must be reached over HTTPS (plain HTTP is accepted only for a loopback test issuer)")),
        other => Err(format!("'{text}' uses the unsupported scheme '{other}'")),
    }
}

/// Whether `url` names this machine: a loopback IP address, or exactly
/// `localhost`. Never a DNS lookup, so no name that merely resolves to a
/// loopback address (`127.0.0.1.nip.io`, `localhost.example.com`) counts.
pub fn is_loopback_host(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    match bare.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => bare.eq_ignore_ascii_case("localhost"),
    }
}

/// Whether `url` may carry a credential: `https://`, or `http://` on a
/// loopback host when `loopback_allowed` (a local test provider).
pub fn is_protected_url(url: &Url, loopback_allowed: bool) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => loopback_allowed && is_loopback_host(url),
        _ => false,
    }
}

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
        return Err(format!("'{text}' trusts every address, which would let any client claim to have arrived over HTTPS"));
    }
    Ok(range)
}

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

/// The authorization request parameters the login sets itself; an extra
/// parameter must not override them.
pub const RESERVED_LOGIN_PARAMS: [&str; 7] = [
    "client_id",
    "redirect_uri",
    "response_type",
    "scope",
    "state",
    "code_challenge",
    "code_challenge_method",
];

/// One OAuth scope: non-empty, no whitespace, control character, `"` or `\`.
pub fn parse_scope(text: &str) -> Result<String, String> {
    let scope = text.trim();
    if scope.is_empty() {
        return Err("an empty scope was found".to_string());
    }
    if scope
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '"' || ch == '\\')
    {
        return Err(format!(
            "'{}' is not one scope; a scope has no space, quote, backslash or control \
             character (list each scope as an item of its own)",
            scope.escape_default()
        ));
    }
    Ok(scope.to_string())
}

/// One extra authorization parameter, `key=value`: the key is
/// `[A-Za-z0-9_.-]+` and not one the login sets itself.
pub fn parse_extra_param(text: &str) -> Result<(String, String), String> {
    let item = text.trim();
    let Some((key, value)) = item.split_once('=') else {
        return Err(format!("'{}' is not key=value", item.escape_default()));
    };
    if key.is_empty()
        || !key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
    {
        return Err(format!(
            "'{}' is not a parameter name (letters, digits, '_', '.', '-')",
            key.escape_default()
        ));
    }
    if RESERVED_LOGIN_PARAMS.contains(&key) {
        return Err(format!(
            "'{key}' is set by the login itself and cannot be an extra parameter"
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("the value of '{key}' holds a control character"));
    }
    Ok((key.to_string(), value.to_string()))
}

/// The login's loopback redirect URI: `http://` on `127.0.0.1`,
/// `localhost` or `[::1]`, a path, no query or fragment; the port is
/// optional (absent or `0` is an ephemeral port).
pub fn parse_redirect_uri(text: &str) -> Result<String, String> {
    let written = text.trim();
    let url = Url::parse(written).map_err(|error| format!("'{written}' is not a URL: {error}"))?;
    let loopback = matches!(
        url.host_str(),
        Some("127.0.0.1") | Some("localhost") | Some("[::1]")
    );
    if url.scheme() != "http" || !loopback {
        return Err(format!(
            "'{written}' is not a loopback redirect URI; use http://127.0.0.1, \
             http://localhost or http://[::1] with a path, for example \
             http://127.0.0.1:8400/callback"
        ));
    }
    if url.path().is_empty() || url.path() == "/" {
        return Err(format!("'{written}' needs a path, for example /callback"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(format!("'{written}' must not carry a query or a fragment"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("'{written}' must not carry user information"));
    }
    Ok(written.to_string())
}

#[cfg(test)]
mod tests {
    use super::normalize_server_url;

    #[test]
    fn a_server_url_is_https_or_loopback_http_without_extras() {
        let accepted = [
            ("https://a.example.com/", "https://a.example.com"),
            (
                "https://a.example.com/narsor/",
                "https://a.example.com/narsor",
            ),
            ("http://127.0.0.1:8080", "http://127.0.0.1:8080"),
            ("http://localhost", "http://localhost"),
        ];
        for (raw, normalized) in accepted {
            assert_eq!(
                normalize_server_url(raw).as_deref(),
                Ok(normalized),
                "{raw}"
            );
        }
        let refused = [
            "http://a.example.com",
            "https://u:p@a.example.com",
            "https://a.example.com/?x=1",
            "https://a.example.com/#x",
            "ftp://a.example.com",
            "a.example.com",
        ];
        for raw in refused {
            assert!(normalize_server_url(raw).is_err(), "{raw} was accepted");
        }
    }
}
