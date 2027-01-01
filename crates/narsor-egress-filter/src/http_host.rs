//! Reads the first request head of a plain HTTP/1 connection: its `Host`
//! header, whether the filter refuses it, and the head that the filter
//! forwards.

/// The first bytes may still become an HTTP request whose headers are not
/// all there yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Incomplete;

/// What the first bytes of a connection show as an HTTP/1 request head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestHead {
    /// The bytes are not an HTTP request.
    NotHttp,
    /// A request for this host: the `Host` header lower-cased, without its
    /// port and a final dot.
    Host(String),
    /// A request without a `Host` header.
    WithoutHost,
    /// A request that can name a second host, which the filter refuses:
    /// more than one `Host` header, or a request target that is not a path
    /// or `*` (the absolute form `http://other/` or `CONNECT`'s
    /// `host:port`).
    Refused,
}

/// The HTTP/1 request head at the start of `bytes`; `Err(Incomplete)` when
/// more bytes may still make one.
pub fn request_head(bytes: &[u8]) -> Result<RequestHead, Incomplete> {
    match starts_with_method(bytes) {
        Some(true) => {}
        Some(false) => return Ok(RequestHead::NotHttp),
        None => return Err(Incomplete),
    }
    let end = head_end(bytes).ok_or(Incomplete)?;
    let head = String::from_utf8_lossy(&bytes[..end]);
    let mut lines = head.split("\r\n");
    let target = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .unwrap_or_default();
    if !(target.starts_with('/') || target == "*") {
        return Ok(RequestHead::Refused);
    }
    let mut hosts = lines.filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("host")
            .then(|| value.trim())
    });
    let host = hosts.next();
    if hosts.next().is_some() {
        return Ok(RequestHead::Refused);
    }
    Ok(
        match host.map(without_port).filter(|host| !host.is_empty()) {
            Some(host) => RequestHead::Host(host),
            None => RequestHead::WithoutHost,
        },
    )
}

/// Whether `bytes` start as an HTTP request: with a method, or with the
/// start of one.
pub fn may_be_request(bytes: &[u8]) -> bool {
    !bytes.is_empty() && starts_with_method(bytes) != Some(false)
}

/// `bytes`, whose first request head is complete, with that head asking
/// the server to close the connection after its response: without its
/// `Connection`, `Keep-Alive` and `Proxy-Connection` headers, and with one
/// `Connection` header that holds the other tokens of the dropped
/// `Connection` headers and `close`. A compliant server then takes no
/// further request on the connection, so each request that the filter did
/// not read goes nowhere. The `upgrade` token stays, so a WebSocket or h2c
/// upgrade still works: after the switch, no HTTP request follows.
pub fn with_connection_close(bytes: &[u8]) -> Vec<u8> {
    let Some(end) = head_end(bytes) else {
        return bytes.to_vec();
    };
    let mut forwarded = Vec::with_capacity(bytes.len() + 19);
    let mut tokens: Vec<&[u8]> = Vec::new();
    // Each line of the head with its final `\r`, the empty line left out.
    let lines = bytes[..end + 2]
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty());
    for line in lines {
        let Some((name, value)) = line
            .iter()
            .position(|byte| *byte == b':')
            .map(|colon| (line[..colon].trim_ascii(), &line[colon + 1..]))
        else {
            forwarded.extend_from_slice(line);
            forwarded.push(b'\n');
            continue;
        };
        let hop_by_hop = ["connection", "keep-alive", "proxy-connection"]
            .iter()
            .any(|header| name.eq_ignore_ascii_case(header.as_bytes()));
        if !hop_by_hop {
            forwarded.extend_from_slice(line);
            forwarded.push(b'\n');
        } else if name.eq_ignore_ascii_case(b"connection") {
            tokens.extend(
                value
                    .split(|byte| *byte == b',')
                    .map(<[u8]>::trim_ascii)
                    .filter(|token| {
                        !token.is_empty()
                            && !token.eq_ignore_ascii_case(b"close")
                            && !token.eq_ignore_ascii_case(b"keep-alive")
                    }),
            );
        }
    }
    forwarded.extend_from_slice(b"Connection: ");
    for token in tokens {
        forwarded.extend_from_slice(token);
        forwarded.extend_from_slice(b", ");
    }
    forwarded.extend_from_slice(b"close\r\n\r\n");
    forwarded.extend_from_slice(&bytes[end + 4..]);
    forwarded
}

/// Where the head at the start of `bytes` ends: the index of its
/// `\r\n\r\n`.
fn head_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

const METHODS: [&[u8]; 9] = [
    b"GET ",
    b"HEAD ",
    b"POST ",
    b"PUT ",
    b"DELETE ",
    b"CONNECT ",
    b"OPTIONS ",
    b"TRACE ",
    b"PATCH ",
];

/// Whether `bytes` start with an HTTP method and a space; `None` when they
/// are too short to tell.
fn starts_with_method(bytes: &[u8]) -> Option<bool> {
    if METHODS.iter().any(|method| bytes.starts_with(method)) {
        Some(true)
    } else if METHODS.iter().any(|method| method.starts_with(bytes)) {
        None
    } else {
        Some(false)
    }
}

/// `value` of a `Host` header without its port and final dot, lower-cased.
fn without_port(value: &str) -> String {
    let host = match value.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => value,
    };
    let host = host.to_ascii_lowercase();
    host.strip_suffix('.').unwrap_or(&host).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_header_is_read_and_ambiguous_request_heads_are_refused() {
        let host = |name: &str| Ok(RequestHead::Host(name.to_string()));
        let cases: [(&[u8], Result<RequestHead, Incomplete>); 10] = [
            (
                b"GET / HTTP/1.1\r\nhOsT: API.Example-Model.com:8081\r\nAccept: */*\r\n\r\n",
                host("api.example-model.com"),
            ),
            (
                b"POST /v1 HTTP/1.1\r\nUser-Agent: x\r\nHost: pypi.org.\r\n\r\nbody",
                host("pypi.org"),
            ),
            (
                b"OPTIONS * HTTP/1.1\r\nHost: pypi.org\r\n\r\n",
                host("pypi.org"),
            ),
            (
                b"GET / HTTP/1.0\r\nAccept: */*\r\n\r\n",
                Ok(RequestHead::WithoutHost),
            ),
            (
                b"GET / HTTP/1.1\r\nHost: pypi.org\r\nHost: other.example\r\n\r\n",
                Ok(RequestHead::Refused),
            ),
            (
                b"GET http://other.example/ HTTP/1.1\r\nHost: pypi.org\r\n\r\n",
                Ok(RequestHead::Refused),
            ),
            (
                b"CONNECT other.example:443 HTTP/1.1\r\nHost: pypi.org\r\n\r\n",
                Ok(RequestHead::Refused),
            ),
            (b"SSH-2.0-OpenSSH_9.8\r\n", Ok(RequestHead::NotHttp)),
            (b"GET / HTTP/1.1\r\nHost: pypi.org\r\n", Err(Incomplete)),
            (b"GE", Err(Incomplete)),
        ];

        for (bytes, expected) in cases {
            assert_eq!(
                request_head(bytes),
                expected,
                "{}",
                String::from_utf8_lossy(bytes)
            );
        }
    }

    #[test]
    fn the_forwarded_head_asks_to_close_and_keeps_an_upgrade_and_the_body() {
        let cases: [(&[u8], &[u8]); 3] = [
            (
                b"POST /v1 HTTP/1.1\r\nHost: pypi.org\r\nconnection: Keep-Alive\r\nKeep-Alive: timeout=5\r\nProxy-Connection: keep-alive\r\n\r\nbody",
                b"POST /v1 HTTP/1.1\r\nHost: pypi.org\r\nConnection: close\r\n\r\nbody",
            ),
            (
                b"GET /ws HTTP/1.1\r\nHost: jupyter.example\r\nUpgrade: websocket\r\nConnection: keep-alive, Upgrade\r\n\r\n",
                b"GET /ws HTTP/1.1\r\nHost: jupyter.example\r\nUpgrade: websocket\r\nConnection: Upgrade, close\r\n\r\n",
            ),
            (
                b"GET / HTTP/1.1\r\nHost: pypi.org\r\n",
                b"GET / HTTP/1.1\r\nHost: pypi.org\r\n",
            ),
        ];

        for (bytes, expected) in cases {
            assert_eq!(
                String::from_utf8_lossy(&with_connection_close(bytes)),
                String::from_utf8_lossy(expected)
            );
        }
    }
}
