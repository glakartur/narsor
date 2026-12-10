//! The secrets `narsor-admin` makes for an instance.

fn hex32() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// A bootstrap enrollment code, `nse.enr-<32 hex>.<64 hex>`.
pub fn bootstrap_code() -> String {
    format!("nse.enr-{}.{}{}", hex32(), hex32(), hex32())
}

/// A gateway secret: 64 hex characters.
pub fn gateway_secret() -> String {
    format!("{}{}", hex32(), hex32())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_code_has_the_enrollment_format() {
        let code = bootstrap_code();
        let rest = code.strip_prefix("nse.enr-").expect("prefix");
        let (id, secret) = rest.split_once('.').expect("two parts");
        let hex = |s: &str| {
            s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        assert!(id.len() == 32 && hex(id), "{code}");
        assert!(secret.len() == 64 && hex(secret), "{code}");
        assert_ne!(code, bootstrap_code());
        assert_eq!(gateway_secret().len(), 64);
    }
}
