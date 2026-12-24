//! Why an operation on a workspace or a git remote was refused or failed.
//!
//! Here and not beside the provisioner, because the checks of a remote and a
//! ref ([`super::command`]) answer with it, and the repository registry of a
//! client uses them without an engine.

use std::io;
use std::path::PathBuf;

use narsor_model::domain::RefOrigin;
use thiserror::Error;

use super::command::redact_credentials;
use super::git_secret::GitSecretError;
use super::git_ssh::HostKeyProblem;

/// Result alias for every fallible workspace operation.
pub type Result<T> = std::result::Result<T, WorkspaceError>;

/// Errors produced while provisioning or cleaning up a workspace.
///
/// Every variant names the offending path or reference: like the persistence
/// layer, a workspace failure is diagnosed by looking at something on disk.
#[derive(Debug, Error)]
pub enum WorkspaceError {
    /// A filesystem operation failed.
    #[error("I/O error on '{path}': {source}")]
    Io {
        /// The path the operation was performed on.
        path: PathBuf,
        /// The underlying OS error.
        #[source]
        source: io::Error,
    },

    /// A `local` source path does not exist.
    ///
    /// Raised by the validation of the provisioner, i.e. at execution-creation
    /// time, never in the middle of an action.
    #[error("source path '{path}' for repository '{repository}' does not exist")]
    SourceNotFound {
        /// The path that was configured.
        path: PathBuf,
        /// The repository the path belongs to.
        repository: String,
    },

    /// A `local` source path exists but is not a directory.
    #[error("source path '{path}' for repository '{repository}' is not a directory")]
    SourceNotADirectory {
        /// The offending path.
        path: PathBuf,
        /// The repository the path belongs to.
        repository: String,
    },

    /// The requested git reference does not exist in the cloned repository.
    #[error(
        "git ref '{git_ref}'{origin} not found in repository '{repository}' ({detail})",
        origin = origin_note(*.origin)
    )]
    RefNotFound {
        /// The branch, tag or commit that was requested.
        git_ref: String,
        /// Where the name came from, when it is known.
        origin: Option<RefOrigin>,
        /// The repository the reference was looked up in.
        repository: String,
        /// What `git` said on stderr about the failed lookup.
        detail: String,
    },

    /// A `git` invocation failed for a reason other than a missing reference.
    ///
    /// Carries the whole story of the failure: which command was run, how it
    /// ended, and everything `git` printed on stderr. The stderr is the point
    /// — an authentication or ref-lookup failure is diagnosed by reading what
    /// git itself said about it.
    #[error(
        "git error on repository '{repository}': `git {}` failed with {}: {stderr}",
        .args.join(" "),
        .status.map(|code| format!("exit status {code}")).unwrap_or_else(|| "a signal".to_string())
    )]
    Git {
        /// The repository being operated on.
        repository: String,
        /// The arguments `git` was invoked with, without the `git` itself.
        args: Vec<String>,
        /// The exit status, or `None` when git was killed by a signal or
        /// could not be started at all.
        status: Option<i32>,
        /// Everything `git` wrote to stderr, trimmed.
        stderr: String,
    },

    /// A git remote that `git` would not read as a plain URL.
    #[error("repository '{repository}' has an unusable remote '{remote}': {reason}")]
    UnsafeRemote {
        /// The repository the remote belongs to.
        repository: String,
        /// The rejected remote.
        remote: String,
        /// Why it was rejected.
        reason: String,
    },

    /// A remote the shared remote policy refuses: not an `https://` or SSH
    /// remote. Refused before git runs.
    #[error("repository '{repository}': {reason}")]
    RefusedRemote {
        /// The repository the remote belongs to.
        repository: String,
        /// Why, naming the remote without its credentials.
        reason: String,
    },

    /// The git secret of a repository cannot be used (its format, its kind
    /// for the remote, or its file). The problem never holds the value.
    #[error("repository '{repository}': {source}")]
    GitSecret {
        /// The repository the secret belongs to.
        repository: String,
        /// Why the secret cannot be used.
        #[source]
        source: GitSecretError,
    },

    /// `ssh` refused the host key of the remote's host: it differs from the
    /// recorded one, or none is recorded under strict checking. The caller
    /// adds the command that forgets a recorded key.
    #[error("repository '{repository}': {problem}")]
    HostKey {
        /// The repository being cloned.
        repository: String,
        /// The host and what is wrong with its key.
        problem: HostKeyProblem,
    },

    /// A git reference that `git` would not read as a plain reference.
    #[error("repository '{repository}' has an unusable ref '{git_ref}': {reason}")]
    UnsafeRef {
        /// The repository the reference belongs to.
        repository: String,
        /// The rejected reference.
        git_ref: String,
        /// Why it was rejected.
        reason: String,
    },

    /// Two repositories in one request share a name, so they would collide.
    #[error("repository name '{name}' is used more than once in the same workspace")]
    DuplicateRepositoryName {
        /// The colliding name.
        name: String,
    },

    /// A repository name cannot be used as a directory name.
    #[error("repository name '{name}' is not a usable directory name")]
    InvalidRepositoryName {
        /// The offending name.
        name: String,
    },

    /// A workspace directory for this execution already exists.
    ///
    /// Never resolved by overwriting: the existing directory may hold an
    /// agent's work.
    #[error("workspace for execution '{execution_id}' already exists at '{path}'")]
    WorkspaceExists {
        /// The execution whose workspace collided.
        execution_id: String,
        /// The directory that already exists.
        path: PathBuf,
    },
}

impl WorkspaceError {
    /// Wraps an [`io::Error`] together with the path it happened on.
    pub fn io(path: impl Into<PathBuf>, source: io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }

    /// Wraps a failed `git` invocation together with the repository it
    /// happened on, keeping git's own stderr verbatim.
    pub fn git(
        repository: impl Into<String>,
        args: &[&str],
        status: Option<i32>,
        stderr: impl Into<String>,
    ) -> Self {
        Self::Git {
            repository: repository.into(),
            args: args.iter().map(|arg| redact_credentials(arg)).collect(),
            status,
            stderr: redact_credentials(stderr.into().trim()),
        }
    }
}

/// The words that say where a ref name came from; empty when that is unknown.
fn origin_note(origin: Option<RefOrigin>) -> String {
    origin
        .map(|origin| format!(" ({})", origin.describe()))
        .unwrap_or_default()
}
