//! Reads the server name (SNI) from the first bytes of a TLS connection.
//!
//! The filter does not terminate TLS: it only reads the ClientHello that
//! the task sends first, and passes the bytes on unchanged.

/// The first bytes do not hold a whole ClientHello yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Incomplete;

/// The server name of the ClientHello at the start of `bytes`, lower-cased
/// and without a final dot. `Ok(None)` when the bytes are not a TLS
/// ClientHello or carry no server name; `Err(Incomplete)` when more bytes
/// may still make one.
pub fn server_name(bytes: &[u8]) -> Result<Option<String>, Incomplete> {
    Ok(handshake(bytes)?.and_then(|hello| read_server_name(&hello)))
}

const HANDSHAKE_RECORD: u8 = 0x16;
const CLIENT_HELLO: u8 = 0x01;
const SERVER_NAME_EXTENSION: u16 = 0;
const HOST_NAME: u8 = 0;

/// The body of the ClientHello handshake message, joined from the TLS
/// records at the start of `bytes`. `Ok(None)` when they are not TLS
/// handshake records that start with a ClientHello.
fn handshake(bytes: &[u8]) -> Result<Option<Vec<u8>>, Incomplete> {
    let mut message = Vec::new();
    let mut rest = bytes;
    loop {
        if let Some(header) = message.get(..4) {
            if header[0] != CLIENT_HELLO {
                return Ok(None);
            }
            let length =
                usize::from(header[1]) << 16 | usize::from(header[2]) << 8 | usize::from(header[3]);
            if message.len() >= 4 + length {
                message.truncate(4 + length);
                return Ok(Some(message.split_off(4)));
            }
        }
        let Some(header) = rest.get(..5) else {
            return if rest.is_empty()
                || (rest[0] == HANDSHAKE_RECORD && rest.get(1).is_none_or(|major| *major == 3))
            {
                Err(Incomplete)
            } else {
                Ok(None)
            };
        };
        if header[0] != HANDSHAKE_RECORD || header[1] != 3 {
            return Ok(None);
        }
        let length = usize::from(u16::from_be_bytes([header[3], header[4]]));
        let Some(fragment) = rest.get(5..5 + length) else {
            return Err(Incomplete);
        };
        message.extend_from_slice(fragment);
        rest = &rest[5 + length..];
    }
}

/// The host name in the server name extension of a ClientHello `body`.
fn read_server_name(body: &[u8]) -> Option<String> {
    let mut hello = Reader(body);
    hello.skip(2 + 32)?; // version, random
    let session_id = usize::from(hello.u8()?);
    hello.skip(session_id)?;
    let cipher_suites = usize::from(hello.u16()?);
    hello.skip(cipher_suites)?;
    let compression = usize::from(hello.u8()?);
    hello.skip(compression)?;
    let extensions_length = usize::from(hello.u16()?);
    let mut extensions = Reader(hello.take(extensions_length)?);
    while !extensions.0.is_empty() {
        let kind = extensions.u16()?;
        let length = usize::from(extensions.u16()?);
        let data = extensions.take(length)?;
        if kind != SERVER_NAME_EXTENSION {
            continue;
        }
        let mut data = Reader(data);
        let list_length = usize::from(data.u16()?);
        let mut names = Reader(data.take(list_length)?);
        while !names.0.is_empty() {
            let name_type = names.u8()?;
            let length = usize::from(names.u16()?);
            let name = names.take(length)?;
            if name_type == HOST_NAME {
                let name = std::str::from_utf8(name).ok()?.to_ascii_lowercase();
                let name = name.strip_suffix('.').unwrap_or(&name);
                return (!name.is_empty()).then(|| name.to_string());
            }
        }
        return None;
    }
    None
}

/// Reads big-endian fields from the front of a byte slice.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        if self.0.len() < length {
            return None;
        }
        let (head, rest) = self.0.split_at(length);
        self.0 = rest;
        Some(head)
    }

    fn skip(&mut self, length: usize) -> Option<()> {
        self.take(length).map(|_| ())
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|bytes| bytes[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2)
            .map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{CLIENT_HELLO, CLIENT_HELLO_WITHOUT_SNI};

    #[test]
    fn the_sni_is_read_from_a_client_hello_and_garbage_gives_none() {
        let truncated = &CLIENT_HELLO[..CLIENT_HELLO.len() - 40];
        let cases: [(&str, &[u8], Option<&str>); 4] = [
            ("real capture", CLIENT_HELLO, Some("api.example-model.com")),
            ("truncated", truncated, None),
            ("not TLS", b"SSH-2.0-OpenSSH_9.8\r\n", None),
            ("no SNI", CLIENT_HELLO_WITHOUT_SNI, None),
        ];

        for (case, bytes, expected) in cases {
            assert_eq!(
                server_name(bytes).ok().flatten().as_deref(),
                expected,
                "{case}"
            );
        }
        assert_eq!(server_name(truncated), Err(Incomplete), "more may come");
    }
}
