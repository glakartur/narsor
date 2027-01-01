//! Reads the `Host` header from the first bytes of a plain HTTP/1 request.

/// The first bytes may still become an HTTP request whose headers are not
/// all there yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Incomplete;

/// The host name of the `Host` header of the HTTP/1 request at the start of
/// `bytes`: lower-cased, without its port and a final dot. `Ok(None)` when
/// the bytes are not an HTTP request or it has no `Host` header;
/// `Err(Incomplete)` when more bytes may still make one.
pub fn host(bytes: &[u8]) -> Result<Option<String>, Incomplete> {
    match starts_with_method(bytes) {
        Some(true) => {}
        Some(false) => return Ok(None),
        None => return Err(Incomplete),
    }
    let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") else {
        return Err(Incomplete);
    };
    let head = String::from_utf8_lossy(&bytes[..end]);
    let host = head.split("\r\n").skip(1).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("host")
            .then(|| value.trim())
    });
    Ok(host.map(without_port).filter(|host| !host.is_empty()))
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
    fn the_host_header_is_read_case_insensitively_with_its_port() {
        type Expected = Result<Option<&'static str>, Incomplete>;
        let cases: [(&[u8], Expected); 6] = [
            (
                b"GET / HTTP/1.1\r\nhOsT: API.Example-Model.com:8081\r\nAccept: */*\r\n\r\n",
                Ok(Some("api.example-model.com")),
            ),
            (
                b"POST /v1 HTTP/1.1\r\nUser-Agent: x\r\nHost: pypi.org.\r\n\r\nbody",
                Ok(Some("pypi.org")),
            ),
            (b"GET / HTTP/1.0\r\nAccept: */*\r\n\r\n", Ok(None)),
            (b"SSH-2.0-OpenSSH_9.8\r\n", Ok(None)),
            (b"GET / HTTP/1.1\r\nHost: pypi.org\r\n", Err(Incomplete)),
            (b"GE", Err(Incomplete)),
        ];

        for (bytes, expected) in cases {
            assert_eq!(
                host(bytes).as_ref().map(Option::as_deref).map_err(|e| *e),
                expected,
                "{}",
                String::from_utf8_lossy(bytes)
            );
        }
    }
}
