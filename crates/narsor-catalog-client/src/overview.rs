//! What a client renders: the state of the folder, the instance and the
//! approval at one moment. Every text is a [`Shown`].

use chrono::{DateTime, Utc};
use narsor_catalog::layout::CatalogItem;
use narsor_catalog::validate::ValidationProblem;
use narsor_protocol::controller::{
    CatalogueProblem, CatalogueVersionId, CatalogueVersionRecord, InstanceId, RuntimeKey,
};
use serde::{Deserialize, Serialize};

use crate::choice::Choice;
use crate::consent::Waiting;
use crate::differences::{source_label, CommitChange, ItemDifference, SourceDifferences};
use crate::job::JobView;
use crate::secrets::SecretNeed;
use crate::shown::Shown;

/// The state of one instance as this computer sees it.
#[derive(Debug, Clone, Serialize)]
pub struct Overview {
    pub instance: InstanceId,
    pub address: Shown,
    pub folder: Shown,
    /// `false`: there is no folder. The owner creates one or downloads the
    /// approved catalogue.
    pub has_folder: bool,
    /// Whether the folder has a file of a catalogue. `false` with a
    /// [`new address`](Self::new_address): the folder was not read.
    pub has_items: bool,
    /// Whether the owner has nothing yet: no folder, or an empty one that
    /// never had a catalogue. An empty folder with a [`base`](Self::base) is a
    /// catalogue whose items the owner removed.
    pub lacks_catalogue: bool,
    /// What the folder holds beside the catalogue.
    pub left_out: Vec<LeftOut>,
    /// The instance is known under another address. Until the owner accepts
    /// the new one, nothing else of this computer's state is used and there is
    /// no proposal (S7).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_address: Option<NewAddress>,
    /// `None`: no catalogue is approved yet.
    pub active: Option<VersionView>,
    /// Whether there is a previous version to restore.
    pub can_restore: bool,
    pub base: BaseView,
    /// The items that this folder and another computer changed. While there is
    /// one, no approval is possible (S2).
    pub conflicts: Vec<Conflict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsent: Option<UnsentView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check: Option<LastCheckView>,
    /// What an approval would do now; `None` without a folder and with a
    /// [`new address`](Self::new_address).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal: Option<Proposal>,
    /// The approval that runs in this program, or the last one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job: Option<JobView>,
    /// Each source with its configuration and state, whatever the selection
    /// takes: the own catalogue, the sets of `catalog-sets.yaml` in file
    /// order, then the approved sets that are no longer registered. Empty
    /// with a [`new address`](Self::new_address).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<SourceView>,
}

/// One source of the catalogue as the owner looks at it alone: what it is
/// and what an approval of it would change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceView {
    pub choice: Choice,
    pub label: Shown,
    /// The one state that the list shows.
    pub mark: SourceMark,
    pub config: SourceConfig,
    /// `false`: a set that is approved and no longer in `catalog-sets.yaml`.
    /// An approval of it removes it.
    pub is_registered: bool,
    /// The commit of a set in the active version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_commit: Option<Shown>,
    /// The commit of a set, before and after, when an approval changes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitChange>,
    /// What an approval of this source changes.
    pub items: Vec<ItemDifference>,
    /// The items with an open conflict.
    pub conflicts: Vec<Shown>,
    /// The names of the secrets that its items need a value for.
    pub secrets: Vec<Shown>,
    /// What waits for the owner's consent.
    pub consents: Vec<Shown>,
    /// The problems of its registration and of its files.
    pub problems: Vec<Shown>,
    /// A chosen set without a copy on this computer.
    pub never_fetched: bool,
    /// The last check that looked at this source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check: Option<LastCheckView>,
}

/// The state of a [`SourceView`], the first that applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceMark {
    /// An item of it has an open conflict.
    Conflict,
    /// A consent, a secret value, a fetch, or a problem of its registration,
    /// its files or its last check.
    NeedsAttention,
    /// An approval would change it.
    NewVersion,
    UpToDate,
}

impl SourceMark {
    /// The state as a person reads it.
    pub fn text(self) -> &'static str {
        match self {
            Self::Conflict => "conflict",
            Self::NeedsAttention => "needs attention",
            Self::NewVersion => "new version",
            Self::UpToDate => "up to date",
        }
    }
}

/// What a source is. It holds names and never a value of a secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceConfig {
    Own(OwnConfig),
    Set(SetConfig),
}

/// The own catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OwnConfig {
    pub folder: Shown,
    pub address: Shown,
}

/// The registration of a catalog set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetConfig {
    /// The host and path that git connects to, without a user name or a
    /// password.
    pub repository: Shown,
    /// `None`: the default branch.
    pub git_ref: Option<Shown>,
    pub file: Shown,
    /// The task secrets that its repositories may name.
    pub credentials: Vec<Shown>,
    /// The fetch secret that no part of the set may use.
    pub secret: Option<Shown>,
    /// `<component>.<slot>: <local path>`.
    pub local_files: Vec<Shown>,
}

/// An entry of the folder that is not a part of the catalogue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeftOut {
    pub path: Shown,
    pub reason: Shown,
}

/// The addresses of an instance that moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NewAddress {
    pub known: Shown,
    pub now: Shown,
}

/// A version of the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VersionView {
    pub number: u64,
    pub digest: Shown,
    pub activated_at: DateTime<Utc>,
}

impl From<&CatalogueVersionRecord> for VersionView {
    fn from(record: &CatalogueVersionRecord) -> Self {
        Self {
            number: record.id.number,
            digest: Shown::line(&record.id.manifest_digest),
            activated_at: record.activated_at,
        }
    }
}

/// How the folder relates to the active version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum BaseView {
    /// This folder was never approved from or downloaded to on this computer.
    /// All differences are shown, also those that another computer made.
    None,
    /// The folder is in step with the active version, except for own changes.
    Current { number: u64 },
    /// Another computer approved a newer version: merge it first.
    Newer { number: u64 },
    /// The server does not know the version of this folder: it has an older
    /// or another history. Nothing is written to the folder, and all
    /// differences are shown.
    OtherHistory { number: u64 },
}

/// One item that both sides changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Conflict {
    /// What [`resolve`](crate::CatalogueClient::resolve) takes.
    pub item: Shown,
    pub files: Vec<ConflictFile>,
}

/// One file of a [`Conflict`], with its text on each side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConflictFile {
    pub path: Shown,
    pub base: Option<Shown>,
    pub own: Option<Shown>,
    pub other: Option<Shown>,
}

/// A finished version that was not sent (S4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnsentView {
    pub built_at: DateTime<Utc>,
    /// The number of the version it was approved against.
    pub base: Option<u64>,
    /// Why it can only be discarded; `None`: it can be sent.
    pub refusal: Option<Shown>,
    /// The folder has other own files now. A send takes the approved ones.
    pub folder_differs: bool,
    /// What it changes in the active version; empty when it cannot be sent.
    pub sources: Vec<SourceDifferences>,
}

/// The last check for new versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastCheckView {
    pub at: DateTime<Utc>,
    pub problems: Vec<Shown>,
}

/// Names exactly what the owner saw. An approval carries it, and is refused
/// when it would do something else.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProposalId(pub(crate) String);

/// What an approval with the present selection does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Proposal {
    pub id: ProposalId,
    /// The digest of the staged directory.
    pub digest: String,
    /// Whether the approval changes anything.
    pub has_changes: bool,
    /// The only [blocker](Self::blockers) is that nothing changed.
    pub is_up_to_date: bool,
    /// Every source, the own folder first, also those without a change.
    pub sources: Vec<SourceDifferences>,
    pub images: Vec<ImageView>,
    /// New versions of tools and base images from the last check.
    pub upstream: Vec<UpstreamView>,
    /// The secrets that need a value from the owner (R12).
    pub secrets: Vec<SecretNeed>,
    /// The components that no runtime names: they have no effect.
    pub unused_components: Vec<Shown>,
    /// What this computer has no consent for.
    pub waiting: Vec<Waiting>,
    /// The slots of the components of the chosen catalog sets, with the
    /// owner's local path and what was read.
    pub local_files: Vec<LocalFileView>,
    /// The mappings in `catalog-sets.yaml` that no slot of the set uses.
    /// They block nothing.
    pub local_file_warnings: Vec<Shown>,
    /// Why the catalogue is not valid.
    pub problems: Vec<ProblemView>,
    /// Why the approval is refused now, except for a missing consent that the
    /// approval itself can bring. Empty: it is possible.
    pub blockers: Vec<Shown>,
}

impl Proposal {
    /// The consents that the confirmation of this proposal must bring: the
    /// approval runs their scripts.
    pub fn needed_consents(&self) -> impl Iterator<Item = &Waiting> {
        self.waiting
            .iter()
            .filter(|waiting| waiting.blocks_approval)
    }
}

/// One slot of a component of a catalog set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalFileView {
    /// The prefix of the set.
    pub set: Shown,
    /// The qualified name of the component.
    pub component: Shown,
    pub slot: Shown,
    /// Where the content goes, below the files of the component.
    pub target: Shown,
    /// The local path as the owner wrote it; `None`: no mapping.
    pub local_path: Option<Shown>,
    pub state: LocalFileState,
}

/// What became of one slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalFileState {
    /// The local path was read.
    Mapped,
    /// An optional slot without a mapping, or whose path does not exist: it
    /// is empty.
    UnmappedOptional,
    /// A required slot without a mapping, or whose path does not exist. It
    /// blocks the approval.
    Missing,
    /// The local path could not be used. It blocks the approval.
    Problem,
}

impl LocalFileState {
    /// The state as a person reads it.
    pub fn text(self) -> &'static str {
        match self {
            Self::Mapped => "mapped",
            Self::UnmappedOptional => "unmapped (optional)",
            Self::Missing => "missing",
            Self::Problem => "problem",
        }
    }
}

/// The image of one runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImageView {
    pub runtime: RuntimeKey,
    /// The name of the runtime for a person: `runtime-runner`, or
    /// `team/runtime-runner` for a set's.
    pub name: String,
    /// Why a new image is built; `None`: the present one stays.
    pub build: Option<Shown>,
}

/// The new versions for one runtime, an item of its own (S1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpstreamView {
    pub choice: Choice,
    pub changes: Vec<Shown>,
    /// The versions that could not be read, and why.
    pub unread: Vec<Shown>,
    pub is_selected: bool,
    /// The owner skipped exactly these changes.
    pub is_skipped: bool,
}

/// One reason why a catalogue cannot be approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProblemView {
    pub file: Shown,
    pub source: Shown,
    pub item: Option<Shown>,
    pub reason: Shown,
}

impl From<ValidationProblem> for ProblemView {
    fn from(problem: ValidationProblem) -> Self {
        Self {
            file: Shown::line(problem.file),
            source: source_label(&problem.source),
            item: problem.item.as_ref().map(shown_item),
            reason: Shown::text(problem.reason),
        }
    }
}

impl From<CatalogueProblem> for ProblemView {
    fn from(problem: CatalogueProblem) -> Self {
        use narsor_catalog::layout::CatalogSource;
        Self {
            file: Shown::line(problem.file),
            source: source_label(&match problem.set {
                Some(prefix) => CatalogSource::Set(prefix),
                None => CatalogSource::Own,
            }),
            item: problem
                .item
                .map(|item| Shown::line(format!("{} '{}'", item.kind, item.name))),
            reason: Shown::text(problem.reason),
        }
    }
}

fn shown_item(item: &CatalogItem) -> Shown {
    Shown::line(item.to_string())
}

/// What a return to the previous version changes (S6).
#[derive(Debug, Clone, Serialize)]
pub struct RestorePreview {
    /// What [`restore`](crate::CatalogueClient::restore) takes: the version
    /// that is active now.
    pub expected: CatalogueVersionId,
    /// The version whose content comes back, as a new version.
    pub previous: VersionView,
    pub sources: Vec<SourceDifferences>,
}

/// What a merge or a download did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MergeReport {
    /// The files that were written.
    pub written: Vec<Shown>,
    /// The files that were removed.
    pub removed: Vec<Shown>,
    /// The items that both sides changed. They stay as they are.
    pub conflicts: Vec<Shown>,
}
