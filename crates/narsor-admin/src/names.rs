//! The names of one user's instance: namespace `narsor-u-<user>`, Helm
//! release `narsor-u-<user>`.

use crate::{AdminError, Result};

/// Longest user name: a Helm release name has at most 53 characters.
const MAX_USER_LEN: usize = 44;

/// The names of one user's instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceName {
    /// The user name.
    pub user: String,
    /// The instance namespace.
    pub namespace: String,
    /// The Helm release (in the system namespace).
    pub release: String,
}

impl InstanceName {
    /// The names of `user`'s instance; `user` matches
    /// `^[a-z0-9]([a-z0-9-]*[a-z0-9])?$` and has at most 44 characters.
    pub fn new(user: &str) -> Result<Self> {
        let valid = !user.is_empty()
            && user.len() <= MAX_USER_LEN
            && user
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !user.starts_with('-')
            && !user.ends_with('-');
        if !valid {
            return Err(AdminError::Invalid(format!(
                "'{user}' is not a valid user name: use 1 to {MAX_USER_LEN} lower-case letters, \
                 digits and '-', starting and ending with a letter or digit"
            )));
        }
        let name = format!("narsor-u-{user}");
        Ok(Self {
            user: user.to_string(),
            namespace: name.clone(),
            release: name,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_names() {
        let alice = InstanceName::new("alice").unwrap();
        assert_eq!(alice.namespace, "narsor-u-alice");
        assert_eq!(alice.release, "narsor-u-alice");
        assert!(InstanceName::new(&"a".repeat(44)).is_ok());
        for refused in ["Alice", "-a", "a-", "a_b", "", &"a".repeat(45)] {
            assert!(InstanceName::new(refused).is_err(), "{refused:?}");
        }
    }
}
