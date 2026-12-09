//! The one error type of `narsor-admin`: a message for the administrator.

/// What went wrong, written for the administrator.
#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    /// `admin.yaml` is missing or wrong.
    #[error("admin configuration: {0}")]
    Config(String),
    /// An argument or an input file is refused.
    #[error("{0}")]
    Invalid(String),
    /// `helm`, `kubectl` or the cluster failed.
    #[error("{0}")]
    Cluster(String),
    /// A command did not reach its goal.
    #[error("{0}")]
    Failed(String),
}

/// The result of every `narsor-admin` operation.
pub type Result<T, E = AdminError> = std::result::Result<T, E>;
