//! The names of one user's instance: Helm release `narsor-u-<user>` and
//! the instance namespace, `narsor-u-<user>` unless the administrator
//! names another.

use narsor_shared::dns_name::is_dns_label;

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
    /// The names of `user`'s instance in the default namespace; `user`
    /// matches `^[a-z0-9]([a-z0-9-]*[a-z0-9])?$` and has at most 44
    /// characters.
    pub fn new(user: &str) -> Result<Self> {
        let valid = user.len() <= MAX_USER_LEN && is_dns_label(user);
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

    /// The names of `user`'s instance in `namespace`.
    pub fn in_namespace(user: &str, namespace: &str) -> Result<Self> {
        if !is_dns_label(namespace) {
            return Err(AdminError::Invalid(format!(
                "'{namespace}' is not a valid namespace name: use 1 to 63 lower-case letters, \
                 digits and '-', starting and ending with a letter or digit"
            )));
        }
        Ok(Self {
            namespace: namespace.to_string(),
            ..Self::new(user)?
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

        let team = InstanceName::in_namespace("alice", "team-ns").unwrap();
        assert_eq!(team.namespace, "team-ns");
        assert_eq!(team.release, "narsor-u-alice");
        assert!(InstanceName::in_namespace("alice", "Team_NS").is_err());
    }
}
