//! Qualified names `<prefix>/<name>` of the items of a shared catalog set,
//! and the rule for a set prefix.
//!
//! Shared by the model (which checks names in definitions), the server
//! (which resolves set items) and the API client (which encodes a
//! qualified name as one path segment).

/// Longest set prefix.
pub const MAX_SET_PREFIX_LEN: usize = 32;

/// The separator of a qualified name `<prefix>/<name>`.
pub const QUALIFIED_SEPARATOR: char = '/';

/// Why `value` is not a valid set prefix, if it is not:
/// 1–[`MAX_SET_PREFIX_LEN`] characters of `[a-z0-9-]`, starting with a
/// letter or a digit.
pub fn set_prefix_problem(value: &str) -> Option<String> {
    let valid = value.len() <= MAX_SET_PREFIX_LEN
        && value
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    (!valid).then(|| {
        format!(
            "'{value}' is not valid: use 1-{MAX_SET_PREFIX_LEN} characters of [a-z0-9-], \
             starting with a letter or a digit"
        )
    })
}

/// The prefix and the plain name of a qualified name `<prefix>/<name>`:
/// exactly one `/`, with both parts non-empty. `None` for a plain name or
/// any other shape. The parts are not checked against their rules.
pub fn split_qualified(name: &str) -> Option<(&str, &str)> {
    let (prefix, plain) = name.split_once(QUALIFIED_SEPARATOR)?;
    (!prefix.is_empty() && !plain.is_empty() && !plain.contains(QUALIFIED_SEPARATOR))
        .then_some((prefix, plain))
}

/// The qualified name `<prefix>/<plain>`: the counterpart of
/// [`split_qualified`]. The parts are not checked.
pub fn qualify(prefix: &str, plain: &str) -> String {
    format!("{prefix}{QUALIFIED_SEPARATOR}{plain}")
}

/// The plain part of `name`: `api` for the qualified name `team/api`, and
/// `name` itself when it is not a qualified name.
pub fn plain_part(name: &str) -> &str {
    split_qualified(name).map_or(name, |(_, plain)| plain)
}
