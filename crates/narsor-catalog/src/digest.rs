//! SHA-256 digests as Narsor writes them.

/// Lowercase hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    hex(&sha2::Sha256::digest(bytes))
}

/// `bytes` in lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// `sha256:` digest of a script's bytes, as a run records it.
pub fn script_digest(bytes: &[u8]) -> String {
    format!("sha256:{}", sha256_hex(bytes))
}
