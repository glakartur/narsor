//! Why an action was not done.

use narsor_api_client::api::{CatalogueWriteError, ClientError};
use narsor_shared::private_files::PrivateFileError;

use crate::shown::Shown;

/// Why an action was not done. Every text is safe to show.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Another program, or this one, works on the catalogue of the instance.
    #[error("a check, an approval or a merge of this instance is in progress")]
    Busy,
    /// The instance is known under another address (S7).
    #[error("the instance was known as {known} and is now {now}; accept the new address first")]
    NewAddress { known: Shown, now: Shown },
    /// The content is not the one that the owner saw.
    #[error("the content changed after it was shown; look at the new differences")]
    Changed,
    /// The action is not possible now, for these reasons.
    #[error("{}", list(.0))]
    Refused(Vec<Shown>),
    /// The id of a repository cannot be used, or is taken. It is apart from
    /// [`Self::Refused`] so that a form can show it at the id.
    #[error("{0}")]
    RepositoryId(Shown),
    /// A form was refused, and each problem names its field.
    #[error("{}", fields(.0))]
    Fields(Vec<FieldProblem>),
    /// The server gave no usable answer.
    #[error("{0}")]
    Server(Shown),
    /// A file of this computer could not be read or written.
    #[error("{0}")]
    Disk(Shown),
}

/// Why one field of a form cannot be used. `field` is the key that a form
/// shows the problem at: `prefix`, `url`, `ref`, `file`, `credentials`,
/// `local_files.<component>.<slot>` or `catalog-sets.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FieldProblem {
    pub field: String,
    pub reason: Shown,
}

impl FieldProblem {
    pub(crate) fn new(field: impl Into<String>, reason: impl AsRef<str>) -> Self {
        Self {
            field: field.into(),
            reason: Shown::line(reason),
        }
    }
}

impl std::fmt::Display for FieldProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.field, self.reason)
    }
}

fn fields(problems: &[FieldProblem]) -> String {
    let lines: Vec<String> = problems.iter().map(ToString::to_string).collect();
    lines.join("\n")
}

fn list(reasons: &[Shown]) -> String {
    let reasons: Vec<&str> = reasons.iter().map(Shown::as_str).collect();
    reasons.join("\n")
}

impl Error {
    pub(crate) fn refused(reason: impl AsRef<str>) -> Self {
        Self::Refused(vec![Shown::line(reason)])
    }

    /// The files that [`folder::apply`](crate::folder::apply) refused.
    pub(crate) fn not_written(refused: Vec<(String, String)>) -> Self {
        Self::Refused(
            refused
                .into_iter()
                .map(|(path, reason)| Shown::line(format!("{path}: {reason}")))
                .collect(),
        )
    }

    pub(crate) fn disk(error: impl ToString) -> Self {
        Self::Disk(Shown::line(error.to_string()))
    }
}

impl From<PrivateFileError> for Error {
    fn from(error: PrivateFileError) -> Self {
        Self::disk(error)
    }
}

impl From<ClientError> for Error {
    fn from(error: ClientError) -> Self {
        Self::Server(Shown::line(error.to_string()))
    }
}

impl From<CatalogueWriteError> for Error {
    fn from(error: CatalogueWriteError) -> Self {
        Self::Server(Shown::line(error.to_string()))
    }
}
