//! One-time initialization of a task storage (R18, R39).
//!
//! Initialization happens exactly once in a storage's life and is finished by
//! the [`InitializationMarker`]. In order:
//!
//! 1. the launch spec is copied onto the storage
//!    ([`ExecutionStore::initialize_task_launch_spec`]); a different spec for
//!    the same task is refused for good;
//! 2. every repository of the task is cloned (or copied) into
//!    `workspace/<name>` — a clone goes into `narsor/workspace.partial` first
//!    and is then renamed, so a repository directory only ever exists
//!    complete;
//! 3. the marker is written.
//!
//! A storage with the marker is a *resumed* storage: it is checked to belong
//! to this task and launch, and nothing is cloned again, whatever the
//! workspace now holds — it may hold an agent's work. A storage without the
//! marker never ran any work, so whatever an interrupted initialization left
//! behind is its own debris: a partial clone is removed and redone, and a
//! complete clone whose marker was never written is recognised by its
//! commit and adopted, repository by repository. Anything that is neither ours nor the filesystem's
//! means the storage was not empty, which is refused rather than cloned
//! into.
//!
//! The one change a resumed storage takes is a refreshed environment of the
//! same task ([`AcceptedReplacement`]): the marker of that task moves to the
//! new launch digest, whatever launch it was at, keeping its task and
//! workspace commit, and then the spec copy is replaced. Nothing is cloned
//! again.

use std::fs;
use std::path::Path;

use narsor_shared::git::known_hosts::host_pattern;
use narsor_shared::git::{check_git_remote, RemoteKind, RemoteWording};

use crate::domain::{GitIdentity, TaskId, TaskLaunchSpec, TaskRepositorySource};
use crate::persistence::ExecutionStore;
use crate::workspace::provisioner::is_usable_directory_name;
use crate::workspace::{
    checked_out_commit, clone_pinned_commit_with, clone_resolving_ref_with, GitAccess, GitSetup,
    GitSsh, HostKeyProblem, KnownHostsMode, WorkspaceError,
};

use super::secrets::MountedSecrets;
use super::storage::{InitializationMarker, TaskStorage};
use super::{AcceptedReplacement, RunnerError};

/// What [`initialize`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Initialization {
    /// The storage was empty and is initialized now.
    Fresh,
    /// The storage was initialized before; nothing was cloned.
    Resumed,
}

/// The SSH host keys a controller recorded for the task's repository hosts
/// (`--ssh-known-host`), where Narsor owns them, and the command that
/// forgets a recorded key (`--ssh-forget-command`), which a host key
/// problem names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshHostKeys {
    /// Known-hosts lines, public keys only.
    pub lines: Vec<String>,
    /// What a person runs, followed by the host, to forget a recorded key.
    pub forget_command: String,
}

/// How the runner clones the task's Git repositories.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitClone {
    /// How much of the user's own git setup a clone may use.
    pub access: GitAccess,
    /// The host keys the controller recorded: `ssh` then checks every host
    /// strictly against them alone. `None` leaves host keys to the user's
    /// own SSH setup (a trusted process-mode task).
    pub host_keys: Option<SshHostKeys>,
    /// TEST SEAM: also clone from a local path
    /// ([`GitSetup::local_remotes_for_tests`]).
    pub local_remotes_for_tests: bool,
}

impl GitClone {
    /// TEST SEAM: the user's own git access, and local remotes accepted.
    pub fn local_remotes_for_tests() -> Self {
        Self {
            local_remotes_for_tests: true,
            ..Self::default()
        }
    }

    /// The recorded host keys, written to a private file on the runner's
    /// own part of `storage`, neither in the workspace nor in the agent's
    /// HOME; `None` when the controller recorded none. Written at every
    /// start, so the task's own SSH connections check this start's keys.
    pub(super) fn known_hosts(
        &self,
        storage: &TaskStorage,
    ) -> Result<Option<KnownHostsMode>, RunnerError> {
        let Some(keys) = &self.host_keys else {
            return Ok(None);
        };
        let file = storage.git_ssh_dir().join("known_hosts");
        write_known_hosts(&file, &keys.lines)?;
        Ok(Some(KnownHostsMode::Strict { file }))
    }

    /// The setup of one clone on `storage`: the recorded host keys
    /// ([`Self::known_hosts`]), and a private folder for the copy of an
    /// SSH key secret in the runner's temporary folder, never on task
    /// storage.
    fn setup(&self, storage: &TaskStorage) -> Result<GitSetup, RunnerError> {
        let known_hosts = self.known_hosts(storage)?;
        Ok(GitSetup {
            access: self.access.clone(),
            ssh: GitSsh {
                known_hosts,
                isolate_user_ssh: false,
            },
            key_dir: Some(std::env::temp_dir().join("narsor-clone-keys")),
            local_remotes_for_tests: self.local_remotes_for_tests,
        })
    }
}

/// Writes `lines` as the whole known-hosts `file`, private to the runner.
fn write_known_hosts(file: &Path, lines: &[String]) -> Result<(), RunnerError> {
    use std::os::unix::fs::PermissionsExt;

    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent).map_err(|source| RunnerError::io(parent, source))?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
            .map_err(|source| RunnerError::io(parent, source))?;
    }
    match fs::remove_file(file) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => return Err(RunnerError::io(file, source)),
    }
    narsor_shared::git::known_hosts::append_lines(file, lines)
        .map_err(|source| RunnerError::io(file, source))
}

/// Initializes `storage` for `task_id` from `spec`, once; a Git workspace
/// is cloned as `git` says. With a `replacement`, `spec` replaces the
/// storage's copy of the same task.
pub fn initialize(
    storage: &TaskStorage,
    store: &ExecutionStore,
    task_id: &TaskId,
    spec: &TaskLaunchSpec,
    replacement: Option<&AcceptedReplacement>,
    secrets: &MountedSecrets,
    git: &GitClone,
) -> Result<Initialization, RunnerError> {
    if let Some(marker) = storage.marker()? {
        // With a replacement, the copy was already proved to be this task's
        // and `spec` an environment-only change of it, so the marker only
        // has to belong to this task. Its launch may be the copy's, the new
        // one, or that of an earlier refresh a runner died in the middle of
        // (marker moved, copy not yet replaced) before the owner refreshed
        // again: each one moves to the new launch.
        let known_launch = replacement.is_some() || marker.launch_digest == spec.digest;
        if marker.task_id != task_id.as_str() || !known_launch {
            return Err(RunnerError::ForeignStorage(format!(
                "it was initialized for task '{}' with launch {}, not task '{}' with launch {}",
                marker.task_id, marker.launch_digest, task_id, spec.digest
            )));
        }
        if let Some(replacement) = replacement {
            tracing::info!(
                replaced = %replacement.replaced_digest,
                marker = %marker.launch_digest,
                launch = %spec.digest,
                "replacing the storage's launch spec with a refreshed environment"
            );
            // The marker first, then the copy: the two cannot be written
            // together, and an old copy beside a moved marker sends the
            // next start down this path again.
            if marker.launch_digest != spec.digest {
                storage.write_marker(&marker.for_launch(&spec.digest))?;
            }
            store.replace_task_launch_spec(task_id, spec)?;
            return Ok(Initialization::Resumed);
        }
        // Still checked: a spec file replaced on the storage is a conflict.
        store.initialize_task_launch_spec(task_id, spec)?;
        return Ok(Initialization::Resumed);
    }

    let foreign = storage.foreign_entries()?;
    if !foreign.is_empty() {
        return Err(RunnerError::ForeignStorage(format!(
            "it is not empty and was never initialized: {}",
            foreign.join(", ")
        )));
    }
    storage.prepare()?;
    if replacement.is_some() {
        // An initialization that copied the old spec and stopped before its
        // marker: nothing ran yet, so the refreshed spec simply takes over.
        store.replace_task_launch_spec(task_id, spec)?;
    } else {
        store.initialize_task_launch_spec(task_id, spec)?;
    }

    let workspace = storage.workspace_dir();
    let setup = match spec.workspace.git_identities().next() {
        Some(_) => Some(git.setup(storage)?),
        None => None,
    };
    // The marker keeps the commit of the primary repository, the first one.
    let mut commit = None;
    let mut seen = std::collections::BTreeSet::new();
    for (index, repository) in spec.workspace.repositories.iter().enumerate() {
        if !is_usable_directory_name(&repository.name) || !seen.insert(repository.name.as_str()) {
            return Err(RunnerError::ForeignStorage(format!(
                "the launch spec names the repository '{}', which is not a usable and unique \
                 folder name",
                repository.name
            )));
        }
        let target = storage.repository_dir(&repository.name);
        let pinned = match &repository.source {
            TaskRepositorySource::Local { path } => {
                copy_local_directory(Path::new(path), &target)?;
                None
            }
            TaskRepositorySource::Git(identity) => {
                let setup = setup.as_ref().expect("a Git repository has its setup");
                Some(provision_git(
                    storage, identity, &target, secrets, setup, git,
                )?)
            }
        };
        if index == 0 {
            commit = pinned;
        }
    }

    // A workflow without repositories still works in `workspace/`.
    fs::create_dir_all(&workspace).map_err(|source| RunnerError::io(&workspace, source))?;
    storage.write_marker(&InitializationMarker::new(
        task_id.as_str(),
        &spec.digest,
        commit,
    ))?;
    Ok(Initialization::Fresh)
}

/// Clones one Git repository of the task into `target`, resuming what an
/// interrupted initialization left, and returns the commit it is at.
fn provision_git(
    storage: &TaskStorage,
    identity: &GitIdentity,
    target: &Path,
    secrets: &MountedSecrets,
    setup: &GitSetup,
    git: &GitClone,
) -> Result<String, RunnerError> {
    let partial = storage.partial_clone_dir();
    if partial.exists() {
        fs::remove_dir_all(&partial).map_err(|source| RunnerError::io(&partial, source))?;
    }
    if target.exists() {
        // A clone that finished but whose marker was not written.
        let found = checked_out_commit(target);
        let matches = if identity.is_pinned() {
            found.as_deref() == Some(identity.commit.as_str())
        } else {
            // Pinned at admission by that earlier clone: adopt it.
            found.is_some()
        };
        if !matches {
            return Err(RunnerError::ForeignStorage(format!(
                "'{}' exists without an initialization marker and is not a checkout of {}",
                target.display(),
                if identity.is_pinned() {
                    identity.commit.as_str()
                } else {
                    "a git repository"
                }
            )));
        }
        return Ok(found.expect("a matching checkout has a commit"));
    }
    let credential = identity
        .credential
        .as_ref()
        .map(|reference| secrets.file(reference))
        .transpose()?;
    let repository = identity
        .repository
        .clone()
        .unwrap_or_else(|| crate::tasks::repository_name(&identity.remote_url));
    let ssh_remote = matches!(
        check_git_remote(&identity.remote_url, &RemoteWording::TASK_REPOSITORY),
        Ok(RemoteKind::Ssh { .. })
    );
    if ssh_remote && git.host_keys.is_some() && !ssh_on_path() {
        return Err(RunnerError::GitClone(format!(
            "repository '{repository}' is cloned over SSH, and `ssh` is not on PATH: the task \
             image needs OpenSSH (the openssh-client package)"
        )));
    }
    // The SSH key copy of a secret lives only as long as one clone call.
    let cloned = if identity.is_pinned() {
        clone_pinned_commit_with(
            &repository,
            &identity.remote_url,
            &identity.commit,
            identity.git_ref.as_deref(),
            &partial,
            credential.as_deref(),
            setup,
        )
        .map(|()| identity.commit.clone())
    } else {
        clone_resolving_ref_with(
            &repository,
            &identity.remote_url,
            identity.git_ref.as_deref(),
            identity.ref_origin,
            &partial,
            credential.as_deref(),
            setup,
        )
    };
    let pinned = cloned.map_err(|error| match error {
        WorkspaceError::HostKey {
            repository,
            problem,
        } => RunnerError::GitClone(host_key_problem(
            &repository,
            &problem,
            git.host_keys.as_ref(),
        )),
        other => RunnerError::Workspace(other),
    })?;
    let parent = storage.workspace_dir();
    fs::create_dir_all(&parent).map_err(|source| RunnerError::io(&parent, source))?;
    fs::rename(&partial, target).map_err(|source| RunnerError::io(target, source))?;
    Ok(pinned)
}

/// Whether `ssh` is on the runner's PATH.
fn ssh_on_path() -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| super::preflight::find_on_path("ssh", &path).is_some())
}

/// The problem a host key refusal of `repository` is reported with: the
/// host (taken from the registered remote by the clone) and, for a changed
/// key, the command that forgets the recorded one. No secret is in it.
fn host_key_problem(
    repository: &str,
    problem: &HostKeyProblem,
    keys: Option<&SshHostKeys>,
) -> String {
    let place = host_pattern(problem.host(), problem.port());
    match problem {
        HostKeyProblem::Changed { .. } => {
            let forget = match keys {
                Some(keys) if !keys.forget_command.trim().is_empty() => format!(
                    "; if the host's key changed on purpose, forget the recorded one with `{} {}` \
                     and start the task again",
                    keys.forget_command.trim(),
                    shell_word(&place)
                ),
                _ => String::new(),
            };
            format!("repository '{repository}': {problem}{forget}")
        }
        HostKeyProblem::Unknown { .. } => format!(
            "repository '{repository}': {problem}; the controller records the key of a task's \
             SSH host before the launch: start the task again"
        ),
    }
}

/// `word` as one shell word: in single quotes when it holds a character a
/// shell reads (the brackets of `[host]:port`).
fn shell_word(word: &str) -> String {
    if word
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-._:".contains(c))
    {
        word.to_string()
    } else {
        format!("'{word}'")
    }
}

/// Copies a sealed host-local workspace only after admission.  This lives at
/// the runner boundary so create acknowledgement never touches the source or
/// creates task storage.
///
/// Symlinks are recreated as symlinks, never followed: a link inside the
/// workspace must not turn a file outside it into content of the copy. A link
/// that resolves outside the source tree, that cannot be resolved, or that is
/// absolute (it would keep pointing into the host's original) is refused, and
/// so is anything that is not a regular file or a directory.
///
/// The sealed path was canonical when the task was created. It must still be
/// exactly that: a path (or one of its parents) turned into a symlink since
/// would redirect the copy to a directory nobody approved.
fn copy_local_directory(source: &Path, target: &Path) -> Result<(), RunnerError> {
    let root = source
        .canonicalize()
        .map_err(|error| RunnerError::io(source, error))?;
    if root != source {
        return Err(RunnerError::ForeignStorage(format!(
            "local workspace '{}' now resolves to '{}'; it changed since the task was created",
            source.display(),
            root.display()
        )));
    }
    copy_tree(&root, &root, target)
}

fn copy_tree(root: &Path, source: &Path, target: &Path) -> Result<(), RunnerError> {
    if !source.is_dir() {
        return Err(RunnerError::ForeignStorage(format!(
            "local workspace '{}' is not a directory",
            source.display()
        )));
    }
    fs::create_dir_all(target).map_err(|error| RunnerError::io(target, error))?;
    for entry in fs::read_dir(source).map_err(|error| RunnerError::io(source, error))? {
        let entry = entry.map_err(|error| RunnerError::io(source, error))?;
        let from = entry.path();
        let to = target.join(entry.file_name());
        let kind = entry
            .file_type()
            .map_err(|error| RunnerError::io(&from, error))?;
        if kind.is_symlink() {
            let resolved = from
                .canonicalize()
                .map_err(|error| RunnerError::io(&from, error))?;
            if !resolved.starts_with(root) {
                return Err(RunnerError::ForeignStorage(format!(
                    "symlink '{}' leads outside the local workspace",
                    from.display()
                )));
            }
            let link = fs::read_link(&from).map_err(|error| RunnerError::io(&from, error))?;
            if link.is_absolute() {
                return Err(RunnerError::ForeignStorage(format!(
                    "symlink '{}' is absolute; it would keep pointing into the original \
                     workspace",
                    from.display()
                )));
            }
            std::os::unix::fs::symlink(&link, &to).map_err(|error| RunnerError::io(&to, error))?;
        } else if kind.is_dir() {
            copy_tree(root, &from, &to)?;
        } else if kind.is_file() {
            fs::copy(&from, &to).map_err(|error| RunnerError::io(&to, error))?;
        } else {
            return Err(RunnerError::ForeignStorage(format!(
                "'{}' is neither a regular file, a directory nor a symlink",
                from.display()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{
        GitIdentity, RefOrigin, ResolvedEnvironment, ResourceProfile, TaskRepository, TaskWorkspace,
    };

    fn temp(name: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("narsor-copy-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn a_local_workspace_is_copied_with_its_internal_symlinks_kept_as_links() {
        let base = temp("inside");
        let source = base.join("source");
        fs::create_dir_all(source.join("dir")).unwrap();
        fs::write(source.join("dir/file.txt"), "content\n").unwrap();
        std::os::unix::fs::symlink("dir/file.txt", source.join("link")).unwrap();

        let target = base.join("target");
        copy_local_directory(&source, &target).unwrap();

        assert_eq!(
            fs::read_to_string(target.join("dir/file.txt")).unwrap(),
            "content\n"
        );
        assert!(
            fs::symlink_metadata(target.join("link"))
                .unwrap()
                .is_symlink(),
            "an internal link stays a link instead of becoming a copy of its target"
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn a_symlink_leading_outside_the_workspace_is_refused_not_dereferenced() {
        let base = temp("escape");
        let source = base.join("source");
        fs::create_dir_all(&source).unwrap();
        fs::write(base.join("secret.txt"), "secret\n").unwrap();
        std::os::unix::fs::symlink(base.join("secret.txt"), source.join("secret")).unwrap();

        let target = base.join("target");
        let error = copy_local_directory(&source, &target).unwrap_err();

        assert!(
            error.to_string().contains("outside the local workspace"),
            "{error}"
        );
        assert!(
            !target.join("secret").exists(),
            "nothing of the target was copied"
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn a_workspace_path_turned_into_a_symlink_since_sealing_is_refused() {
        let base = temp("swapped");
        let elsewhere = base.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("secret.txt"), "secret\n").unwrap();
        let sealed = base.join("sealed");
        std::os::unix::fs::symlink(&elsewhere, &sealed).unwrap();

        let target = base.join("target");
        let error = copy_local_directory(&sealed, &target).unwrap_err();

        assert!(
            error
                .to_string()
                .contains("changed since the task was created"),
            "{error}"
        );
        assert!(!target.exists());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn an_absolute_symlink_and_a_special_file_are_refused() {
        let base = temp("special");
        let source = base.join("source");
        fs::create_dir_all(source.join("dir")).unwrap();
        fs::write(source.join("dir/file.txt"), "x\n").unwrap();
        let source = source.canonicalize().unwrap();
        std::os::unix::fs::symlink(source.join("dir/file.txt"), source.join("abs")).unwrap();
        let error = copy_local_directory(&source, &base.join("t1")).unwrap_err();
        assert!(error.to_string().contains("is absolute"), "{error}");
        fs::remove_file(source.join("abs")).unwrap();

        let fifo = source.join("pipe");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());
        let error = copy_local_directory(&source, &base.join("t2")).unwrap_err();
        assert!(
            error.to_string().contains("neither a regular file"),
            "{error}"
        );
        let _ = fs::remove_dir_all(base);
    }

    // The admitted clone (R39) and one storage, one task. Cloning is what is
    // under test, and it is done by the `git` program (a runtime
    // prerequisite of the runner): the "remote" is a local bare repository.

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Runner Test",
                "-c",
                "user.email=runner@example.com",
            ])
            .args(args)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A bare "remote" with one commit, and that commit's id.
    fn origin(base: &Path) -> (std::path::PathBuf, String) {
        let work = base.join("origin-work");
        fs::create_dir_all(&work).unwrap();
        git(&work, &["-c", "init.defaultBranch=main", "init", "-q"]);
        fs::write(work.join("README.md"), "pinned\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "pinned"]);
        let bare = base.join("origin.git");
        git(
            base,
            &[
                "clone",
                "-q",
                "--bare",
                &work.display().to_string(),
                &bare.display().to_string(),
            ],
        );
        let head = git(&work, &["rev-parse", "HEAD"]);
        (bare, head)
    }

    const WORKFLOW: &str = r#"
schema: v2
name: one-step
version: 1
states:
  work:
    action:
      type: agent
      message: Do the work.
    choices:
      done: { next: completed }
  completed:
    description: Done.
terminal_states: { completed: completed }
"#;

    fn spec(workspace: TaskWorkspace) -> TaskLaunchSpec {
        let definition = crate::workflow::load_from_str(WORKFLOW).unwrap();
        TaskLaunchSpec::new(
            definition.id.clone(),
            definition.version,
            serde_json::json!({}),
            workspace,
            ResolvedEnvironment::harness_only("claude-code"),
            ResourceProfile::new(1000, 2048),
        )
        .with_definition(&definition)
        .unwrap()
    }

    fn unpinned(
        bare: &Path,
        git_ref: Option<&str>,
        ref_origin: Option<RefOrigin>,
    ) -> TaskWorkspace {
        TaskWorkspace::single(TaskRepository::new(
            "demo",
            TaskRepositorySource::Git(Box::new(GitIdentity {
                repository: Some("demo".to_string()),
                remote_url: bare.display().to_string(),
                commit: String::new(),
                git_ref: git_ref.map(str::to_string),
                ref_origin,
                credential: None,
            })),
        ))
    }

    fn task() -> TaskId {
        TaskId::parse("task-1").unwrap()
    }

    /// A workspace left unpinned at creation is pinned by the admitted
    /// clone: the remote's HEAD is resolved once, and that commit is the
    /// workspace, the marker and the Engine's base commit.
    #[test]
    fn an_unpinned_workspace_is_pinned_by_the_admitted_clone() {
        let base = temp("unpinned");
        let (bare, head) = origin(&base);
        let storage = TaskStorage::new(base.join("storage"));
        fs::create_dir_all(storage.root()).unwrap();
        let spec = spec(unpinned(&bare, None, None));

        let initialized = initialize(
            &storage,
            &storage.store(),
            &task(),
            &spec,
            None,
            &MountedSecrets::new(None),
            &GitClone::local_remotes_for_tests(),
        )
        .unwrap();

        assert_eq!(initialized, Initialization::Fresh);
        assert_eq!(
            git(&storage.repository_dir("demo"), &["rev-parse", "HEAD"]),
            head
        );
        let marker = storage.marker().unwrap().expect("the marker");
        assert_eq!(marker.workspace_commit.as_deref(), Some(head.as_str()));
        let workspace = super::super::workspace(&storage, &spec);
        assert_eq!(workspace.base_commit.as_deref(), Some(head.as_str()));
        assert_eq!(
            workspace.path,
            storage.repository_dir("demo").display().to_string(),
            "a single repository stays the directory the agent works in"
        );
        assert_eq!(
            workspace.root_dir(),
            storage.workspace_dir().display().to_string()
        );
        assert!(!storage.partial_clone_dir().exists());
        let _ = fs::remove_dir_all(base);
    }

    /// The branch a checkout is on, or `None` on a detached HEAD.
    fn current_branch(dir: &Path) -> Option<String> {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
            .output()
            .expect("run git");
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// A workflow starts its own branch from the one the task was started on,
    /// so the clone must sit on that branch (tracking the remote's), at the
    /// pinned commit — never on a detached HEAD.
    #[test]
    fn a_cloned_workspace_is_on_its_branch_not_on_a_detached_head() {
        let base = temp("on-branch");
        let (bare, head) = origin(&base);
        let work = base.join("origin-work");
        git(&work, &["switch", "-q", "-c", "feature"]);
        fs::write(work.join("feature.md"), "feature\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "feature"]);
        let feature = git(&work, &["rev-parse", "HEAD"]);
        git(
            &work,
            &["push", "-q", &bare.display().to_string(), "feature"],
        );

        let pinned = |commit: &str, git_ref: Option<&str>| {
            TaskWorkspace::single(TaskRepository::new(
                "demo",
                TaskRepositorySource::Git(Box::new(GitIdentity {
                    repository: Some("demo".to_string()),
                    remote_url: bare.display().to_string(),
                    commit: commit.to_string(),
                    git_ref: git_ref.map(str::to_string),
                    ref_origin: None,
                    credential: None,
                })),
            ))
        };
        let cases = [
            ("default", unpinned(&bare, None, None), "main", &head),
            ("main", unpinned(&bare, Some("main"), None), "main", &head),
            (
                "feature",
                unpinned(&bare, Some("feature"), None),
                "feature",
                &feature,
            ),
            ("pinned-default", pinned(&head, None), "main", &head),
            (
                "pinned-feature",
                pinned(&feature, Some("feature")),
                "feature",
                &feature,
            ),
        ];
        for (name, workspace, branch, commit) in cases {
            let storage = TaskStorage::new(base.join(format!("storage-{name}")));
            fs::create_dir_all(storage.root()).unwrap();

            initialize(
                &storage,
                &storage.store(),
                &task(),
                &spec(workspace),
                None,
                &MountedSecrets::new(None),
                &GitClone::local_remotes_for_tests(),
            )
            .unwrap();

            let checkout = storage.repository_dir("demo");
            assert_eq!(
                current_branch(&checkout).as_deref(),
                Some(branch),
                "{name}: the clone is on a detached HEAD or a wrong branch"
            );
            assert_eq!(&git(&checkout, &["rev-parse", "HEAD"]), commit, "{name}");
            assert_eq!(
                git(&checkout, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
                format!("origin/{branch}"),
                "{name}"
            );
        }
        let _ = fs::remove_dir_all(base);
    }

    /// A branch that does not exist fails the admitted clone, and the error
    /// says which setting named it; nothing is left behind.
    #[test]
    fn a_missing_branch_names_the_setting_it_came_from() {
        let base = temp("missing-branch");
        let (bare, _) = origin(&base);
        for (index, (ref_origin, words)) in [
            (
                Some(RefOrigin::Repository),
                "from the repository configuration",
            ),
            (None, "not found in repository"),
        ]
        .into_iter()
        .enumerate()
        {
            let storage = TaskStorage::new(base.join(format!("storage-{index}")));
            fs::create_dir_all(storage.root()).unwrap();
            let spec = spec(unpinned(&bare, Some("missing"), ref_origin));

            let error = initialize(
                &storage,
                &storage.store(),
                &task(),
                &spec,
                None,
                &MountedSecrets::new(None),
                &GitClone::local_remotes_for_tests(),
            )
            .unwrap_err();

            let message = error.to_string();
            assert!(matches!(error, RunnerError::Workspace(_)), "{message}");
            assert!(message.contains("missing"), "{message}");
            assert!(message.contains(words), "{message}");
            if ref_origin.is_none() {
                assert!(!message.contains("(z "), "{message}");
            }
            assert!(storage.marker().unwrap().is_none());
            assert!(!storage.workspace_dir().exists());
        }
        let _ = fs::remove_dir_all(base);
    }

    /// A storage that holds anything of somebody else's is never
    /// initialized, and the refusal names what it found.
    #[test]
    fn a_storage_that_is_not_empty_is_never_initialized() {
        let base = temp("not-empty");
        let storage = TaskStorage::new(base.join("storage"));
        fs::create_dir_all(storage.root()).unwrap();
        fs::write(storage.root().join("someone-elses-file"), "data").unwrap();
        let spec = spec(TaskWorkspace::none());

        let error = initialize(
            &storage,
            &storage.store(),
            &task(),
            &spec,
            None,
            &MountedSecrets::new(None),
            &GitClone::local_remotes_for_tests(),
        )
        .unwrap_err();

        assert!(matches!(error, RunnerError::ForeignStorage(_)), "{error}");
        assert!(error.to_string().contains("someone-elses-file"), "{error}");
        assert!(storage.marker().unwrap().is_none());
        assert!(storage
            .store()
            .load_task_launch_spec(&task())
            .unwrap()
            .is_none());
        assert!(storage.store().list_execution_ids().unwrap().is_empty());
        let _ = fs::remove_dir_all(base);
    }

    fn named(name: &str, bare: &Path) -> TaskRepository {
        let mut repository = TaskRepository::new(
            name,
            unpinned(bare, None, None).repositories.remove(0).source,
        );
        repository.branch = Some("main".to_string());
        repository
    }

    #[test]
    fn two_repositories_land_in_their_own_folders() {
        let base = temp("two");
        let (bare, head) = origin(&base);
        let storage = TaskStorage::new(base.join("storage"));
        fs::create_dir_all(storage.root()).unwrap();
        let spec = spec(TaskWorkspace {
            repositories: vec![named("code", &bare), named("docs", &bare)],
        });

        initialize(
            &storage,
            &storage.store(),
            &task(),
            &spec,
            None,
            &MountedSecrets::new(None),
            &GitClone::local_remotes_for_tests(),
        )
        .unwrap();

        for name in ["code", "docs"] {
            assert_eq!(
                git(&storage.repository_dir(name), &["rev-parse", "HEAD"]),
                head
            );
        }
        let workspace = super::super::workspace(&storage, &spec);
        assert_eq!(
            workspace.path,
            storage.repository_dir("code").display().to_string()
        );
        let paths = workspace.repository_paths();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths["docs"], storage.repository_dir("docs"));
        assert_eq!(workspace.repositories[1].branch.as_deref(), Some("main"));
        assert!(!workspace.repositories[1].primary);
        let _ = fs::remove_dir_all(base);
    }

    /// The first clone finished, the runner died before the second: the
    /// resumed initialization adopts the first and redoes the second, whose
    /// partial clone is debris.
    #[test]
    fn an_interrupted_second_clone_is_recovered_with_the_first_adopted() {
        let base = temp("recover");
        let (bare, head) = origin(&base);
        let storage = TaskStorage::new(base.join("storage"));
        fs::create_dir_all(storage.root()).unwrap();
        let spec = spec(TaskWorkspace {
            repositories: vec![named("code", &bare), named("docs", &bare)],
        });
        git(
            &base,
            &[
                "clone",
                "-q",
                &bare.display().to_string(),
                &storage.repository_dir("code").display().to_string(),
            ],
        );
        fs::create_dir_all(storage.partial_clone_dir()).unwrap();
        fs::write(storage.partial_clone_dir().join("half"), "x").unwrap();

        initialize(
            &storage,
            &storage.store(),
            &task(),
            &spec,
            None,
            &MountedSecrets::new(None),
            &GitClone::local_remotes_for_tests(),
        )
        .unwrap();

        for name in ["code", "docs"] {
            assert_eq!(
                git(&storage.repository_dir(name), &["rev-parse", "HEAD"]),
                head
            );
        }
        assert!(!storage.partial_clone_dir().exists());
        let _ = fs::remove_dir_all(base);
    }

    /// A replacement only moves a marker that belongs to this task; a
    /// marker of another task is a foreign storage, and neither the marker
    /// nor the copy changes. (The marker's launch is not checked: the copy
    /// check in `load_spec` is the guard, and an interrupted earlier refresh
    /// may have left the marker at a launch the copy never had.)
    #[test]
    fn a_replacement_is_refused_on_a_marker_of_another_task() {
        let base = temp("replace-foreign");
        let old = spec(TaskWorkspace::none());
        let new = old
            .clone()
            .with_environment(ResolvedEnvironment::harness_only("codex"));
        let replacement = AcceptedReplacement {
            replaced_digest: old.digest.clone(),
        };
        let cases = [
            (
                "another task at the replaced launch",
                InitializationMarker::new("task-2", &old.digest, None),
            ),
            (
                "another task at the new launch",
                InitializationMarker::new("task-2", &new.digest, None),
            ),
        ];
        for (name, marker) in cases {
            let storage = TaskStorage::new(base.join(name.replace(' ', "-")));
            fs::create_dir_all(storage.root()).unwrap();
            storage.prepare().unwrap();
            storage
                .store()
                .initialize_task_launch_spec(&task(), &old)
                .unwrap();
            storage.write_marker(&marker).unwrap();

            let error = initialize(
                &storage,
                &storage.store(),
                &task(),
                &new,
                Some(&replacement),
                &MountedSecrets::new(None),
                &GitClone::local_remotes_for_tests(),
            )
            .unwrap_err();

            assert!(
                matches!(error, RunnerError::ForeignStorage(_)),
                "{name}: {error}"
            );
            assert_eq!(storage.marker().unwrap().unwrap(), marker, "{name}");
            assert_eq!(
                storage.store().load_task_launch_spec(&task()).unwrap(),
                Some(old.clone()),
                "{name}"
            );
        }
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn an_unusable_or_repeated_repository_name_is_refused() {
        let base = temp("names");
        let (bare, _) = origin(&base);
        for names in [vec!["../x"], vec!["a", "a"]] {
            let storage = TaskStorage::new(
                base.join(format!("storage-{}", names.join("-").replace('/', "_"))),
            );
            fs::create_dir_all(storage.root()).unwrap();
            let spec = spec(TaskWorkspace {
                repositories: names.iter().map(|name| named(name, &bare)).collect(),
            });
            let error = initialize(
                &storage,
                &storage.store(),
                &task(),
                &spec,
                None,
                &MountedSecrets::new(None),
                &GitClone::local_remotes_for_tests(),
            )
            .unwrap_err();
            assert!(error.to_string().contains("folder name"), "{error}");
        }
        let _ = fs::remove_dir_all(base);
    }

    fn remote(url: &str, credential: Option<&str>) -> TaskWorkspace {
        TaskWorkspace::single(TaskRepository::new(
            "demo",
            TaskRepositorySource::Git(Box::new(GitIdentity {
                repository: Some("demo".to_string()),
                remote_url: url.to_string(),
                commit: String::new(),
                git_ref: None,
                ref_origin: None,
                credential: credential.map(|name| {
                    crate::domain::SecretReference::new(
                        name,
                        "git",
                        name,
                        crate::domain::SecretDelivery::Env("GIT_TOKEN".to_string()),
                    )
                }),
            })),
        ))
    }

    fn owned_host_keys() -> GitClone {
        GitClone {
            access: GitAccess::User,
            host_keys: Some(SshHostKeys {
                lines: vec!["git.example.com ssh-ed25519 AAAArecorded".to_string()],
                forget_command: "narsor-cli ssh-host-key forget".to_string(),
            }),
            local_remotes_for_tests: false,
        }
    }

    /// R4 on every controller: a remote outside the shared policy is
    /// refused before git runs, whatever controller trusts the task.
    #[test]
    fn a_file_remote_is_refused_before_git_runs() {
        let base = temp("file-remote");
        let storage = TaskStorage::new(base.join("storage"));
        fs::create_dir_all(storage.root()).unwrap();

        let error = initialize(
            &storage,
            &storage.store(),
            &task(),
            &spec(remote("file:///srv/repo.git", None)),
            None,
            &MountedSecrets::new(None),
            &GitClone::default(),
        )
        .unwrap_err();

        assert!(
            matches!(
                error,
                RunnerError::Workspace(WorkspaceError::RefusedRemote { .. })
            ),
            "{error}"
        );
        assert!(!storage.partial_clone_dir().exists(), "git never ran");
        let _ = fs::remove_dir_all(base);
    }

    /// Where the controller owns the host keys, the clone checks them
    /// strictly against the recorded lines alone, in a file on the runner's
    /// own part of the storage, and keeps the HOME's SSH config; the copy
    /// of an SSH key secret is never on task storage and is gone once the
    /// clone ends.
    #[test]
    fn an_ssh_clone_checks_the_recorded_host_keys_and_leaves_no_key_copy() {
        let base = temp("ssh-clone");
        let storage = TaskStorage::new(base.join("storage"));
        fs::create_dir_all(storage.root()).unwrap();
        let git = owned_host_keys();

        let setup = git.setup(&storage).unwrap();
        let known_hosts = storage.git_ssh_dir().join("known_hosts");
        assert_eq!(
            setup.ssh.known_hosts,
            Some(KnownHostsMode::Strict {
                file: known_hosts.clone()
            })
        );
        assert_eq!(
            fs::read_to_string(&known_hosts).unwrap(),
            "git.example.com ssh-ed25519 AAAArecorded\n"
        );
        let key_dir = setup.key_dir.clone().unwrap();
        assert!(!key_dir.starts_with(storage.root()));
        let command =
            crate::workspace::git_command_with(&["ls-remote"], &setup.access, &setup.ssh, None)
                .unwrap();
        let ssh = command
            .get_envs()
            .find(|(name, _)| *name == "GIT_SSH_COMMAND")
            .and_then(|(_, value)| value)
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap();
        assert!(ssh.contains("-o StrictHostKeyChecking=yes"), "{ssh}");
        assert!(
            ssh.contains(&format!("UserKnownHostsFile='{}'", known_hosts.display())),
            "{ssh}"
        );
        assert!(!ssh.contains("-F /dev/null"), "{ssh}");

        let secrets = base.join("secrets");
        fs::create_dir_all(&secrets).unwrap();
        fs::write(
            secrets.join("deploy-key"),
            "-----BEGIN OPENSSH PRIVATE KEY-----\ns3cret\n-----END OPENSSH PRIVATE KEY-----\n",
        )
        .unwrap();
        // Port 1 on this machine refuses at once.
        let error = initialize(
            &storage,
            &storage.store(),
            &task(),
            &spec(remote("ssh://git@127.0.0.1:1/a.git", Some("deploy-key"))),
            None,
            &MountedSecrets::new(Some(secrets)),
            &git,
        )
        .unwrap_err();
        assert!(!error.to_string().contains("s3cret"), "{error}");
        let copies = fs::read_dir(&key_dir).map_or(0, |entries| entries.count());
        assert_eq!(copies, 0, "no SSH key copy is left");
        let _ = fs::remove_dir_all(base);
    }

    /// A changed host key is named by the registered host, with the
    /// controller's forget command; an unknown one asks for a new start.
    #[test]
    fn a_host_key_problem_names_the_host_and_the_forget_command() {
        let keys = owned_host_keys().host_keys;
        let changed = HostKeyProblem::Changed {
            host: "git.example.com".to_string(),
            port: 2222,
        };
        let text = host_key_problem("demo", &changed, keys.as_ref());
        assert!(
            text.contains("[git.example.com]:2222")
                && text.contains("`narsor-cli ssh-host-key forget '[git.example.com]:2222'`"),
            "{text}"
        );

        let unknown = HostKeyProblem::Unknown {
            host: "git.example.com".to_string(),
            port: 22,
        };
        let text = host_key_problem("demo", &unknown, keys.as_ref());
        assert!(
            text.contains("git.example.com") && text.contains("start the task again"),
            "{text}"
        );
        assert!(!text.contains("forget"), "{text}");
    }
}
