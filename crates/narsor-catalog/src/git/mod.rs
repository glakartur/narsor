//! The `git` command-line tool as Narsor runs it for the catalogue and for
//! the workspaces of tasks.
//!
//! * [`command`] — the command, the access it has and the checks of remotes
//!   and refs;
//! * [`git_secret`] — a secret file as git gets it;
//! * [`git_ssh`] — the SSH command and the host key problems of `ssh`;
//! * [`owner`] — git with the owner's own access, for a set fetch of a client;
//! * [`bounded_run`] — a run with a time limit;
//! * [`error`] — why an operation was refused or failed.

pub mod bounded_run;
pub mod command;
pub mod error;
pub mod git_secret;
pub mod git_ssh;
pub mod owner;

pub use command::{git_command_with, GitAccess};
pub use error::WorkspaceError;
pub use git_secret::{GitSecretError, GitSecretKind, PreparedSecret};
pub use git_ssh::{host_key_problem, GitSsh, HostKeyProblem, KnownHostsMode};
pub use owner::Prompts;
