//! The branches a repository has on its remote, listed with `git ls-remote`.
//!
//! Git runs with the git setup of the server's user — its configuration,
//! credential helpers and SSH keys — the same access the clone of a task's
//! workspace has: the listing reads only remotes of the owner's registry,
//! behind the same owner gate as their registration. A remote that git
//! cannot read with that access answers with an error and the reason, never
//! with an empty list. The call never prompts and ends after a bounded time,
//! and nothing it returns or says carries the credentials of a remote URL.

use std::io::Read;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use thiserror::Error;

use super::remote_policy::without_credentials;
use crate::workspace::provisioner::{
    check_remote, git_command, redact_credentials, GitAccess, WorkspaceError,
};

pub const DEFAULT_LISTING_LIMIT: Duration = Duration::from_secs(20);

/// The most of git's answer that is read: a remote with more refs than this
/// is not a list a branch field can use.
const MAX_ANSWER_BYTES: u64 = 8 * 1024 * 1024;

const POLL_INTERVAL: Duration = Duration::from_millis(20);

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

pub trait BranchLister: Send + Sync {
    /// The names of the branches of `remote`, without the `refs/heads/`
    /// prefix. Tags and other refs are not branches.
    fn list_branches(&self, remote: &str) -> Result<Vec<String>, BranchListError>;
}

#[derive(Debug, Clone)]
pub struct GitBranchLister {
    limit: Duration,
}

impl GitBranchLister {
    pub fn new(limit: Duration) -> Self {
        Self { limit }
    }
}

impl Default for GitBranchLister {
    fn default() -> Self {
        Self::new(DEFAULT_LISTING_LIMIT)
    }
}

impl BranchLister for GitBranchLister {
    fn list_branches(&self, remote: &str) -> Result<Vec<String>, BranchListError> {
        check_listable(remote)?;
        let answer = run_with_limit(ls_remote_command(remote), self.limit)?;
        if !answer.success {
            return Err(BranchListError::Failed(failure_reason(&answer, remote)));
        }
        Ok(branch_names(&answer.stdout))
    }
}

/// The `git ls-remote --heads` command for `remote`, with the remote after
/// `--` so it is never read as an option. SSH runs in batch mode, so a
/// passphrase or an unknown host key fails the listing instead of waiting on
/// a terminal; a `GIT_SSH_COMMAND` or `GIT_SSH` the server has is kept.
pub fn ls_remote_command(remote: &str) -> Command {
    let mut command = git_command(&["ls-remote", "--heads", "--", remote], &GitAccess::User);
    if std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
        command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    command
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

struct Answer {
    success: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_with_limit(mut command: Command, limit: Duration) -> Result<Answer, BranchListError> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| BranchListError::Failed(format!("could not run git: {error}")))?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());

    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(BranchListError::TimedOut { limit });
            }
            Ok(None) => thread::sleep(POLL_INTERVAL),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(BranchListError::Failed(format!(
                    "could not wait for git: {error}"
                )));
            }
        }
    };
    let text = |reader: thread::JoinHandle<Vec<u8>>| {
        String::from_utf8_lossy(&reader.join().unwrap_or_default()).into_owned()
    };
    Ok(Answer {
        success: status.success(),
        code: status.code(),
        stdout: text(stdout),
        stderr: text(stderr),
    })
}

/// Reads a pipe on its own thread, so a full pipe never stops git.
fn drain(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(pipe) = pipe {
            let _ = pipe.take(MAX_ANSWER_BYTES).read_to_end(&mut bytes);
        }
        bytes
    })
}

fn failure_reason(answer: &Answer, remote: &str) -> String {
    let said = answer.stderr.trim();
    let reason = if said.is_empty() {
        match answer.code {
            Some(code) => format!("git exited with status {code}"),
            None => "git was stopped by a signal".to_string(),
        }
    } else {
        said.to_string()
    };
    // Git repeats the remote as it was written, and that may hold a token.
    redact_credentials(&reason.replace(remote, &without_credentials(remote)))
}

fn branch_names(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(_, name)| name.strip_prefix("refs/heads/"))
        .map(str::to_string)
        .collect()
}
