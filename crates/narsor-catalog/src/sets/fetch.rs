//! The fetch of a shared catalog set: a shallow fetch of one ref into a
//! temporary folder, behind the [`SetFetcher`] trait.
//!
//! [`GitSetFetcher`] runs `git` on the owner's computer. Only the fetch step
//! has access to anything: the owner's git configuration, credential helpers
//! and SSH setup ([`crate::git::owner`]). Every other step runs without a
//! configuration. So a filter that the `.gitattributes` of the set names,
//! such as git-lfs, is not defined at the checkout: the file stays as it is
//! in the commit.
//!
//! The URL must be `https://` or an SSH remote, to any host
//! ([`check_git_remote`]), and no redirect is followed. That is a check of
//! the text as it is registered, before git starts, because this text is what
//! the owner agreed to and what `set.json` records. A `url.*.insteadOf` of
//! the owner can still change it: that is their own choice, and git applies
//! the limit to `https` and `ssh` again to the result.
//!
//! A fetch has no size limit. Each git command ends within a time limit:
//! [`FETCH_STEP_LIMIT`] for the fetch step, [`DEFAULT_COMMAND_LIMIT`] for
//! each other step. Only a fetch step that may ask a person has none. No
//! message carries the credentials of the URL.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use narsor_shared::cancel::CancelToken;
use narsor_shared::git::{check_git_remote, RemoteWording};
use thiserror::Error;

use crate::git::bounded_run::{run_bounded_until, Finished, Stopped};
use crate::git::command::{
    check_ref, check_remote, git_command_with, redact_credentials, redact_remote, GitAccess,
};
use crate::git::error::WorkspaceError;
use crate::git::git_ssh::GitSsh;
use crate::git::owner::{needed_an_answer, OwnerGit, Prompts, REPOSITORY_ENVS};

/// The time limit of each git command of a fetch but the fetch step.
pub const DEFAULT_COMMAND_LIMIT: Duration = Duration::from_secs(120);

/// The time limit of the fetch step, which downloads the commit.
pub const FETCH_STEP_LIMIT: Duration = Duration::from_secs(10 * 60);

/// Why a fetch did not give a commit. No message carries credentials.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FetchError {
    /// The URL or the ref is not one Narsor fetches with; git did not run.
    #[error("{0}")]
    Refused(String),
    /// A git command passed its time limit and was stopped.
    #[error("git {step} did not end within {} s and was stopped", .limit.as_secs())]
    TimedOut {
        /// The git command: `fetch`, `checkout`, ...
        step: &'static str,
        /// The time limit it passed.
        limit: Duration,
    },
    /// The caller cancelled the fetch, and its git is gone.
    #[error("the fetch was cancelled")]
    Cancelled,
    /// The git host gave no access without a question, and a fetch in the
    /// background does not ask. The text is what git said.
    #[error(
        "the git host needs an answer (a password, a passphrase or the check of a new host \
         key), and a check in the background does not ask; a manual check in a terminal can \
         ask: {0}"
    )]
    NeedsAnswer(String),
    /// Git ran and failed, or could not be run.
    #[error("{0}")]
    Failed(String),
}

/// Fetches one commit of a set repository into a folder.
pub trait SetFetcher: Send + Sync {
    /// Fetches `git_ref` (`None`: the default branch) of `url` into the
    /// empty folder `target` and checks it out. Returns the full id of the
    /// commit that is checked out.
    fn fetch(&self, url: &str, git_ref: Option<&str>, target: &Path) -> Result<String, FetchError>;
}

/// Whose access a fetch has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetAccess {
    /// The git setup of the person whose computer this is.
    Owner(Prompts),
    /// No access, but also a repository at a path on this disk: for tests.
    LocalPathsForTests,
}

/// The [`SetFetcher`] that runs `git`.
#[derive(Debug, Clone)]
pub struct GitSetFetcher {
    access: SetAccess,
    cancel: CancelToken,
}

impl GitSetFetcher {
    /// A fetcher on the owner's computer, with their git configuration and
    /// SSH agent: `https://` and SSH remotes only. `prompts` says whether git may ask.
    pub fn with_owner_access(prompts: Prompts) -> Self {
        Self {
            access: SetAccess::Owner(prompts),
            cancel: CancelToken::default(),
        }
    }

    /// The same fetcher, whose git `cancel` stops.
    pub fn cancelled_by(self, cancel: CancelToken) -> Self {
        Self { cancel, ..self }
    }

    /// A fetcher that also reads a repository at a path on this disk, for
    /// tests. It uses nothing of the user's git setup.
    pub fn for_local_tests() -> Self {
        Self {
            access: SetAccess::LocalPathsForTests,
            cancel: CancelToken::default(),
        }
    }

    /// Refuses a URL or a ref that is not fetched.
    fn check(&self, url: &str, git_ref: Option<&str>) -> Result<(), FetchError> {
        check_remote("", url).map_err(refusal)?;
        if self.access != SetAccess::LocalPathsForTests {
            check_git_remote(url, &RemoteWording::CATALOG_SET).map_err(FetchError::Refused)?;
        }
        if let Some(git_ref) = git_ref {
            check_ref("", git_ref).map_err(refusal)?;
        }
        Ok(())
    }

    /// `git <args>` in `target` with no access and no configuration.
    fn command(&self, target: &Path, args: &[&str]) -> Result<Command, FetchError> {
        let target = target.to_string_lossy();
        let mut all = vec!["-C", target.as_ref()];
        all.extend_from_slice(args);
        // No folder: also the attributes file of the HOME is not read.
        let home = PathBuf::from("/dev/null");
        let mut command = git_command_with(
            &all,
            &GitAccess::PinnedOnly { home },
            &GitSsh::default(),
            None,
        )
        .map_err(|error| FetchError::Refused(error.to_string()))?;
        for name in REPOSITORY_ENVS {
            command.env_remove(name);
        }
        // English messages, whatever the locale.
        command.env("LC_ALL", "C");
        if self.access == SetAccess::LocalPathsForTests {
            command.env("GIT_ALLOW_PROTOCOL", "https:file");
        }
        Ok(command)
    }

    /// Runs one git command in `target` within `limit`; its stdout.
    fn run(
        &self,
        step: &'static str,
        target: &Path,
        args: &[&str],
        url: &str,
        limit: Duration,
    ) -> Result<String, FetchError> {
        let ended = run_bounded_until(self.command(target, args)?, limit, &self.cancel);
        output_of(ended_by_itself(ended, step, limit)?, step, url)
    }

    /// The fetch step with the owner's access.
    fn fetch_as_owner(
        &self,
        prompts: Prompts,
        url: &str,
        wanted: &str,
        target: &Path,
    ) -> Result<(), FetchError> {
        let git =
            OwnerGit::read_until(target, prompts, self.cancel.clone()).map_err(|problem| {
                if self.cancel.is_cancelled() {
                    return FetchError::Cancelled;
                }
                FetchError::Failed(redact_remote(&problem, url))
            })?;
        let ended = git.run(&fetch_args(url, wanted), FETCH_STEP_LIMIT);
        let finished = ended_by_itself(ended, "fetch", FETCH_STEP_LIMIT)?;
        let needs_answer =
            prompts == Prompts::Never && !finished.success && needed_an_answer(&finished.stderr);
        match output_of(finished, "fetch", url) {
            Err(FetchError::Failed(reason)) if needs_answer => Err(FetchError::NeedsAnswer(reason)),
            other => other.map(drop),
        }
    }
}

/// The arguments that fetch the one commit `wanted` of `url`.
fn fetch_args<'a>(url: &'a str, wanted: &'a str) -> [&'a str; 8] {
    [
        "fetch",
        "--depth",
        "1",
        "--no-tags",
        "--quiet",
        "--",
        url,
        wanted,
    ]
}

fn ended_by_itself(
    ended: Result<Finished, Stopped>,
    step: &'static str,
    limit: Duration,
) -> Result<Finished, FetchError> {
    ended.map_err(|stopped| match stopped {
        Stopped::Cancelled => FetchError::Cancelled,
        Stopped::TimedOut => FetchError::TimedOut { step, limit },
        Stopped::Spawn(error) => FetchError::Failed(format!("could not run git: {error}")),
        Stopped::Wait(error) => FetchError::Failed(format!("could not wait for git: {error}")),
    })
}

/// The stdout of a git command, or why it failed, without the credentials
/// of `url`.
fn output_of(finished: Finished, step: &str, url: &str) -> Result<String, FetchError> {
    if !finished.success {
        return Err(FetchError::Failed(redact_remote(
            &finished.failure_text(Some(step)),
            url,
        )));
    }
    // No step of a fetch prints much; a cut answer is not trusted.
    if finished.stdout_cut {
        return Err(FetchError::Failed(format!(
            "the output of git {step} was too long"
        )));
    }
    Ok(finished.stdout.trim().to_string())
}

impl SetFetcher for GitSetFetcher {
    fn fetch(&self, url: &str, git_ref: Option<&str>, target: &Path) -> Result<String, FetchError> {
        self.check(url, git_ref)?;
        let local = |step, args: &[&str]| self.run(step, target, args, url, DEFAULT_COMMAND_LIMIT);

        local("init", &["init", "--quiet"])?;

        let wanted = git_ref.unwrap_or("HEAD");
        match self.access {
            SetAccess::Owner(prompts) => self.fetch_as_owner(prompts, url, wanted, target),
            SetAccess::LocalPathsForTests => {
                let args = fetch_args(url, wanted);
                self.run("fetch", target, &args, url, FETCH_STEP_LIMIT)
                    .map(drop)
            }
        }
        .map_err(|error| with_commit_advice(error, git_ref))?;

        local(
            "checkout",
            &["checkout", "--quiet", "--detach", "FETCH_HEAD"],
        )?;
        local("rev-parse", &["rev-parse", "HEAD"])
    }
}

fn refusal(error: WorkspaceError) -> FetchError {
    match error {
        WorkspaceError::UnsafeRemote { remote, reason, .. } => {
            FetchError::Refused(format!("the URL '{remote}' is refused: {reason}"))
        }
        WorkspaceError::UnsafeRef {
            git_ref, reason, ..
        } => FetchError::Refused(format!("the ref '{git_ref}' is refused: {reason}")),
        other => FetchError::Refused(redact_credentials(&other.to_string())),
    }
}

/// A failed fetch of a full commit id: some git hosts refuse it.
fn with_commit_advice(error: FetchError, git_ref: Option<&str>) -> FetchError {
    match (error, git_ref) {
        (FetchError::Failed(reason), Some(git_ref)) if is_full_commit_id(git_ref) => {
            FetchError::Failed(format!(
                "{reason}; a fetch of a full commit id needs a git host that allows it: \
                 use a branch or a tag"
            ))
        }
        (error, _) => error,
    }
}

fn is_full_commit_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}
