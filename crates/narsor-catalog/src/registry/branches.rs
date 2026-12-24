//! The branches a repository has on its remote, listed with `git ls-remote`.
//!
//! | Entry | Access ([`ListingAccess`]) |
//! | --- | --- |
//! | registered by the owner | the server user's own git setup: configuration, credential helpers, SSH config, keys and agent |
//! | named by a shared catalog set | none of it: a private HOME, Narsor's isolated SSH command, the server's set known-hosts file |
//!
//! A set entry was written by the set's author, not by the owner, so its
//! remote must not reach the server user's own logins. A remote that git
//! cannot read with its access answers with an error and the reason, never
//! with an empty list. The call never prompts and ends after a bounded time,
//! and nothing it returns or says carries the credentials of a remote URL.

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use narsor_shared::cancel::CancelToken;
use narsor_shared::git::{check_git_remote, RemoteWording};
use thiserror::Error;

use crate::git::bounded_run::{run_bounded_until, Finished, Stopped};
use crate::git::command::{check_remote, git_command, git_command_with, redact_remote, GitAccess};
use crate::git::error::WorkspaceError;
use crate::git::git_ssh::{GitSsh, KnownHostsMode};

pub const DEFAULT_LISTING_LIMIT: Duration = Duration::from_secs(20);

#[derive(Debug, Error)]
pub enum BranchListError {
    /// The remote is not one this server lists, and git was not run.
    #[error("{0}")]
    Refused(String),
    #[error("git ls-remote did not answer within {} s", .limit.as_secs())]
    TimedOut { limit: Duration },
    /// Git ran and failed, or could not be run. The text has no credentials.
    #[error("could not list the branches: {0}")]
    Failed(String),
}

/// How much of the server user's own git setup a listing may use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListingAccess {
    /// All of it, for a repository the owner registered.
    User,
    /// None of it, for a repository a shared catalog set named: HOME is
    /// `home`, git speaks only `https` and `ssh`, and `ssh` uses no SSH
    /// config, agent or key of the user. Host keys are checked against
    /// `known_hosts`, the server's set file, and a new host is recorded
    /// there.
    Pinned {
        /// A HOME that holds nothing of the user's.
        home: PathBuf,
        /// The server's known-hosts file of the set fetch.
        known_hosts: PathBuf,
    },
}

pub trait BranchLister: Send + Sync {
    /// The names of the branches of `remote`, without the `refs/heads/`
    /// prefix, read with `access`. Tags and other refs are not branches.
    fn list_branches(
        &self,
        remote: &str,
        access: &ListingAccess,
    ) -> Result<Vec<String>, BranchListError>;
}

#[derive(Debug, Clone)]
pub struct GitBranchLister {
    limit: Duration,
    cancel: CancelToken,
}

impl GitBranchLister {
    pub fn new(limit: Duration) -> Self {
        Self {
            limit,
            cancel: CancelToken::default(),
        }
    }

    /// The same lister, whose git `cancel` stops: a client that ends must not
    /// leave a git behind that waits for a host.
    pub fn cancelled_by(self, cancel: CancelToken) -> Self {
        Self { cancel, ..self }
    }
}

impl Default for GitBranchLister {
    fn default() -> Self {
        Self::new(DEFAULT_LISTING_LIMIT)
    }
}

impl BranchLister for GitBranchLister {
    fn list_branches(
        &self,
        remote: &str,
        access: &ListingAccess,
    ) -> Result<Vec<String>, BranchListError> {
        check_listable(remote)?;
        let answer = run_with_limit(ls_remote_command(remote, access)?, self.limit, &self.cancel)?;
        if !answer.success {
            return Err(BranchListError::Failed(redact_remote(
                &answer.failure_text(None),
                remote,
            )));
        }
        Ok(branch_names(&answer.stdout))
    }
}

/// The `git ls-remote --heads` command for `remote` with `access`, with
/// the remote after `--` so it is never read as an option. SSH runs in
/// batch mode, so a passphrase or an unknown host key fails the listing
/// instead of waiting on a terminal. With the user's access, a
/// `GIT_SSH_COMMAND` or `GIT_SSH` the server has is kept; pinned access
/// refuses a remote that is not `https://` or SSH before git runs.
pub fn ls_remote_command(remote: &str, access: &ListingAccess) -> Result<Command, BranchListError> {
    let args = ["ls-remote", "--heads", "--", remote];
    let ListingAccess::Pinned { home, known_hosts } = access else {
        let mut command = git_command(&args, &GitAccess::User);
        if std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
            command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
        return Ok(command);
    };
    check_git_remote(remote, &RemoteWording::SET_REPOSITORY).map_err(BranchListError::Refused)?;
    for dir in [Some(home.as_path()), known_hosts.parent()]
        .into_iter()
        .flatten()
    {
        std::fs::create_dir_all(dir).map_err(|error| {
            BranchListError::Failed(format!("could not make '{}': {error}", dir.display()))
        })?;
    }
    let ssh = GitSsh {
        known_hosts: Some(KnownHostsMode::AcceptNew {
            file: known_hosts.clone(),
        }),
        isolate_user_ssh: true,
    };
    git_command_with(
        &args,
        &GitAccess::PinnedOnly { home: home.clone() },
        &ssh,
        None,
    )
    .map_err(|error| BranchListError::Refused(error.to_string()))
}

/// Refuses what git must not be asked about: an option and the `ext::`
/// transport.
fn check_listable(remote: &str) -> Result<(), BranchListError> {
    check_remote("", remote).map_err(|error| match error {
        WorkspaceError::UnsafeRemote { remote, reason, .. } => {
            BranchListError::Refused(format!("the remote '{remote}' is refused: {reason}"))
        }
        other => BranchListError::Refused(other.to_string()),
    })
}

fn run_with_limit(
    command: Command,
    limit: Duration,
    cancel: &CancelToken,
) -> Result<Finished, BranchListError> {
    run_bounded_until(command, limit, cancel).map_err(|stopped| match stopped {
        Stopped::TimedOut => BranchListError::TimedOut { limit },
        Stopped::Cancelled => BranchListError::Failed("git was cancelled".to_string()),
        Stopped::Spawn(error) => BranchListError::Failed(format!("could not run git: {error}")),
        Stopped::Wait(error) => BranchListError::Failed(format!("could not wait for git: {error}")),
    })
}

fn branch_names(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(_, name)| name.strip_prefix("refs/heads/"))
        .map(str::to_string)
        .collect()
}
