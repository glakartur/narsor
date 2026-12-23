//! Per-execution workspace lifecycle.
//!
//! Each execution works in its own directory tree under a configurable root,
//! laid out as `docs/dev/domain-model.md` §2.8 describes:
//!
//! ```text
//! {root}/tasks/{execution_id}/code/
//!     {primary_repo}/     -- read-write
//!     {secondary_repo}/   -- read-only
//! ```
//!
//! [`provisioner`] creates that tree (git clone or a copy of a local folder),
//! clears the write bits on every secondary repository, and tears the tree down
//! when the execution finishes — unless the caller asked to preserve it, or the
//! read-write repository still holds work that was never committed or pushed.
//!
//! The domain types describing a workspace live in [`crate::domain::workspace`];
//! this module only provisions them.

pub(crate) mod bounded_run;
pub mod checkpoint;
pub mod conductor_repos;
pub mod git_secret;
pub mod git_ssh;
pub mod known_hosts;
pub mod provisioner;
pub mod state;
pub mod task_git;

pub use checkpoint::{
    capture, materialise, Base, Capture, CaptureRequest, CheckpointError, MaterialiseRequest,
    CHECKPOINT_REF,
};
pub use git_secret::{GitSecretError, GitSecretKind, PreparedSecret};
pub use git_ssh::{host_key_problem, GitSsh, HostKeyProblem, KnownHostsMode};
pub use provisioner::{
    checked_out_commit, clone_pinned_commit, clone_pinned_commit_with, clone_resolving_ref,
    clone_resolving_ref_with, git_command_with, CleanupOutcome, CleanupPolicy, GitAccess, GitSetup,
    ProvisionedRepository, ProvisionedWorkspace, RepositorySource, RepositorySpec, WorkspaceError,
    WorkspaceProvisioner, WorkspaceRequest, CODE_DIR, TASKS_DIR,
};
pub use task_git::{task_git_config, GitConfigFile, SshFiles, TaskGitConfig, TaskGitWriter};
