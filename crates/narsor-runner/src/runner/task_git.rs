//! The task's own git access to its repositories, set at every start.
//!
//! A repository with a `git_credential` keeps it for the rest of the task:
//! every runner start writes the local configuration of
//! [`crate::workspace::task_git`] into the repository, with the paths of
//! this start (where the secret is mounted now, this start's temporary
//! folder), so a task resumed on a new workload, or created before this
//! existed, gets it too. The conductor's own clones of such a repository
//! (in `conductor-work/`) get the same, after each `repo_clone` and at
//! every start.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use narsor_shared::git::{check_git_remote, RemoteWording};

use crate::domain::{SecretReference, TaskLaunchSpec, TaskRepositorySource};
use crate::workspace::conductor_repos::RepoSite;
use crate::workspace::git_secret::{read_secret_kind, GitSecretError, GitSecretKind};
use crate::workspace::{
    task_git_config, KnownHostsMode, SshFiles, TaskGitConfig, TaskGitWriter, WorkspaceError,
};

use super::storage::TaskStorage;
use super::RunnerError;

/// The git access of each repository of a task that declares a credential.
pub(super) struct TaskGit {
    /// By repository name.
    configs: BTreeMap<String, TaskGitConfig>,
    writer: Arc<dyn TaskGitWriter>,
}

/// Where a start finds what it needs to build the access.
pub(super) struct TaskGitInputs<'a> {
    /// The mounted file of a secret reference, checked to exist.
    pub secret_file: &'a dyn Fn(&SecretReference) -> Result<PathBuf, RunnerError>,
    /// The kind of the secret in a file.
    pub secret_kind: &'a dyn Fn(&Path) -> Result<GitSecretKind, GitSecretError>,
    /// The host keys the controller recorded, already written.
    pub known_hosts: Option<KnownHostsMode>,
    /// The runner's temporary folder, never on task storage.
    pub temp_base: PathBuf,
}

impl TaskGitInputs<'_> {
    /// The inputs of a real start: mounted files, read for their kind.
    pub(super) fn mounted<'a>(
        secret_file: &'a dyn Fn(&SecretReference) -> Result<PathBuf, RunnerError>,
        known_hosts: Option<KnownHostsMode>,
    ) -> TaskGitInputs<'a> {
        TaskGitInputs {
            secret_file,
            secret_kind: &read_secret_kind,
            known_hosts,
            temp_base: std::env::temp_dir(),
        }
    }
}

impl TaskGit {
    /// The access of every Git repository of `spec` that declares a
    /// credential. A missing secret is [`RunnerError::Secret`]; a secret
    /// that cannot be used for its remote is [`WorkspaceError::GitSecret`].
    /// A remote outside the shared policy (only a test's local path gets
    /// this far) has no host to answer for and gets nothing.
    pub(super) fn prepare(
        storage: &TaskStorage,
        spec: &TaskLaunchSpec,
        inputs: &TaskGitInputs<'_>,
        writer: Arc<dyn TaskGitWriter>,
    ) -> Result<Self, RunnerError> {
        let mut configs = BTreeMap::new();
        for repository in &spec.workspace.repositories {
            let TaskRepositorySource::Git(identity) = &repository.source else {
                continue;
            };
            let Some(reference) = &identity.credential else {
                continue;
            };
            let Ok(remote_kind) =
                check_git_remote(&identity.remote_url, &RemoteWording::TASK_REPOSITORY)
            else {
                continue;
            };
            let file = (inputs.secret_file)(reference)?;
            let unusable_git_access = |source| WorkspaceError::GitSecret {
                repository: repository.name.clone(),
                source,
            };
            let kind = (inputs.secret_kind)(&file).map_err(unusable_git_access)?;
            let ssh = SshFiles {
                config: storage
                    .git_ssh_dir()
                    .join(format!("{}.ssh_config", repository.name)),
                temp_base: inputs.temp_base.clone(),
                known_hosts: inputs.known_hosts.clone(),
            };
            let config = task_git_config(&identity.remote_url, &remote_kind, kind, &file, &ssh)
                .map_err(unusable_git_access)?;
            configs.insert(repository.name.clone(), config);
        }
        Ok(Self { configs, writer })
    }

    /// Writes the access into every workspace repository that has one, and
    /// into the conductor's clones of them that `sites` and the storage
    /// show. A conductor clone that cannot take it is logged, not fatal:
    /// it belongs to the conductor, who may have broken it.
    pub(super) fn apply(
        &self,
        storage: &TaskStorage,
        sites: &[RepoSite],
    ) -> Result<(), RunnerError> {
        for (name, config) in &self.configs {
            let repository = storage.repository_dir(name);
            self.writer
                .write(&repository, config)
                .map_err(|source| RunnerError::io(&repository, source))?;
        }
        let Ok(entries) = std::fs::read_dir(storage.conductor_own_dir()) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let directory = entry.file_name().to_string_lossy().into_owned();
            if let Some(site) = super::operations::site_of_clone(sites, &directory) {
                self.write_clone(&site.name, &entry.path());
            }
        }
        Ok(())
    }

    /// Writes the access of `repository` into the conductor's clone at
    /// `clone`; nothing when the repository has none.
    pub(super) fn write_clone(&self, repository: &str, clone: &Path) {
        let Some(config) = self.configs.get(repository) else {
            return;
        };
        if let Err(error) = self.writer.write(clone, config) {
            tracing::warn!(
                clone = %clone.display(),
                "the conductor's clone did not take the repository's git access: {error}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{
        GitIdentity, ResolvedEnvironment, ResourceProfile, TaskRepository, TaskWorkspace,
    };
    use std::io;
    use std::sync::Mutex;

    /// Records every write instead of running git.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<(PathBuf, TaskGitConfig)>>);

    impl TaskGitWriter for Recorder {
        fn write(&self, repository: &Path, config: &TaskGitConfig) -> io::Result<()> {
            self.0
                .lock()
                .unwrap()
                .push((repository.to_path_buf(), config.clone()));
            Ok(())
        }
    }

    impl Recorder {
        fn writes(&self) -> Vec<(PathBuf, TaskGitConfig)> {
            self.0.lock().unwrap().clone()
        }
    }

    fn repository(name: &str, remote: &str, credential: Option<&str>) -> TaskRepository {
        TaskRepository::new(
            name,
            TaskRepositorySource::Git(Box::new(GitIdentity {
                repository: Some(name.to_string()),
                remote_url: remote.to_string(),
                commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
                git_ref: None,
                ref_origin: None,
                credential: credential.map(|name| {
                    SecretReference::new(
                        name,
                        "git",
                        name,
                        crate::domain::SecretDelivery::Env("GIT_TOKEN".to_string()),
                    )
                }),
            })),
        )
    }

    fn spec(repositories: Vec<TaskRepository>) -> TaskLaunchSpec {
        TaskLaunchSpec::new(
            "wf",
            1,
            serde_json::json!({}),
            TaskWorkspace { repositories },
            ResolvedEnvironment::harness_only("claude-code"),
            ResourceProfile::new(1000, 2048),
        )
    }

    fn task_git(
        storage: &TaskStorage,
        spec: &TaskLaunchSpec,
        secrets_dir: &str,
        writer: Arc<Recorder>,
    ) -> Result<TaskGit, RunnerError> {
        let secrets_dir = PathBuf::from(secrets_dir);
        let secret_file = move |reference: &SecretReference| Ok(secrets_dir.join(&reference.name));
        let inputs = TaskGitInputs {
            secret_file: &secret_file,
            secret_kind: &|file: &Path| {
                Ok(if file.ends_with("deploy-key") {
                    GitSecretKind::SshKey
                } else {
                    GitSecretKind::Token
                })
            },
            known_hosts: None,
            temp_base: PathBuf::from("/tmp/runner"),
        };
        TaskGit::prepare(storage, spec, &inputs, writer)
    }

    fn written_values(writes: &[(PathBuf, TaskGitConfig)]) -> String {
        writes
            .iter()
            .flat_map(|(_, config)| config.entries.iter().map(|(_, value)| value.clone()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn every_credentialed_repository_gets_its_access_and_the_others_nothing() {
        let storage = TaskStorage::new("/storage");
        let spec = spec(vec![
            repository(
                "api",
                "https://gitlab.example.com/team/api.git",
                Some("gitlab-token"),
            ),
            repository("docs", "https://github.com/acme/docs.git", None),
            repository(
                "infra",
                "git@git.example.com:team/infra.git",
                Some("deploy-key"),
            ),
        ]);
        let writer = Arc::new(Recorder::default());

        task_git(&storage, &spec, "/secrets/a", writer.clone())
            .unwrap()
            .apply(&storage, &[])
            .unwrap();

        let writes = writer.writes();
        let repositories: Vec<&Path> = writes.iter().map(|(path, _)| path.as_path()).collect();
        assert_eq!(
            repositories,
            [
                storage.repository_dir("api").as_path(),
                storage.repository_dir("infra").as_path()
            ]
        );
        assert_eq!(
            writes[0].1.keys(),
            ["credential.https://gitlab.example.com.helper"]
        );
        assert_eq!(writes[1].1.keys(), ["core.sshCommand", "ssh.variant"]);
        assert!(written_values(&writes).contains("'/secrets/a/gitlab-token'"));
    }

    #[test]
    fn a_start_with_the_secrets_at_another_path_writes_the_new_path() {
        let storage = TaskStorage::new("/storage");
        let spec = spec(vec![repository(
            "api",
            "https://gitlab.example.com/team/api.git",
            Some("gitlab-token"),
        )]);
        let writer = Arc::new(Recorder::default());

        for secrets_dir in ["/secrets/first", "/secrets/second"] {
            task_git(&storage, &spec, secrets_dir, writer.clone())
                .unwrap()
                .apply(&storage, &[])
                .unwrap();
        }

        let writes = writer.writes();
        assert_eq!(writes.len(), 2);
        assert!(written_values(&writes[1..]).contains("'/secrets/second/gitlab-token'"));
        assert!(!written_values(&writes[1..]).contains("/secrets/first"));
    }

    #[test]
    fn a_conductor_clone_of_a_credentialed_repository_gets_the_same_access() {
        let storage = TaskStorage::new("/storage");
        let spec = spec(vec![
            repository(
                "api",
                "https://gitlab.example.com/team/api.git",
                Some("gitlab-token"),
            ),
            repository("docs", "https://github.com/acme/docs.git", None),
        ]);
        let writer = Arc::new(Recorder::default());
        let task_git = task_git(&storage, &spec, "/secrets", writer.clone()).unwrap();

        task_git.write_clone("api", Path::new("/storage/conductor-work/api-fix"));
        task_git.write_clone("docs", Path::new("/storage/conductor-work/docs"));

        let writes = writer.writes();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].0, Path::new("/storage/conductor-work/api-fix"));
        assert_eq!(
            writes[0].1.keys(),
            ["credential.https://gitlab.example.com.helper"]
        );
    }

    #[test]
    fn a_secret_that_does_not_fit_its_remote_stops_the_start() {
        let storage = TaskStorage::new("/storage");
        let spec = spec(vec![repository(
            "infra",
            "git@git.example.com:team/infra.git",
            Some("gitlab-token"),
        )]);

        let error = task_git(&storage, &spec, "/secrets", Arc::new(Recorder::default()))
            .err()
            .expect("a token cannot be used with an SSH remote");

        assert!(
            matches!(
                error,
                RunnerError::Workspace(WorkspaceError::GitSecret { .. })
            ),
            "{error}"
        );
    }
}
