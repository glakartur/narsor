//! The Claude profile Secret of a Kubernetes backend, as the controller's
//! `backend.yaml` configures it: the Secret's name and its `key=path`
//! mappings into Claude's configuration directory. Shared by the
//! controller, which mounts the Secret into task Pods, and `narsor-cli
//! harness-profile edit`, which edits it.

use serde::Deserialize;

/// The one profile file, key and path alike, when no mapping is configured.
pub const DEFAULT_PROFILE_FILE: &str = "settings.json";

/// The `(Secret key, relative path)` of one `key=path` mapping, or `None`
/// when the key is not a Secret key or the path is not a relative path
/// without `.` or `..` parts.
pub fn parse_mapping(mapping: &str) -> Option<(&str, &str)> {
    let (key, path) = mapping.split_once('=')?;
    let safe_path = !path.is_empty()
        && !path.starts_with('/')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..");
    (is_secret_key(key) && safe_path).then_some((key, path))
}

/// The profile Secret's keys and the paths they are files at, in the order
/// configured; [`DEFAULT_PROFILE_FILE`] when `files` is empty. Unusable
/// mappings are left out (the configuration's checks report them).
pub fn profile_mappings(files: &[String]) -> Vec<(String, String)> {
    if files.is_empty() {
        return vec![(DEFAULT_PROFILE_FILE.into(), DEFAULT_PROFILE_FILE.into())];
    }
    files
        .iter()
        .filter_map(|mapping| parse_mapping(mapping))
        .map(|(key, path)| (key.to_string(), path.to_string()))
        .collect()
}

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

/// What a profile edit reads from the controller's `backend.yaml`; every
/// other setting there is ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ProfileSecretSettings {
    /// The namespace of the task objects, and so of the Secret.
    #[serde(default)]
    pub namespace: Option<String>,
    /// The profile Secret's name.
    #[serde(default)]
    pub claude_profile_secret: Option<String>,
    /// Its `key=path` mappings.
    #[serde(default)]
    pub claude_profile_files: Vec<String>,
}
