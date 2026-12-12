//! DNS-1123 name checks (RFC 1123), the form of Kubernetes namespace and
//! object names. Shared by every component that validates such a name.

/// Whether `part` is non-empty, made of lower-case letters, digits and `-`,
/// and starts and ends with a letter or digit.
fn is_name_part(part: &str) -> bool {
    !part.is_empty()
        && part
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !part.starts_with('-')
        && !part.ends_with('-')
}

/// Whether `name` is a DNS-1123 label: 1 to 63 lower-case letters, digits
/// and `-`, starting and ending with a letter or digit.
pub fn is_dns_label(name: &str) -> bool {
    name.len() <= 63 && is_name_part(name)
}

/// Whether `name` is a DNS-1123 subdomain (the form of most object names):
/// at most 253 characters, parts joined by `.`. Like Kubernetes, it does not
/// limit the length of one part.
pub fn is_dns_subdomain(name: &str) -> bool {
    name.len() <= 253 && name.split('.').all(is_name_part)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_labels_and_subdomains() {
        let long_subdomain = vec!["a".repeat(63); 3].join(".");
        let long_part = "a".repeat(100);
        // (name, accepted as label, accepted as subdomain)
        let cases = [
            ("narsor-a-1", true, true),
            ("a", true, true),
            (&"a".repeat(63), true, true),
            (&"a".repeat(64), false, true),
            (&long_part, false, true),
            ("Narsor", false, false),
            ("-a", false, false),
            ("a-", false, false),
            ("a_b", false, false),
            ("", false, false),
            ("narsor-github.tokens", false, true),
            ("a..b", false, false),
            (".a", false, false),
            (&long_subdomain, false, true),
            (
                &format!("{long_subdomain}.{}", "b".repeat(62)),
                false,
                false,
            ),
        ];
        for (name, label, subdomain) in cases {
            assert_eq!(is_dns_label(name), label, "label {name:?}");
            assert_eq!(is_dns_subdomain(name), subdomain, "subdomain {name:?}");
        }
    }
}
