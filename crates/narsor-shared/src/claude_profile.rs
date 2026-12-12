//! The Claude profile Secret of a Kubernetes backend. Its keys are the
//! file names of Claude's configuration directory: the controller mounts
//! the whole Secret as that directory into task Pods, and `narsor-cli
//! harness-profile edit` lays its keys out as files of the same name.

/// Whether `key` is a valid key of a Secret's data.
pub fn is_secret_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 253
        && key != "."
        && key != ".."
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}
