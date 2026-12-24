//! The edits of the owner's folder that a client offers: the example, and the
//! repositories. Nothing here reaches the instance: every change waits for an
//! approval.

use std::path::PathBuf;

use narsor_catalog::domain::catalog_set::{set_prefix_problem, split_qualified};
use narsor_catalog::registry::{RegistryError, RepositoryEntry, RepositoryRegistry};
use narsor_shared::git::repository_address;
use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::folder;
use crate::shown::Shown;

/// The owner's folder (`client.catalog`). [`CatalogueClient::owner_folder`]
/// gives the one of a client.
///
/// Its methods block for as long as a small file takes.
///
/// [`CatalogueClient::owner_folder`]: crate::CatalogueClient::owner_folder
#[derive(Debug, Clone)]
pub struct OwnerFolder {
    pub(crate) path: PathBuf,
}

/// A repository to register.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRepository {
    /// What a workflow writes in `globals.workspaces.<name>.repository`.
    pub id: String,
    /// An `https://` or SSH URL, or a path for an instance on this computer.
    pub remote: String,
    /// The id when it is not given.
    pub name: Option<String>,
    /// Found from the remote when it is not given.
    pub provider: Option<String>,
    pub default_branch: Option<String>,
    pub description: Option<String>,
}

/// What an edit of a repository changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepositoryChange {
    pub id: Shown,
    /// Without a user name or a password.
    pub remote: Shown,
    pub folder: Shown,
}

impl OwnerFolder {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Whether the folder is there. Without it a client offers no edit (R18).
    pub fn exists(&self) -> bool {
        folder::exists(&self.path)
    }

    /// Registers `repository` in `repositories/<id>.yaml`. An id that is
    /// taken is refused.
    pub fn add_repository(&self, repository: NewRepository) -> Result<RepositoryChange, Error> {
        let registry = self.registry(&repository.id)?;
        let texts = [
            Some(&repository.id),
            Some(&repository.remote),
            repository.name.as_ref(),
            repository.provider.as_ref(),
            repository.default_branch.as_ref(),
            repository.description.as_ref(),
        ];
        if texts.into_iter().flatten().any(|text| has_hidden(text)) {
            return Err(Error::refused(
                "a repository has only visible text on one line in each field",
            ));
        }
        if has_login(&repository.remote) {
            return Err(Error::refused(
                "the remote has a password or a token, and an approval sends every file of the \
                 folder: write the address without a login, store it with `narsor-cli secret set` and name that \
                 secret as git_credential in the file of the repository",
            ));
        }
        let entry = RepositoryEntry::described(
            &repository.id,
            &repository.remote,
            repository.name,
            repository.provider,
            repository.default_branch,
            repository.description,
        );
        let change = self.change(&entry);
        registry.add(entry).map_err(refusal)?;
        Ok(change)
    }

    /// Removes the file of the repository `id`.
    pub fn remove_repository(&self, id: &str) -> Result<RepositoryChange, Error> {
        let removed = self.registry(id)?.remove(id).map_err(refusal)?;
        Ok(self.change(&removed))
    }

    /// The registry of the folder, to change the entry `id`.
    fn registry(&self, id: &str) -> Result<RepositoryRegistry, Error> {
        if !self.exists() {
            return Err(Error::refused(format!(
                "there is no catalogue folder at {}: create one or download the approved \
                 catalogue first",
                self.path.display()
            )));
        }
        // The folder has no copies of sets, so the registry cannot see it.
        if let Some((prefix, _)) =
            split_qualified(id).filter(|(prefix, _)| set_prefix_problem(prefix).is_none())
        {
            return Err(Error::refused(format!(
                "'{id}' names a repository of the catalog set '{prefix}': change it in the \
                 repository of the set"
            )));
        }
        Ok(RepositoryRegistry::new(&self.path))
    }

    fn change(&self, entry: &RepositoryEntry) -> RepositoryChange {
        RepositoryChange {
            id: Shown::line(&entry.id),
            remote: Shown::line(repository_address(&entry.remote)),
            folder: Shown::line(self.path.to_string_lossy()),
        }
    }
}

/// Whether a display would show `text` in another way than it is.
fn has_hidden(text: &str) -> bool {
    Shown::line(text).as_str() != text
}

/// Whether `remote` has a login that can be a secret: a password in any URL,
/// or a user name in an `http(s)` one, where a token often stands. The user
/// name of SSH is no secret.
fn has_login(remote: &str) -> bool {
    let Some((scheme, rest)) = remote.split_once("://") else {
        return false;
    };
    let login = rest
        .split(['/', '?', '#'])
        .next()
        .and_then(|authority| authority.rsplit_once('@'));
    let is_http = ["http", "https"].contains(&scheme.to_ascii_lowercase().as_str());
    login.is_some_and(|(user, _)| is_http || user.contains(':'))
}

fn refusal(error: RegistryError) -> Error {
    match error {
        RegistryError::Storage { .. } => Error::disk(error),
        _ => Error::refused(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_with_a_secret_in_it_is_found_and_an_ssh_user_is_none() {
        for (remote, expected) in [
            ("https://bot:s3cret@git.example/a.git", true),
            ("https://glpat-0123456789@git.example/a.git", true),
            ("ssh://git:s3cret@git.example/a.git", true),
            ("ssh://git@git.example/a.git", false),
            ("git@git.example:team/a.git", false),
            ("https://git.example/a@b.git", false),
            ("/srv/repos/a@b", false),
        ] {
            assert_eq!(has_login(remote), expected, "{remote}");
        }
    }
}
