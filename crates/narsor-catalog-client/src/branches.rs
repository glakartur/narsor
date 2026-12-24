//! The branches of a repository that a catalog set registered. The server
//! has no access for them: it does not fetch sets any more.

use narsor_catalog::registry::{
    BranchLister, GitBranchLister, ListingAccess, RepositoryEntry, RepositoryRegistry,
};
use narsor_catalog::sets::SetGitFiles;

use crate::client::{blocking, CatalogueClient};
use crate::error::Error;
use crate::shown::Shown;

impl CatalogueClient {
    /// The branches of the repository `id` (`<prefix>/<name>`), as the active
    /// version registers it.
    ///
    /// The author of the set wrote the address, so git gets nothing of the
    /// owner's own setup: no login, no SSH key and no known hosts.
    pub async fn set_branches(&self, id: &str) -> Result<Vec<Shown>, Error> {
        let situation = self.present().await?;
        let id = id.to_string();
        blocking(move || {
            let staged = situation.store.stage(&situation.active_files())?;
            let entry = RepositoryRegistry::new(&staged.dir)
                .get(&id)
                .map_err(|error| Error::refused(error.to_string()))?
                .filter(RepositoryEntry::is_from_set)
                .ok_or_else(|| {
                    Error::refused(format!(
                        "'{id}' is no repository of a catalog set in the approved catalogue"
                    ))
                })?;
            let files = SetGitFiles::under(&situation.store.paths.pinned_git_dir());
            let access = ListingAccess::Pinned {
                home: files.home,
                known_hosts: files.known_hosts,
            };
            let branches = GitBranchLister::default()
                .list_branches(&entry.remote, &access)
                .map_err(|error| Error::refused(error.to_string()))?;
            Ok(branches.iter().map(Shown::line).collect())
        })
        .await
    }
}
