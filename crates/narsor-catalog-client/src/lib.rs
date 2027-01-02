//! The approval of a catalogue on the owner's computer, for `narsor-cli`,
//! the TUI and `narsor-web`.
//!
//! ```text
//! folder + fetched sets + approved versions of what is left out
//!   -> staged directory -> validation -> differences, consents
//!   -> confirmation of exactly that -> images -> one commit
//! ```
//!
//! [`CatalogueClient`] is the one state machine for the selection, the
//! conflicts, the consents, the unsent version and the job. A client renders
//! the [`Overview`] and calls the action the owner chose:
//!
//! ```no_run
//! # use narsor_catalog_client::*;
//! # async fn approve(client: CatalogueClient) -> Result<(), Error> {
//! let selection = Selection::default();
//! let overview = client.refresh(&selection).await?;
//! let Some(proposal) = overview.proposal else { return Ok(()) };
//! // Show `proposal.sources`, `images`, `waiting`, `blockers`; ask once.
//! let agreed: Vec<_> = proposal.waiting.iter().map(|item| item.id.clone()).collect();
//! client.approve(&proposal.id, &selection, &agreed).await?;
//! let result = client.wait_job().await;
//! # Ok(()) }
//! ```
//!
//! | Module | What it does |
//! | --- | --- |
//! | `folder` | collects the owner's folder, and is the only code that writes to it |
//! | `compose` | puts the chosen and the approved sources together |
//! | `draft` | stages, validates and compares: what an approval would do |
//! | `facts`, `differences` | what the files mean, and what changes by source |
//! | `consent` | what may run or be fetched on this computer |
//! | `merge` | the three-way comparison with another computer's version |
//! | `images` | when an image is needed, and the container engine that makes it |
//! | `owner_folder`, `example` | the edits of the folder that a client offers, and the example |
//! | `registrations_text` | changes one entry of `catalog-sets.yaml` as text and keeps the rest |
//! | `note` | whether the folder has changes without an approval |
//! | `set_editor` | adds or changes one set: the checks of a form, the read of the set file, and the save |
//! | `secrets` | which secrets the catalogue declares, which need a value, and where it is stored |
//! | `lines` | the comparison of two texts line by line |
//! | `local_files` | the owner's local files in the slots of set components, read only here |
//! | `signals` | the signals that end a client |
//! | `sources` | each source alone: its configuration, its state and its mark |
//! | `state` | what this computer remembers of an instance |
//! | `client`, `job` | the actions, the branches of a repository of a set, and the running approval |
//! | `shown` | the only type of text that leaves this crate for a display |

mod choice;
mod client;
mod compose;
mod consent;
mod differences;
mod draft;
mod error;
mod example;
mod facts;
mod files;
mod folder;
pub mod images;
mod job;
mod lines;
mod local_files;
mod merge;
mod note;
mod overview;
mod owner_folder;
mod registrations_text;
mod secrets;
mod server;
mod set_editor;
mod shown;
mod signals;
mod sources;
mod state;

pub use choice::{Choice, Selection};
pub use client::{owner_fetcher, CatalogueClient, CheckScope, ClientOptions, FetcherFor};
pub use consent::{ConsentId, ConsentKind, Waiting, WaitingText};
pub use differences::{
    Change, CommitChange, FileDifference, ItemDifference, SecretDifference, SourceDifferences,
};
pub use error::{Error, FieldProblem};
pub use example::ExampleReport;
pub use job::{JobResult, JobStep, JobView};
pub use lines::{LineKind, ShownLine};
pub use narsor_catalog::git::owner::Prompts;
pub use note::FolderNote;
pub use overview::{
    BaseView, Conflict, ConflictFile, ImageView, LastCheckView, LeftOut, LocalFileState,
    LocalFileView, MergeReport, NewAddress, Overview, OwnConfig, ProblemView, Proposal, ProposalId,
    RestorePreview, SetConfig, SourceConfig, SourceMark, SourceView, UnsentView, UpstreamView,
    VersionView,
};
pub use owner_folder::{NewRepository, OwnerFolder, RepositoryChange};
pub use secrets::{DeclaredSecret, LocalSecrets, SecretNeed};
pub use server::CatalogueServer;
pub use set_editor::{
    OpenedSet, SavedSet, SetForm, SetPreview, SetRead, SetSecret, SetStamp, SlotView,
};
pub use shown::Shown;
pub use signals::{StopSignal, StopSignals};
pub use state::{unsent_images, CatalogueStatePaths};
