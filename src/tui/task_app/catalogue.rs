//! The catalogue of the owner (S1–S7): what waits for an approval, and the
//! approval itself.
//!
//! The rules are in [`narsor_catalog_client`]; this module decides what the
//! TUI offers and when. Everything that reads the folder, the server or git
//! is a job ([`super::background`]) with a key of its own, so no key press
//! waits for a slow host and no action runs twice at once:
//!
//! | [`CatalogueJob`] | what |
//! | --- | --- |
//! | `Note` | the cheap look at the folder (R23) |
//! | `Read` | the present state with the differences for the selection |
//! | `Check` | the fetch of the sets and the new versions; it never asks |
//! | `Approval` | the approval or the send that runs, until its result |
//! | `Change` | one short action: a merge, a consent, a restore… |
//! | `Repository` | an edit of a repository in the folder |
//! | `SetEditor` | one step of the set editor: open, read the set file, agree, save |
//! | `SetSecret` | the value of a secret that the set editor sends to the instance |
//!
//! *Catalogue* is a main view (`Alt+5`) that is listed only when the TUI has a
//! catalogue client. It has three panels, and `Tab` moves the focus round
//! them:
//!
//! | panel | what it shows |
//! | --- | --- |
//! | Sets | `local`, then each catalog set, each with one mark |
//! | Details | the selected source; with the focus on Actions, the running approval, the report of the last action, or the whole state that an approval takes |
//! | Actions | every action of the present state, or after `Enter` on a set only that set's, with its own approval and check |
//!
//! Leaving the view stops nothing, and it comes back as it was left. What
//! changes something asks first, in the same view, under the complete text
//! that the answer is about. The question keeps the identity of what the
//! owner saw ([`Asked`]). A read in the background closes it only when
//! exactly that changed, and says so.
//!
//! The TUI owns the terminal, so git never asks here ([`Prompts::Never`]).
//! `narsor-cli catalog check` is where it can.

use std::fmt::Write as _;
use std::future::Future;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use narsor_catalog_client::{
    BaseView, CatalogueClient, CheckScope, Choice, Conflict, ConsentId, ConsentKind, Error,
    FolderNote, JobResult, JobStep, JobView, LastCheckView, LineKind, NewAddress, Overview,
    Prompts, Proposal, ProposalId, RestorePreview, Selection, SourceMark, SourceView, UnsentView,
    VersionView,
};
use narsor_protocol::controller::{CatalogueVersionId, RuntimeKey};
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use ratatui::Frame;
use tokio::sync::watch;

use crate::cli::catalog_text::{self as text, Marked};

use super::super::chooser::{self, Chooser, ChooserAction, ChooserItem, ListMouse};
use super::super::diff;
use super::super::keymap::{self, Action, Context};
use super::super::scroll::ScrollState;
use super::super::style::{Role, Styles};
use super::actions::{Confirmation, Confirmed, Overlay};
use super::background::{JobKey, Outcome};
use super::layout::SPLIT_MIN_WIDTH;
use super::notify::Severity;
use super::set_editor::SetEditor;
use super::{Request, TaskApp, View};

/// Where the owner finds the view, for a text on the bar.
const PLACE: &str = "Catalogue in the view menu";

/// The jobs of the catalogue. One of each runs at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum CatalogueJob {
    Note,
    Read,
    Check,
    Approval,
    Change,
    Repository,
    SetEditor,
    SetSecret,
}

impl CatalogueJob {
    /// The name in the problem log.
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Note => "Catalogue — look at the folder",
            Self::Read => "Catalogue — read the state",
            Self::Check => "Catalogue — check for new versions",
            Self::Approval => "Catalogue — approval",
            Self::Change => "Catalogue — action",
            Self::Repository => "Repositories — change the folder",
            Self::SetEditor => "Catalogue — set editor",
            Self::SetSecret => "Catalogue — send a secret",
        }
    }
}

pub(super) const fn key(job: CatalogueJob) -> JobKey {
    JobKey::Catalogue(job)
}

/// What a read tells on the bar when it is back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Announce {
    Nothing,
    /// The start: what the owner must decide before anything else.
    Start,
    /// After a check in the background: also new versions.
    Check,
}

/// What the TUI knows of the catalogue.
pub(super) struct Catalogue {
    client: CatalogueClient,
    /// How old the last check may be at the start; `None`: no check.
    interval: Option<Duration>,
    /// What the owner takes into an approval with every action shown.
    selection: Selection,
    /// The source that the Actions panel is limited to: its read takes that
    /// source alone. The owner's own selection stays for later.
    limit: Option<Choice>,
    /// The last state that was read, and the selection it was read for.
    seen: Option<(Selection, Box<Overview>)>,
    /// Why the last read failed.
    failure: Option<String>,
    /// Something changed while a read ran: its answer can be too old.
    read_again: bool,
    announce: Announce,
    has_folder: bool,
    note: Option<FolderNote>,
    job: Option<JobView>,
    /// What the last action did, for the view.
    report: String,
    /// The number of the last editor that was opened: the answer of a job
    /// belongs to the editor that started it, and to none that came after.
    pub(super) editor_seq: u64,
}

impl Catalogue {
    /// What the present read takes: the limited source alone, or the
    /// owner's selection.
    fn effective(&self) -> Selection {
        match &self.limit {
            Some(choice) => Selection::only(choice),
            None => self.selection.clone(),
        }
    }

    /// The state for the present selection; `None` while it is being read.
    fn current(&self) -> Option<&Overview> {
        let effective = self.effective();
        self.seen
            .as_ref()
            .filter(|(selection, _)| *selection == effective)
            .map(|(_, overview)| &**overview)
    }

    /// The sources of the last read, whatever its selection: their state does
    /// not depend on it.
    pub(super) fn sources(&self) -> &[SourceView] {
        self.seen
            .as_ref()
            .map_or(&[], |(_, overview)| overview.sources.as_slice())
    }
}

/// What an action did: the line on the bar and the text of the view.
struct Done {
    notice: String,
    report: String,
}

impl Done {
    fn new(notice: impl Into<String>) -> Self {
        Self {
            notice: notice.into(),
            report: String::new(),
        }
    }

    fn with_report(self, report: String) -> Self {
        Self { report, ..self }
    }
}

// ---------------------------------------------------------------------
// The view
// ---------------------------------------------------------------------

/// One entry of the view.
#[derive(Debug, Clone, PartialEq)]
enum Entry {
    CancelApproval,
    AcceptAddress,
    SendUnsent,
    DiscardUnsent,
    Download,
    CreateExample,
    Resolve(Conflict),
    Merge,
    Approve,
    Agree(ConsentId),
    /// Takes the part into the approval, or leaves it out.
    Take(Choice, bool),
    /// Skips the new versions for a runtime, as this proposal shows them.
    SkipUpstream(ProposalId, RuntimeKey),
    Check,
    /// Checks one source alone.
    CheckSource(Choice),
    Restore,
}

/// What a question is about, as the owner saw it.
#[derive(Debug, Clone)]
enum Asked {
    Address(NewAddress),
    Send(UnsentView),
    Discard(UnsentView),
    Resolve(Conflict),
    Merge(Option<VersionView>),
    Approve {
        seen: ProposalId,
        selection: Selection,
        agreed: Vec<ConsentId>,
    },
    Agree {
        id: ConsentId,
        selection: Selection,
    },
    Restore {
        expected: CatalogueVersionId,
        number: u64,
    },
}

impl Asked {
    /// Whether `overview` still has exactly what the owner saw.
    fn is_same(&self, overview: &Overview) -> bool {
        let is_same_unsent = |seen: &UnsentView| {
            overview
                .unsent
                .as_ref()
                .is_some_and(|now| now.built_at == seen.built_at && now.refusal == seen.refusal)
        };
        let proposal = overview.proposal.as_ref();
        match self {
            Self::Address(seen) => overview.new_address.as_ref() == Some(seen),
            Self::Send(seen) | Self::Discard(seen) => is_same_unsent(seen),
            Self::Resolve(seen) => overview.conflicts.contains(seen),
            Self::Merge(seen) => {
                matches!(overview.base, BaseView::Newer { .. }) && overview.active == *seen
            }
            Self::Approve { seen, .. } => proposal.is_some_and(|now| now.id == *seen),
            Self::Agree { id, .. } => {
                proposal.is_some_and(|now| now.waiting.iter().any(|waiting| waiting.id == *id))
            }
            Self::Restore { expected, .. } => overview.active.as_ref().is_some_and(|active| {
                active.number == expected.number
                    && active.digest.as_str() == expected.manifest_digest
            }),
        }
    }
}

#[derive(Debug, Clone)]
struct Question {
    heading: &'static str,
    /// It stands under the text, so it is visible at every scroll position.
    question: String,
    asked: Asked,
}

/// The panel of the catalogue view that has the keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogueFocus {
    Sets,
    Details,
    Actions,
}

impl CatalogueFocus {
    /// The next panel for `Tab`, or the one before for `Shift+Tab`.
    fn step(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::Sets, true) | (Self::Actions, false) => Self::Details,
            (Self::Details, true) | (Self::Sets, false) => Self::Actions,
            (Self::Actions, true) | (Self::Details, false) => Self::Sets,
        }
    }
}

/// One row of the Sets panel.
#[derive(Debug, Clone, PartialEq)]
struct SetRow {
    choice: Choice,
    label: String,
    mark: SourceMark,
}

/// Where the last frame drew the panels, for the mouse.
#[derive(Debug, Clone, Copy, Default)]
struct Drawn {
    sets: Rect,
    /// The first row of the Sets list that was drawn.
    first_set: usize,
    details: Rect,
}

/// The content of the catalogue view.
#[derive(Debug, Clone)]
pub struct CatalogueDialog {
    focus: CatalogueFocus,
    sets: Vec<SetRow>,
    /// The selected row of `sets`.
    set: usize,
    /// The label of the source that the Actions panel is limited to.
    limit: Option<String>,
    text: LongText,
    entries: Vec<Entry>,
    chooser: Chooser,
    question: Option<Question>,
    drawn: Drawn,
    /// The editor of a catalog set, while it is open. It takes the view.
    pub(super) editor: Option<Box<SetEditor>>,
}

impl CatalogueDialog {
    fn new() -> Self {
        Self {
            focus: CatalogueFocus::Sets,
            sets: Vec::new(),
            set: 0,
            limit: None,
            text: LongText::default(),
            entries: Vec::new(),
            chooser: Chooser::new(Vec::new()),
            question: None,
            drawn: Drawn::default(),
            editor: None,
        }
    }

    /// The editor of a catalog set, while it is open.
    pub fn editor(&self) -> Option<&SetEditor> {
        self.editor.as_deref()
    }

    /// The panel with the keys.
    pub fn focus(&self) -> CatalogueFocus {
        self.focus
    }

    /// The labels of the Sets panel, each with the text of its mark.
    pub fn sets(&self) -> Vec<(String, &'static str)> {
        let rows = self.sets.iter();
        rows.map(|row| (row.label.clone(), row.mark.text()))
            .collect()
    }

    /// The label of the selected row of the Sets panel.
    pub fn selected_source(&self) -> Option<&str> {
        self.selected_set().map(|row| row.label.as_str())
    }

    /// The title of the Actions panel.
    pub fn actions_title(&self) -> String {
        match &self.limit {
            Some(label) => format!(" Actions · {label} "),
            None => " Actions ".to_string(),
        }
    }

    /// The source that the Sets panel has selected: its choice and whether
    /// `catalog-sets.yaml` still has it.
    pub(super) fn selected_source_choice(&self) -> Option<Choice> {
        self.selected_set().map(|row| row.choice.clone())
    }

    fn selected_set(&self) -> Option<&SetRow> {
        self.sets.get(self.set)
    }

    /// Moves the focus, and the Details panel shows what goes with it.
    pub(super) fn move_focus(&mut self, to: CatalogueFocus) {
        let shows_operation = |focus| focus == CatalogueFocus::Actions;
        if shows_operation(to) != shows_operation(self.focus) && self.question.is_none() {
            self.text = LongText::default();
        }
        self.focus = to;
    }

    /// Selects row `index` of the Sets panel.
    fn select_set(&mut self, index: usize) {
        let index = index.min(self.sets.len().saturating_sub(1));
        if index != self.set && self.focus != CatalogueFocus::Actions && self.question.is_none() {
            self.text = LongText::default();
        }
        self.set = index;
    }

    /// Shows the rows of a new read. The selection stays on its source.
    fn set_sets(&mut self, rows: Vec<SetRow>) {
        let selected = self.selected_set().map(|row| row.choice.clone());
        self.set = rows
            .iter()
            .position(|row| Some(&row.choice) == selected.as_ref())
            .unwrap_or(0);
        self.sets = rows;
    }

    /// The entries of the present state.
    pub fn chooser(&self) -> &Chooser {
        &self.chooser
    }

    /// The complete text, also the part that is scrolled out of view.
    pub fn text(&self) -> &str {
        self.text.text.as_str()
    }

    /// The question that is open.
    pub fn question(&self) -> Option<&str> {
        self.question.as_ref().map(|it| it.question.as_str())
    }

    /// The keys that apply now.
    pub(super) fn context(&self) -> Context {
        if let Some(editor) = &self.editor {
            return editor.context();
        }
        match (&self.question, self.focus) {
            (Some(_), _) => Context::CatalogueConfirm,
            (None, CatalogueFocus::Sets) => Context::CatalogueSets,
            (None, CatalogueFocus::Details) => Context::CatalogueDetails,
            (None, CatalogueFocus::Actions) => Context::CatalogueActions,
        }
    }

    /// Shows the entries of a new state. The cursor stays on its entry.
    fn set_entries(&mut self, entries: Vec<(Entry, ChooserItem)>) {
        let selected = self.entries.get(self.chooser.selected());
        let index = entries
            .iter()
            .position(|(entry, _)| Some(entry) == selected)
            .unwrap_or(0);
        let (entries, items) = entries.into_iter().unzip();
        self.entries = entries;
        self.chooser = Chooser::new(items).selecting(index);
    }

    fn ask(
        &mut self,
        heading: &'static str,
        text: Marked,
        question: impl Into<String>,
        asked: Asked,
    ) {
        self.text = LongText::default();
        self.text.set(text);
        self.question = Some(Question {
            heading,
            question: question.into(),
            asked,
        });
    }

    /// A notch or a click: on the sources, the entries, or the text. A click
    /// gives its panel the focus.
    pub(super) fn on_mouse(&mut self, mouse: ListMouse, column: u16, row: u16) {
        let at = Position::new(column, row);
        if self.question.is_none() && self.drawn.sets.contains(at) {
            let index = match mouse {
                ListMouse::WheelUp => self.set.saturating_sub(1),
                ListMouse::WheelDown => self.set + 1,
                ListMouse::Click => {
                    self.move_focus(CatalogueFocus::Sets);
                    self.drawn.first_set + usize::from(row - self.drawn.sets.y)
                }
            };
            if index < self.sets.len() {
                self.select_set(index);
            }
            return;
        }
        if self.question.is_none() && self.chooser.on_mouse(mouse, column, row) {
            if mouse == ListMouse::Click {
                self.move_focus(CatalogueFocus::Actions);
            }
            return;
        }
        match mouse {
            ListMouse::WheelUp => self.text.on_action(Action::Up),
            ListMouse::WheelDown => self.text.on_action(Action::Down),
            ListMouse::Click if self.question.is_none() && self.drawn.details.contains(at) => {
                self.move_focus(CatalogueFocus::Details);
            }
            ListMouse::Click => {}
        }
    }
}

/// A text that is wrapped to the view and scrolled by screen rows. Nothing
/// of it is cut: the owner agrees to what it says.
#[derive(Debug, Clone, Default)]
pub(super) struct LongText {
    text: Marked,
    pub(super) rows: Vec<String>,
    /// The kind of each of `rows`: a wrapped line keeps the kind of its line.
    kinds: Vec<LineKind>,
    /// The width that `rows` were made for; 0: none yet.
    width: usize,
    pub(super) scroll: ScrollState,
}

impl LongText {
    pub(super) fn as_str(&self) -> &str {
        self.text.as_str()
    }

    pub(super) fn set(&mut self, text: Marked) {
        if self.text != text {
            self.text = text;
            self.width = 0;
        }
    }

    /// Wraps for an area of `width` × `height` and keeps the position.
    pub(super) fn fit(&mut self, width: usize, height: usize) {
        if self.width != width.max(1) {
            self.width = width.max(1);
            self.rows.clear();
            self.kinds.clear();
            let kinds = self.text.kinds();
            for (line, kind) in self.text.as_str().lines().zip(kinds) {
                for row in wrap(line, self.width) {
                    self.rows.push(row);
                    self.kinds.push(kind);
                }
            }
        }
        self.scroll.set_viewport(height);
        self.scroll.clamp(self.rows.len());
    }

    pub(super) fn on_action(&mut self, action: Action) {
        let total = self.rows.len();
        match action {
            Action::Down => self.scroll.line_down(total),
            Action::Up => self.scroll.line_up(total),
            Action::PageDown => self.scroll.page_down(total),
            Action::PageUp => self.scroll.page_up(total),
            Action::Top => self.scroll.to_top(),
            Action::Bottom => self.scroll.to_bottom(total),
            _ => {}
        }
    }

    pub(super) fn has_more_below(&self) -> bool {
        self.scroll.offset() + self.scroll.viewport() < self.rows.len()
    }
}

/// The rows of `line` in `width` columns, by the width a terminal gives each
/// character. A row that continues a line is indented more than the line: the
/// text of a file then never stands where this program writes.
pub(super) fn wrap(line: &str, width: usize) -> Vec<String> {
    let line = line.replace('\t', "    ");
    let indent = line.len() - line.trim_start_matches(' ').len() + 2;
    let indent = " ".repeat(indent.min(width / 2));
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    let mut buffer = [0; 4];
    for character in line.chars() {
        let cells = Span::raw(&*character.encode_utf8(&mut buffer)).width();
        if used + cells > width && used > 0 {
            rows.push(std::mem::replace(&mut row, indent.clone()));
            used = indent.len();
        }
        row.push(character);
        used += cells;
    }
    rows.push(row);
    rows
}

// ---------------------------------------------------------------------
// The texts
// ---------------------------------------------------------------------

/// The text of the view without a question.
fn window_text(catalogue: &Catalogue, is_approving: bool) -> Marked {
    let mut out = Marked::default();
    if let Some(failure) = &catalogue.failure {
        let _ = writeln!(out, "The state cannot be read: {failure}\n");
    }
    if let (true, Some(job)) = (is_approving, &catalogue.job) {
        out.push_str(&job_text(job));
        return out;
    }
    if !catalogue.report.is_empty() {
        let _ = writeln!(out, "{}\n", catalogue.report.trim());
    }
    let Some(overview) = catalogue.current() else {
        if catalogue.failure.is_none() {
            out.push_str("The state is being read…\n");
        }
        return out;
    };
    out.push_str(&text::header(overview));
    if overview.new_address.is_some() {
        out.push_str(&text::new_address(overview));
        return out;
    }
    if let Some(unsent) = &overview.unsent {
        out.push_marked(text::marked_unsent(unsent));
        return out;
    }
    if overview.lacks_catalogue {
        out.push_str("\nThere is no catalogue in the folder.\n");
        out.push_str(match overview.active {
            Some(_) => {
                "Next: download the approved catalogue, or create an example and change it.\n"
            }
            None => "Next: create an example, change it, and approve it here.\n",
        });
        return out;
    }
    for conflict in &overview.conflicts {
        out.push_str(&text::conflict_texts(conflict));
    }
    if !overview.conflicts.is_empty() {
        out.push_str(
            "  Edit your file until it is what you want, then choose \"Resolve\" for the item.\n",
        );
    } else if matches!(overview.base, BaseView::Newer { .. }) {
        out.push_str(
            "\nYour folder does not have the changes of the newer version. Merge it first.\n",
        );
    }
    if let Some(proposal) = &overview.proposal {
        out.push_marked(text::marked_proposal(overview, proposal, false));
        if proposal.is_up_to_date {
            out.push_str("\nNothing waits for an approval: the active version is the same.\n");
        } else {
            out.push_str(&text::blockers(&proposal.blockers));
        }
    }
    out.push_str(&check_text(overview.last_check.as_ref()));
    out
}

/// The text of the Details panel for the source `choice`.
fn source_text(catalogue: &Catalogue, choice: Option<&Choice>) -> Marked {
    let mut out = Marked::default();
    if let Some(failure) = &catalogue.failure {
        let _ = writeln!(out, "The state cannot be read: {failure}\n");
    }
    let sources = catalogue.sources();
    let found = sources
        .iter()
        .find(|source| Some(&source.choice) == choice)
        .or_else(|| sources.first());
    match found {
        Some(source) => out.push_marked(text::marked_source(source)),
        None if catalogue.seen.is_some() => {
            out.push_str("Nothing to show before the address of the instance is accepted.\n");
        }
        None if catalogue.failure.is_none() => out.push_str("The state is being read…\n"),
        None => {}
    }
    out
}

fn job_text(job: &JobView) -> String {
    let step = match job.step {
        JobStep::Images => "the images are built and pushed",
        JobStep::Sending => "the version is being sent; it cannot be cancelled any more",
        JobStep::Finished => "finished",
    };
    let mut out = format!("The approval runs: {step}.\n\n");
    for line in &job.output {
        let _ = writeln!(out, "  {line}");
    }
    out
}

fn check_text(check: Option<&LastCheckView>) -> String {
    let Some(check) = check else {
        return "\nNever checked for new versions.\n".to_string();
    };
    let mut out = format!("\nLast check for new versions: {}\n", text::time(check.at));
    out.push_str(&text::check_problems(&check.problems));
    if !check.problems.is_empty() {
        out.push_str(
            "  Git cannot ask for a password, a passphrase or a host key here. When it needs an \
             answer, run `narsor-cli catalog check` in a terminal.\n",
        );
    }
    out
}

/// The note about the folder (R23), for the bar and the new-task form.
fn note_text(note: &FolderNote) -> String {
    match note {
        FolderNote::NotApproved => "your folder is not approved yet".to_string(),
        FolderNote::Changed { items } => format!(
            "your folder has changes without an approval ({}), and tasks use the approved \
             catalogue",
            text::some_items(items)
        ),
    }
}

/// The new versions and the consents that a check can bring, for the
/// owner's `selection`. The state of each source does not depend on the
/// selection of the read, so a limit of the Actions panel hides no news.
fn has_news(overview: &Overview, selection: &Selection) -> bool {
    overview.proposal.as_ref().is_some_and(|proposal| {
        let mut sources = overview.sources.iter();
        let mut upstream = proposal.upstream.iter();
        !proposal.waiting.is_empty()
            || upstream.any(|item| {
                !item.changes.is_empty() && !item.is_skipped && selection.includes(&item.choice)
            })
            || sources.any(|source| {
                selection.includes(&source.choice)
                    && (!source.consents.is_empty()
                        || source.choice != Choice::Own && !source.items.is_empty())
            })
    })
}

/// What the owner must decide before they can approve anything.
fn first_decision(overview: &Overview) -> Option<&'static str> {
    if overview.new_address.is_some() {
        Some("the instance has another address than before: accept it first")
    } else if overview.unsent.is_some() {
        Some("an approved version was built and not sent: send or discard it")
    } else if overview.active.is_none() && overview.lacks_catalogue {
        Some("the instance has no approved catalogue, and your folder is empty: create an example")
    } else if !overview.conflicts.is_empty() {
        Some("items changed here and on another computer: resolve the conflicts")
    } else if matches!(overview.base, BaseView::Newer { .. }) {
        Some("another computer approved a newer version: merge it into your folder")
    } else {
        None
    }
}

// ---------------------------------------------------------------------
// The entries
// ---------------------------------------------------------------------

/// What can be done in the state `overview`, in the order in which the
/// questions of `narsor-cli catalog approve` come.
fn entries(
    overview: &Overview,
    selection: &Selection,
    is_checking: bool,
) -> Vec<(Entry, ChooserItem)> {
    let item = ChooserItem::new;
    let mut out = Vec::new();
    if overview.new_address.is_some() {
        out.push((
            Entry::AcceptAddress,
            item(
                "Accept the new address",
                "Nothing that this computer stored about the instance is used before that.",
            ),
        ));
        return out;
    }
    if let Some(unsent) = &overview.unsent {
        if unsent.refusal.is_none() {
            out.push((
                Entry::SendUnsent,
                item(
                    "Send the finished version",
                    "Sends the version that you approved, without a build. Leave the view to \
                     decide later.",
                ),
            ));
        }
        out.push((
            Entry::DiscardUnsent,
            item(
                "Discard the finished version",
                "Forgets it. Your folder does not change.",
            )
            .irreversible(),
        ));
        return out;
    }
    let restore = overview.can_restore.then(|| {
        (
            Entry::Restore,
            item(
                "Restore the previous version",
                "Shows what the previous version changes, and asks. Your folder does not change.",
            ),
        )
    });
    if overview.lacks_catalogue {
        if overview.active.is_some() {
            out.push((
                Entry::Download,
                item(
                    "Download the approved catalogue",
                    "Writes it into your folder. No downloaded script runs before you agree.",
                ),
            ));
        }
        out.push((
            Entry::CreateExample,
            item(
                "Create an example",
                "Writes an example into your folder. The instance uses nothing of it before an \
                 approval.",
            ),
        ));
        out.extend(restore);
        return out;
    }
    for conflict in &overview.conflicts {
        out.push(resolve_entry(conflict));
    }
    if overview.conflicts.is_empty() && matches!(overview.base, BaseView::Newer { .. }) {
        out.push(merge_entry());
    }
    if let Some(proposal) = &overview.proposal {
        out.extend(proposal_entries(proposal, selection, is_checking));
    }
    let check = item(
        "Check for new versions",
        "Fetches the catalog sets and reads the versions of the tools, in the background. Only \
         what you agreed to is fetched or run.",
    );
    out.push((
        Entry::Check,
        match is_checking {
            true => check.unavailable("a check runs"),
            false => check,
        },
    ));
    out.extend(restore);
    out
}

fn proposal_entries(
    proposal: &Proposal,
    selection: &Selection,
    is_checking: bool,
) -> Vec<(Entry, ChooserItem)> {
    let mut out = Vec::new();
    if !proposal.is_up_to_date {
        let approve = ChooserItem::new(
            "Approve",
            "Shows everything that changes and asks once. Then the images are built and the \
             whole version becomes active.",
        );
        let blocker = proposal.blockers.first().map(|blocker| blocker.to_string());
        let blocker = blocker.or_else(|| is_checking.then(|| "a check runs".to_string()));
        out.push((
            Entry::Approve,
            match blocker {
                Some(blocker) => approve.unavailable(blocker),
                None => approve,
            },
        ));
    }
    for waiting in &proposal.waiting {
        out.push(consent_entry(waiting));
    }
    let take = |choice: &Choice, label: String| {
        let takes = selection.includes(choice);
        let (mark, description) = if takes {
            ("[x]", "A part of the approval. Choose it to leave it out.")
        } else {
            (
                "[ ]",
                "Left out: its approved version stays. Choose it to take it.",
            )
        };
        (
            Entry::Take(choice.clone(), !takes),
            ChooserItem::new(format!("{mark} {label}"), description),
        )
    };
    for source in &proposal.sources {
        out.push(take(&source.choice, source.label.to_string()));
    }
    for news in proposal.upstream.iter().filter(|it| !it.changes.is_empty()) {
        let Choice::Upstream(runtime) = &news.choice else {
            continue;
        };
        if news.is_skipped {
            continue;
        }
        out.push(take(
            &news.choice,
            format!("new versions for {}", news.choice),
        ));
        out.push((
            Entry::SkipUpstream(proposal.id.clone(), runtime.clone()),
            ChooserItem::new(
                format!("Skip these versions for {}", news.choice),
                "Hides exactly these versions until others come.",
            ),
        ));
    }
    out
}

/// The actions of the source `row` alone: its own ones, then its approval
/// and its check. `overview` was read for that source alone.
fn limited_entries(
    overview: &Overview,
    row: &SourceView,
    selection: &Selection,
    is_checking: bool,
) -> Vec<(Entry, ChooserItem)> {
    // What stops every approval is decided first, as without a limit.
    if overview.new_address.is_some() || overview.unsent.is_some() || overview.lacks_catalogue {
        return entries(overview, selection, is_checking);
    }
    let label = row.label.to_string();
    let mut out = Vec::new();
    let takes = selection.includes(&row.choice);
    let (mark, description) = if takes {
        (
            "[x]",
            "A part of the approval of every source. Choose it to leave it out.",
        )
    } else {
        (
            "[ ]",
            "Left out of the approval of every source: its approved version stays. Choose it to \
             take it.",
        )
    };
    out.push((
        Entry::Take(row.choice.clone(), !takes),
        ChooserItem::new(format!("{mark} {label}"), description),
    ));
    if let Some(proposal) = &overview.proposal {
        let source = proposal
            .sources
            .iter()
            .find(|source| source.choice == row.choice)
            .map(|source| &source.label);
        for waiting in &proposal.waiting {
            if Some(&waiting.source) != source {
                continue;
            }
            out.push(consent_entry(waiting));
        }
    }
    if row.choice == Choice::Own {
        for conflict in &overview.conflicts {
            out.push(resolve_entry(conflict));
        }
        if overview.conflicts.is_empty() && matches!(overview.base, BaseView::Newer { .. }) {
            out.push(merge_entry());
        }
    }
    if let Some(proposal) = &overview.proposal {
        let approve = ChooserItem::new(
            format!("Approve {label}"),
            "Shows what changes in this source and asks once. The other sources keep their \
             approved version.",
        );
        let blocker = proposal.blockers.first().map(|blocker| blocker.to_string());
        let blocker = blocker.or_else(|| is_checking.then(|| "a check runs".to_string()));
        out.push((
            Entry::Approve,
            match blocker {
                Some(blocker) => approve.unavailable(blocker),
                None => approve,
            },
        ));
    }
    let description = match row.choice {
        Choice::Own => {
            "Reads the new versions of the tools and the base images, in the \
                        background. No catalog set is fetched."
        }
        _ => "Fetches this catalog set alone, in the background. No version of a tool is read.",
    };
    let check = ChooserItem::new(format!("Check {label} for new versions"), description);
    let check = if !row.is_registered {
        check.unavailable("the set is no longer in catalog-sets.yaml")
    } else if is_checking {
        check.unavailable("a check runs")
    } else {
        check
    };
    out.push((Entry::CheckSource(row.choice.clone()), check));
    out
}

fn consent_entry(waiting: &narsor_catalog_client::Waiting) -> (Entry, ChooserItem) {
    let (label, description) = match waiting.kind {
        ConsentKind::FetchRepository => (
            format!("Consent: fetch {}", waiting.source),
            "Shows the repository and asks whether git may connect to it with your access.",
        ),
        ConsentKind::RunScripts => (
            format!("Consent: scripts of {}", waiting.item),
            "Shows all files and asks whether the scripts may run on this computer.",
        ),
    };
    (
        Entry::Agree(waiting.id.clone()),
        ChooserItem::new(label, description),
    )
}

fn resolve_entry(conflict: &Conflict) -> (Entry, ChooserItem) {
    (
        Entry::Resolve(conflict.clone()),
        ChooserItem::new(
            format!("Resolve {}", conflict.item),
            "Shows the three texts and asks: your file, as it is now, is the one to approve.",
        ),
    )
}

fn merge_entry() -> (Entry, ChooserItem) {
    (
        Entry::Merge,
        ChooserItem::new(
            "Merge the newer version",
            "Writes its changes into your folder. Your own changes stay.",
        ),
    )
}

// ---------------------------------------------------------------------
// The application's part
// ---------------------------------------------------------------------

impl TaskApp {
    /// Shows the catalogue of `client`. A last check that is older than
    /// `interval` is repeated at the start; `None`: never by itself.
    pub fn with_catalogue(mut self, client: CatalogueClient, interval: Option<Duration>) -> Self {
        self.catalogue = Some(Catalogue {
            has_folder: client.owner_folder().exists(),
            client,
            interval,
            selection: Selection::default(),
            limit: None,
            seen: None,
            failure: None,
            read_again: false,
            announce: Announce::Nothing,
            note: None,
            job: None,
            report: String::new(),
            editor_seq: 0,
        });
        self
    }

    /// Whether this TUI has a catalogue client: the one predicate that the
    /// view menu, `Alt+5` and the switch of views ask.
    pub fn has_catalogue(&self) -> bool {
        self.catalogue.is_some()
    }

    /// The content of the catalogue view, while it is shown.
    pub fn catalogue_dialog(&self) -> Option<&CatalogueDialog> {
        match &self.view {
            View::Catalogue(dialog) => Some(dialog),
            _ => None,
        }
    }

    pub(super) fn catalogue_dialog_mut(&mut self) -> Option<&mut CatalogueDialog> {
        match &mut self.view {
            View::Catalogue(dialog) => Some(dialog),
            _ => None,
        }
    }

    /// The keys that apply while the catalogue view is shown.
    pub(super) fn catalogue_context(&self) -> Option<Context> {
        self.catalogue_dialog().map(CatalogueDialog::context)
    }

    pub(super) fn catalogue_client(&self) -> Option<CatalogueClient> {
        self.catalogue.as_ref().map(|it| it.client.clone())
    }

    /// Whether this computer has the folder of the owner. Without it nothing
    /// that changes the folder is offered (R18).
    pub(super) fn has_catalogue_folder(&self) -> bool {
        self.catalogue.as_ref().is_some_and(|it| it.has_folder)
    }

    /// Whether something waits for the owner: the marker in the view menu.
    pub(super) fn catalogue_needs_attention(&self) -> bool {
        self.catalogue.as_ref().is_some_and(|catalogue| {
            let waits = catalogue.seen.as_ref().is_some_and(|(_, overview)| {
                first_decision(overview).is_some() || has_news(overview, &catalogue.selection)
            });
            waits || catalogue.note.is_some()
        })
    }

    /// The note for the new-task form (R23).
    pub(super) fn folder_note(&self) -> Option<String> {
        let note = self.catalogue.as_ref()?.note.as_ref()?;
        Some(format!("Note: {} ({PLACE})", note_text(note)))
    }

    /// Whether an approval or a send runs.
    pub fn is_approving(&self) -> bool {
        self.background.is_running(&key(CatalogueJob::Approval))
    }

    // -----------------------------------------------------------------
    // Reading
    // -----------------------------------------------------------------

    /// The start of the interface: the note about the folder, the state, and
    /// one check when the last one is old.
    pub fn start_catalogue(&mut self) {
        let Some(catalogue) = &mut self.catalogue else {
            return;
        };
        catalogue.announce = Announce::Start;
        let (client, interval) = (catalogue.client.clone(), catalogue.interval);
        self.start_folder_note(true);
        self.start_catalogue_read();
        self.background.start(key(CatalogueJob::Check), async move {
            let checked = client.check_if_due(interval).await;
            Outcome::new(move |app: &mut TaskApp| app.on_background_check(checked))
        });
    }

    /// Looks whether the folder has changes without an approval. `tells`: the
    /// bar says it too.
    pub(super) fn start_folder_note(&mut self, tells: bool) {
        let Some(client) = self.catalogue_client() else {
            return;
        };
        self.background.start(key(CatalogueJob::Note), async move {
            let folder = client.owner_folder();
            let has_folder = tokio::task::spawn_blocking(move || folder.exists()).await;
            let note = client.folder_note().await;
            Outcome::new(move |app: &mut TaskApp| {
                let Some(catalogue) = &mut app.catalogue else {
                    return;
                };
                if let Ok(has_folder) = has_folder {
                    catalogue.has_folder = has_folder;
                }
                // Without an answer the last note stays: it is a hint.
                let Ok(note) = note else { return };
                catalogue.note = note;
                app.sync_folder_note();
                if tells {
                    app.announce_catalogue(false);
                }
            })
        });
    }

    /// Reads the state for the present selection.
    pub(super) fn start_catalogue_read(&mut self) {
        let Some(catalogue) = &mut self.catalogue else {
            return;
        };
        if self.background.is_running(&key(CatalogueJob::Read)) {
            catalogue.read_again = true;
            return;
        }
        catalogue.read_again = false;
        let (client, selection) = (catalogue.client.clone(), catalogue.effective());
        self.background.start(key(CatalogueJob::Read), async move {
            let read = client.refresh(&selection).await;
            Outcome::new(move |app: &mut TaskApp| app.on_catalogue_read(selection, read))
        });
    }

    /// The period of the task list also keeps the shown view up to date.
    pub(super) fn refresh_open_catalogue(&mut self) {
        // A read that runs is new enough for this.
        if self.catalogue_dialog().is_some()
            && !self.background.is_running(&key(CatalogueJob::Read))
        {
            self.start_catalogue_read();
        }
    }

    fn on_catalogue_read(&mut self, selection: Selection, read: Result<Overview, Error>) {
        let Some(catalogue) = &mut self.catalogue else {
            return;
        };
        let mut tells = None;
        match read {
            Ok(overview) => {
                catalogue.failure = None;
                catalogue.has_folder = overview.has_folder;
                // An answer that is already old leaves it to the next one.
                if !catalogue.read_again && catalogue.announce != Announce::Nothing {
                    tells = Some(std::mem::replace(
                        &mut catalogue.announce,
                        Announce::Nothing,
                    ));
                }
                catalogue.seen = Some((selection, Box::new(overview)));
            }
            Err(error) => catalogue.failure = Some(error.to_string()),
        }
        let effective = catalogue.effective();
        let is_old = catalogue.read_again
            || catalogue
                .seen
                .as_ref()
                .is_some_and(|(selection, _)| *selection != effective);
        if let Some(tells) = tells {
            self.announce_catalogue(tells == Announce::Check);
        }
        self.close_old_question();
        self.sync_catalogue_dialog();
        if is_old {
            self.start_catalogue_read();
        }
    }

    /// Says on the bar what waits for the owner. The bar shows one message, so
    /// each one says all that is known; `with_news`: also new versions.
    fn announce_catalogue(&mut self, with_news: bool) {
        let Some(catalogue) = &self.catalogue else {
            return;
        };
        let overview = catalogue.seen.as_ref().map(|(_, overview)| &**overview);
        let decision = overview.and_then(first_decision).map(str::to_string);
        let news = (with_news
            && overview.is_some_and(|overview| has_news(overview, &catalogue.selection)))
        .then(|| "new versions or scripts wait for you".to_string());
        let note = catalogue.note.as_ref().map(note_text);
        let parts: Vec<String> = [decision, news, note].into_iter().flatten().collect();
        if !parts.is_empty() {
            self.notify(Severity::Warning, format!("{} ({PLACE})", parts.join("; ")));
        }
    }

    /// Closes the open question when what it is about is not there any more
    /// as the owner saw it, and says why.
    fn close_old_question(&mut self) {
        let Some((_, overview)) = self.catalogue.as_ref().and_then(|it| it.seen.as_ref()) else {
            return;
        };
        let is_old = self
            .catalogue_dialog()
            .and_then(|dialog| dialog.question.as_ref())
            .is_some_and(|question| !question.asked.is_same(overview));
        if !is_old {
            return;
        }
        let reason = "The question was closed: the content changed after it was shown. Look at \
                      the new state.";
        self.end_question();
        self.report_catalogue(reason.to_string());
        self.notify(Severity::Warning, reason);
    }

    fn end_question(&mut self) {
        if let Some(dialog) = self.catalogue_dialog_mut() {
            dialog.question = None;
            dialog.text = LongText::default();
        }
    }

    pub(super) fn report_catalogue(&mut self, report: String) {
        // The report stands at the start of the text.
        if let (false, Some(dialog)) = (report.is_empty(), self.catalogue_dialog_mut()) {
            if dialog.question.is_none() {
                dialog.text = LongText::default();
            }
        }
        if let Some(catalogue) = &mut self.catalogue {
            catalogue.report = report;
        }
        self.sync_catalogue_dialog();
    }

    /// Shows the present state in the view. An open question keeps its
    /// text.
    pub(super) fn sync_catalogue_dialog(&mut self) {
        let is_approving = self.is_approving();
        let is_checking = self.background.is_running(&key(CatalogueJob::Check));
        let (Some(catalogue), View::Catalogue(dialog)) = (&self.catalogue, &mut self.view) else {
            return;
        };
        let rows = catalogue.sources().iter().map(|source| SetRow {
            choice: source.choice.clone(),
            label: source.label.to_string(),
            mark: source.mark,
        });
        dialog.set_sets(rows.collect());
        let limited = catalogue.limit.as_ref().and_then(|choice| {
            let sources = catalogue.sources().iter();
            sources.clone().find(|source| source.choice == *choice)
        });
        dialog.limit = catalogue.limit.as_ref().map(|choice| match limited {
            Some(source) => source.label.to_string(),
            None => choice.to_string(),
        });
        let shows_operation = dialog.focus == CatalogueFocus::Actions;
        // While a new selection is read the old text stays, with its place.
        let is_waiting =
            !is_approving && catalogue.failure.is_none() && catalogue.current().is_none();
        let keeps_text = dialog.question.is_some() || is_waiting && !dialog.text().is_empty();
        if dialog.question.is_none() && !shows_operation {
            let choice = dialog.selected_set().map(|row| row.choice.clone());
            dialog.text.set(source_text(catalogue, choice.as_ref()));
        } else if !keeps_text {
            // The output of a build moves on under the reader who is at its
            // end, and stays for one who scrolled back.
            let follows = is_approving && !dialog.text.has_more_below();
            dialog.text.set(window_text(catalogue, is_approving));
            if follows {
                dialog.text.scroll.set_offset(usize::MAX, usize::MAX);
            }
        }
        let shown = match (is_approving, &catalogue.job, catalogue.current()) {
            (true, job, _) => {
                let cancel = ChooserItem::new(
                    "Cancel the approval",
                    "Stops the build. Nothing is sent, and the previous version stays active.",
                );
                vec![(
                    Entry::CancelApproval,
                    match job {
                        Some(job) if job.can_cancel => cancel,
                        Some(_) => cancel.unavailable("the version is being sent"),
                        None => cancel.unavailable("the approval is being prepared"),
                    },
                )]
            }
            (false, _, Some(overview)) => match limited {
                Some(row) => limited_entries(overview, row, &catalogue.selection, is_checking),
                None => entries(overview, &catalogue.selection, is_checking),
            },
            // The entries stay while a new selection is read, so the cursor
            // does too; none of them acts on the old state.
            (false, _, None) => return,
        };
        dialog.set_entries(shown);
    }

    // -----------------------------------------------------------------
    // The check
    // -----------------------------------------------------------------

    fn on_background_check(&mut self, checked: Result<Option<LastCheckView>, Error>) {
        match checked {
            Ok(None) => {}
            Ok(Some(_)) => {
                if let Some(catalogue) = &mut self.catalogue {
                    catalogue.announce = Announce::Check;
                }
                self.start_catalogue_read();
            }
            Err(error) => self.notify(
                Severity::Warning,
                format!("the check for new versions failed: {error}"),
            ),
        }
        self.sync_catalogue_dialog();
    }

    fn start_check(&mut self, scope: CheckScope) {
        let Some(client) = self.catalogue_client() else {
            return;
        };
        let what = match &scope {
            CheckScope::All => "the check for new versions".to_string(),
            CheckScope::Own => "the check of local for new versions".to_string(),
            CheckScope::Set(prefix) => format!("the check of {prefix} for new versions"),
        };
        self.report_catalogue(format!("{} runs…", capitalized(&what)));
        self.background.start(key(CatalogueJob::Check), async move {
            let checked = client.check_scope(scope, Prompts::Never).await;
            Outcome::new(move |app: &mut TaskApp| app.on_check(&what, checked))
        });
    }

    /// A check ended. `what` names it: `the check of team for new versions`.
    fn on_check(&mut self, what: &str, checked: Result<LastCheckView, Error>) {
        let (severity, said) = match checked {
            Ok(checked) if checked.problems.is_empty() => {
                (Severity::Success, format!("{what} is done"))
            }
            Ok(_) => (
                Severity::Warning,
                format!("{what} could not do everything: the problems are in the details"),
            ),
            Err(error) => (Severity::Error, format!("{what} failed: {error}")),
        };
        self.report_catalogue(said.clone());
        self.notify(severity, said);
        self.start_catalogue_read();
    }

    // -----------------------------------------------------------------
    // The view
    // -----------------------------------------------------------------

    /// The first show of the view: a new content without a limit, and the
    /// report of the last action is not shown again. The view that comes
    /// back keeps its own.
    pub(super) fn new_catalogue_dialog(&mut self) -> CatalogueDialog {
        if let Some(catalogue) = &mut self.catalogue {
            catalogue.report.clear();
            catalogue.limit = None;
        }
        CatalogueDialog::new()
    }

    /// The view is shown: its content follows the present state, and a read
    /// brings it up to date. A question that was open stays until a read
    /// shows that what it is about changed ([`Self::close_old_question`]).
    pub(super) fn reload_catalogue(&mut self) {
        self.sync_catalogue_dialog();
        self.start_catalogue_read();
    }

    /// A wheel notch or a click over the view.
    pub(super) fn on_catalogue_mouse(&mut self, mouse: ListMouse, column: u16, row: u16) {
        if let Some(dialog) = self.catalogue_dialog_mut() {
            match &mut dialog.editor {
                Some(editor) => editor.on_mouse(mouse, column, row),
                None => dialog.on_mouse(mouse, column, row),
            }
        }
        self.sync_catalogue_dialog();
    }

    /// A key while the view is shown.
    pub(super) fn on_catalogue_key(&mut self, pressed: KeyEvent) -> Request {
        let Some(dialog) = self.catalogue_dialog_mut() else {
            return Request::None;
        };
        if dialog.editor.is_some() {
            return self.on_set_editor_key(pressed);
        }
        let context = dialog.context();
        let Some(action) = keymap::lookup(context, &pressed) else {
            return Request::None;
        };
        match action {
            Action::Help => {
                self.help_open = true;
                return Request::None;
            }
            Action::Quit => {
                self.on_quit();
                return Request::None;
            }
            Action::NewSet => {
                self.open_set_editor(None);
                return Request::None;
            }
            Action::EditSet => {
                self.edit_selected_set();
                return Request::None;
            }
            _ => {}
        }
        let Some(dialog) = self.catalogue_dialog_mut() else {
            return Request::None;
        };
        if context == Context::CatalogueConfirm {
            match action {
                Action::Accept => self.on_yes(),
                Action::Cancel => {
                    self.end_question();
                    self.sync_catalogue_dialog();
                }
                _ => dialog.text.on_action(action),
            }
            return Request::None;
        }
        if action == Action::SwitchFocus {
            let forward = pressed.code != KeyCode::BackTab;
            dialog.move_focus(dialog.focus.step(forward));
            self.sync_catalogue_dialog();
            return Request::None;
        }
        match (dialog.focus, action) {
            (CatalogueFocus::Sets, Action::Up) => dialog.select_set(dialog.set.saturating_sub(1)),
            (CatalogueFocus::Sets, Action::Down) => dialog.select_set(dialog.set + 1),
            (CatalogueFocus::Sets, Action::Confirm) => {
                let choice = dialog.selected_set().map(|row| row.choice.clone());
                dialog.move_focus(CatalogueFocus::Actions);
                if let Some(choice) = choice {
                    self.limit_actions(Some(choice));
                }
            }
            (CatalogueFocus::Details, Action::Back) => dialog.move_focus(CatalogueFocus::Sets),
            (CatalogueFocus::Actions, Action::Back) => {
                let is_limited = self.catalogue.as_ref().is_some_and(|it| it.limit.is_some());
                if is_limited {
                    self.limit_actions(None);
                } else if let Some(dialog) = self.catalogue_dialog_mut() {
                    dialog.move_focus(CatalogueFocus::Sets);
                }
            }
            (CatalogueFocus::Sets | CatalogueFocus::Details, _) => dialog.text.on_action(action),
            (CatalogueFocus::Actions, _) => return self.on_catalogue_actions_key(action, pressed),
        }
        self.sync_catalogue_dialog();
        Request::None
    }

    /// Limits the Actions panel to `choice`, or shows every action again.
    pub(super) fn limit_actions(&mut self, choice: Option<Choice>) {
        let Some(catalogue) = &mut self.catalogue else {
            return;
        };
        if catalogue.limit == choice {
            return;
        }
        catalogue.limit = choice;
        if let Some(dialog) = self.catalogue_dialog_mut() {
            // The entries of another read: none of the old ones stays.
            dialog.entries.clear();
            dialog.chooser = Chooser::new(Vec::new());
        }
        self.start_catalogue_read();
    }

    /// A key while the Actions panel has the focus.
    fn on_catalogue_actions_key(&mut self, action: Action, pressed: KeyEvent) -> Request {
        let Some(dialog) = self.catalogue_dialog_mut() else {
            return Request::None;
        };
        match action {
            Action::Up | Action::Down | Action::Pick => {
                dialog.chooser.on_key(pressed);
            }
            Action::Confirm => {
                let entry = dialog.entries.get(dialog.chooser.selected()).cloned();
                let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
                match dialog.chooser.on_key(enter) {
                    ChooserAction::Blocked(reason) => self.notify(Severity::Warning, reason),
                    ChooserAction::Submit(_) => {
                        if let Some(entry) = entry {
                            self.on_entry(entry);
                        }
                    }
                    _ => {}
                }
            }
            _ => dialog.text.on_action(action),
        }
        Request::None
    }

    fn on_entry(&mut self, entry: Entry) {
        let Some(catalogue) = &mut self.catalogue else {
            return;
        };
        let client = catalogue.client.clone();
        let selection = catalogue.effective();
        match entry {
            Entry::CancelApproval => {
                if !client.cancel() {
                    self.notify(Severity::Warning, "too late: the version is being sent");
                }
                return;
            }
            Entry::Take(choice, takes) => {
                if takes {
                    catalogue.selection.without.remove(&choice);
                } else {
                    catalogue.selection.without.insert(choice);
                }
                self.start_catalogue_read();
                self.sync_catalogue_dialog();
                return;
            }
            _ => {}
        }
        // Everything else is about the state that the view shows.
        let Some(overview) = catalogue.current().cloned() else {
            self.notify(
                Severity::Warning,
                "wait: the differences for your selection are being read",
            );
            return;
        };
        match entry {
            Entry::CancelApproval | Entry::Take(..) => {}
            Entry::Check => self.start_check(CheckScope::All),
            Entry::CheckSource(Choice::Set(prefix)) => self.start_check(CheckScope::Set(prefix)),
            Entry::CheckSource(_) => self.start_check(CheckScope::Own),
            Entry::Download => self.start_change(async move {
                let report = client.download().await?;
                Ok(Done::new("the approved catalogue is in your folder")
                    .with_report(format!("Downloaded:\n{}", text::merged(&report))))
            }),
            Entry::CreateExample => self.start_change(async move {
                let folder = client.owner_folder();
                let report = blocking_edit(move || folder.create_example()).await?;
                Ok(
                    Done::new("the example is in your folder").with_report(format!(
                        "{}Next: change it to what your tasks need, then approve it here.",
                        text::example_files(&report)
                    )),
                )
            }),
            Entry::SkipUpstream(seen, runtime) => self.start_change(async move {
                client
                    .skip_upstream(&seen, &selection, std::slice::from_ref(&runtime))
                    .await?;
                Ok(Done::new(format!(
                    "skipped these versions for {}",
                    Choice::Upstream(runtime)
                )))
            }),
            Entry::Restore => {
                let started = self
                    .background
                    .start(key(CatalogueJob::Change), async move {
                        let preview = client.restore_preview().await;
                        Outcome::new(move |app: &mut TaskApp| app.on_restore_preview(preview))
                    });
                self.tell_busy(started);
            }
            entry => {
                if let Some((heading, body, question, asked)) =
                    question_of(entry, &overview, selection)
                {
                    let mut with_header = Marked::plain(text::header(&overview));
                    with_header.push_marked(body);
                    let body = with_header;
                    if let Some(dialog) = self.catalogue_dialog_mut() {
                        dialog.ask(heading, body, question, asked);
                    }
                }
            }
        }
    }

    /// The differences of a restore are read: the question is over them,
    /// unless the owner left the view.
    fn on_restore_preview(&mut self, preview: Result<RestorePreview, Error>) {
        let preview = match preview {
            Ok(preview) => preview,
            Err(error) => {
                self.on_change(Err(error));
                return;
            }
        };
        let header = self
            .catalogue
            .as_ref()
            .and_then(Catalogue::current)
            .map(text::header)
            .unwrap_or_default();
        let mut body = Marked::plain(header);
        body.push_marked(text::marked_restore(&preview));
        let Some(dialog) = self.catalogue_dialog_mut() else {
            return;
        };
        if dialog.question.is_some() {
            return;
        }
        let number = preview.previous.number;
        dialog.ask(
            "Restore the previous version",
            body,
            text::restore_question(&preview),
            Asked::Restore {
                expected: preview.expected,
                number,
            },
        );
    }

    /// `y`: does exactly what the question showed.
    fn on_yes(&mut self) {
        let Some(client) = self.catalogue_client() else {
            return;
        };
        let asked = self
            .catalogue_dialog_mut()
            .and_then(|dialog| dialog.question.take())
            .map(|question| question.asked);
        self.end_question();
        match asked {
            None => {}
            Some(Asked::Approve {
                seen,
                selection,
                agreed,
            }) => {
                self.start_approval(async move { client.approve(&seen, &selection, &agreed).await })
            }
            Some(Asked::Send(unsent)) => {
                self.start_approval(async move { client.send_unsent(unsent.built_at).await })
            }
            Some(Asked::Address(seen)) => self.start_change(async move {
                client.accept_address(&seen).await?;
                Ok(Done::new("the new address is accepted"))
            }),
            Some(Asked::Discard(unsent)) => self.start_change(async move {
                client.discard_unsent(unsent.built_at).await?;
                Ok(Done::new("the finished version was discarded"))
            }),
            Some(Asked::Resolve(conflict)) => self.start_change(async move {
                client.resolve(conflict.item.as_str()).await?;
                Ok(Done::new(format!(
                    "the conflict of {} is closed: your file is the one to approve",
                    conflict.item
                )))
            }),
            Some(Asked::Merge(_)) => self.start_change(async move {
                let report = client.merge().await?;
                Ok(Done::new("the newer version is merged into your folder")
                    .with_report(format!("Merged:\n{}", text::merged(&report))))
            }),
            Some(Asked::Agree { id, selection }) => self.start_change(async move {
                client.agree(&selection, &[id]).await?;
                Ok(Done::new(
                    "your consent is stored: check for new versions to use it",
                ))
            }),
            Some(Asked::Restore { expected, number }) => self.start_change(async move {
                let version = client.restore(&expected).await?;
                Ok(Done::new(format!(
                    "version {} is active, with the content of version {number}",
                    version.number
                )))
            }),
        }
        self.sync_catalogue_dialog();
    }

    pub(super) fn tell_busy(&mut self, started: bool) {
        if !started {
            self.notify(
                Severity::Warning,
                "wait: another action of the catalogue runs",
            );
        }
    }

    fn start_change(&mut self, work: impl Future<Output = Result<Done, Error>> + Send + 'static) {
        let started = self
            .background
            .start(key(CatalogueJob::Change), async move {
                let done = work.await;
                Outcome::new(move |app: &mut TaskApp| app.on_change(done))
            });
        self.tell_busy(started);
    }

    fn on_change(&mut self, done: Result<Done, Error>) {
        match done {
            Ok(done) => {
                self.report_catalogue(done.report);
                self.notify(Severity::Success, done.notice);
            }
            Err(error) => {
                self.report_catalogue(format!("The action did not finish: {error}"));
                self.notify(Severity::Error, format!("catalogue: {error}"));
            }
        }
        self.reread_catalogue();
    }

    /// After a change of the folder, the state or the instance.
    pub(super) fn reread_catalogue(&mut self) {
        self.start_catalogue_read();
        self.start_folder_note(false);
    }

    // -----------------------------------------------------------------
    // The approval
    // -----------------------------------------------------------------

    /// Starts an approval or a send, one at a time, and follows it.
    fn start_approval(&mut self, start: impl Future<Output = Result<(), Error>> + Send + 'static) {
        if let (false, Some(catalogue)) = (self.is_approving(), &mut self.catalogue) {
            catalogue.job = None;
            catalogue.report.clear();
        }
        let started = self
            .background
            .start(key(CatalogueJob::Approval), async move {
                let started = start.await;
                Outcome::new(move |app: &mut TaskApp| app.on_approval_started(started))
            });
        if !started {
            self.notify(Severity::Warning, "an approval runs already");
        }
    }

    fn on_approval_started(&mut self, started: Result<(), Error>) {
        let job = self
            .catalogue
            .as_ref()
            .and_then(|catalogue| catalogue.client.follow_job());
        match (started, job) {
            (Ok(()), Some(job)) => self.on_job(job),
            (Ok(()), None) => {}
            (Err(error), _) => self.on_change(Err(error)),
        }
    }

    /// The approval moved on: shows it, and waits for the next change.
    fn on_job(&mut self, mut job: watch::Receiver<JobView>) {
        let view = job.borrow_and_update().clone();
        let result = view.result.clone();
        if let Some(catalogue) = &mut self.catalogue {
            catalogue.job = Some(view);
        }
        if let Some(result) = result {
            self.on_approval_finished(&result);
            return;
        }
        self.background
            .start(key(CatalogueJob::Approval), async move {
                let changed = job.changed().await;
                Outcome::new(move |app: &mut TaskApp| match changed {
                    Ok(()) => app.on_job(job),
                    Err(_) => app.notify(Severity::Error, "the approval ended without a result"),
                })
            });
        self.sync_catalogue_dialog();
    }

    fn on_approval_finished(&mut self, result: &JobResult) {
        let mut said = text::job_outcome(result);
        let severity = match result {
            JobResult::Approved { .. } => Severity::Success,
            JobResult::Superseded { .. } | JobResult::Cancelled => Severity::Warning,
            JobResult::Failed { is_kept, .. } => {
                if *is_kept {
                    said.push_str(" The finished version is kept: you can send it again here.");
                }
                Severity::Error
            }
        };
        // The question whether to leave a running approval has no object.
        let asks_to_quit = matches!(
            self.overlay.as_ref().and_then(Overlay::confirmation),
            Some(confirmation) if *confirmation.confirmed() == Confirmed::Quit
        );
        if asks_to_quit {
            self.overlay = None;
        }
        self.report_catalogue(said.clone());
        self.notify(severity, said);
        self.reread_catalogue();
    }

    // -----------------------------------------------------------------
    // The end of the program
    // -----------------------------------------------------------------

    /// Leaves the interface. While an approval runs it asks first.
    pub(super) fn leave(&mut self) {
        if !self.is_approving() {
            self.quit = true;
            return;
        }
        let can_cancel = self
            .catalogue
            .as_ref()
            .and_then(|catalogue| catalogue.job.as_ref())
            .is_none_or(|job| job.can_cancel);
        let what = if can_cancel {
            "The build stops and nothing is sent. The previous version stays active."
        } else {
            "The version is being sent. Narsor ends when the server has answered."
        };
        self.overlay = Some(Overlay::Confirm(Confirmation::new(
            "",
            "Quit while an approval runs !",
            vec![what.to_string()],
            Confirmed::Quit,
        )));
    }

    /// Stops what the catalogue client started, and waits until it is gone
    /// and the folder is written. Gives how a running approval ended.
    pub async fn stop_catalogue(&mut self) -> Option<String> {
        let client = self.catalogue_client()?;
        let was_approving = self.is_approving();
        client.shutdown().await;
        let is_working = |app: &Self| {
            [
                CatalogueJob::Approval,
                CatalogueJob::Change,
                CatalogueJob::Repository,
                CatalogueJob::SetEditor,
                CatalogueJob::SetSecret,
            ]
            .into_iter()
            .any(|job| app.background.is_running(&key(job)))
        };
        while is_working(self) {
            let Some(outcome) = self.next_outcome().await else {
                break;
            };
            self.on_outcome(outcome);
        }
        let result = client.job()?.result?;
        was_approving.then(|| text::job_outcome(&result))
    }

    /// Puts the present note above the fields of the open new-task form.
    fn sync_folder_note(&mut self) {
        let note = self.folder_note();
        if let View::NewTask(form) = &mut self.view {
            form.set_folder_note(note);
        }
    }
}

/// `text` with a capital first letter.
fn capitalized(text: &str) -> String {
    let mut characters = text.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

/// Runs an edit of the folder where it may block.
pub(super) async fn blocking_edit<T: Send + 'static>(
    edit: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    match tokio::task::spawn_blocking(edit).await {
        Ok(edited) => edited,
        // A panic of the edit is a fault of the program, as one on the loop.
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

/// The question of `entry`: its heading, the text it is about, the question
/// and what it is bound to. `None`: the entry asks nothing.
fn question_of(
    entry: Entry,
    overview: &Overview,
    selection: Selection,
) -> Option<(&'static str, Marked, String, Asked)> {
    let proposal = overview.proposal.as_ref();
    Some(match entry {
        Entry::AcceptAddress => (
            "New address",
            Marked::plain(text::new_address(overview)),
            text::ADDRESS_QUESTION.to_string(),
            Asked::Address(overview.new_address.clone()?),
        ),
        Entry::SendUnsent => {
            let unsent = overview.unsent.clone()?;
            (
                "Send the finished version",
                text::marked_unsent(&unsent),
                "Send this version? It becomes active.".to_string(),
                Asked::Send(unsent),
            )
        }
        Entry::DiscardUnsent => {
            let unsent = overview.unsent.clone()?;
            (
                "Discard the finished version !",
                text::marked_unsent(&unsent),
                "Discard this version? A new approval builds its images again.".to_string(),
                Asked::Discard(unsent),
            )
        }
        Entry::Resolve(conflict) => (
            "Resolve a conflict",
            Marked::plain(text::conflict_texts(&conflict)),
            format!(
                "Is your file of {} the one to approve, as it is now?",
                conflict.item
            ),
            Asked::Resolve(conflict),
        ),
        Entry::Merge => (
            "Merge the newer version",
            Marked::plain(
                "\nA merge writes the changes of the newer version into your folder. Your own \
                 changes stay, and an item that both sides changed is not written.\n",
            ),
            text::MERGE_QUESTION.to_string(),
            Asked::Merge(overview.active.clone()),
        ),
        Entry::Approve => {
            let proposal = proposal?;
            let agreed = proposal
                .needed_consents()
                .map(|waiting| waiting.id.clone())
                .collect();
            (
                "Approve the catalogue",
                text::marked_proposal(overview, proposal, true),
                text::approval_question(proposal),
                Asked::Approve {
                    seen: proposal.id.clone(),
                    selection,
                    agreed,
                },
            )
        }
        Entry::Agree(id) => {
            let waiting = proposal?.waiting.iter().find(|waiting| waiting.id == id)?;
            (
                "Your consent",
                Marked::plain(text::consent(waiting)),
                text::consent_question(waiting),
                Asked::Agree { id, selection },
            )
        }
        Entry::CancelApproval
        | Entry::Download
        | Entry::CreateExample
        | Entry::Take(..)
        | Entry::SkipUpstream(..)
        | Entry::Check
        | Entry::CheckSource(_)
        | Entry::Restore => return None,
    })
}

// ---------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------

/// How wide the Sets panel is beside the Details panel.
const SETS_WIDTH: u16 = 28;

/// Draws the view over `area` (the whole body): Sets and Details side by
/// side over Actions, each in a frame that keeps its content one blank
/// column and one blank row away ([`Styles::padded`]). Below
/// [`SPLIT_MIN_WIDTH`] columns the upper part shows Sets while it has the
/// focus and Details otherwise. `loading`: the marker of a job that runs.
///
/// A diff row of the details gets its background from [`diff::paint`].
/// `▲ more` and `▼ more` stand on the frame of the details. A question
/// stands in the Actions panel with its key options, under the text that it
/// is about.
pub(super) fn render(
    frame: &mut Frame,
    area: Rect,
    dialog: &mut CatalogueDialog,
    loading: Option<&str>,
    styles: &Styles,
) {
    frame.render_widget(Clear, area);
    if let Some(editor) = &mut dialog.editor {
        super::set_editor::render(frame, area, editor, loading, styles);
        return;
    }
    let block = styles.padded(styles.panel(
        dialog.actions_title(),
        dialog.focus == CatalogueFocus::Actions || dialog.question.is_some(),
    ));
    // The frame and its padding, as the block takes them from any area.
    const PROBE_ROWS: u16 = 100;
    let probe = block.inner(Rect {
        x: 0,
        y: 0,
        width: area.width,
        height: PROBE_ROWS,
    });
    let inner_width = probe.width;
    let frame_rows = PROBE_ROWS - probe.height;
    let columns = usize::from(inner_width);
    let question: Vec<Line> = dialog
        .question
        .iter()
        .flat_map(|question| wrap(&question.question, columns))
        .map(|row| Line::styled(row, styles.strong(Role::Attention)))
        .collect();
    let content = match dialog.question {
        // The question, and under it the key options.
        Some(_) => u16::try_from(question.len() + 1).unwrap_or(u16::MAX),
        None => dialog.chooser.footer_height(inner_width).max(1),
    };
    let actions_height = (content + frame_rows)
        .min(area.height / 2)
        .max(frame_rows + 1);
    let upper = Rect::new(area.x, area.y, area.width, area.height - actions_height);
    let actions = Rect::new(area.x, upper.y + upper.height, area.width, actions_height);

    let (sets, details) = if area.width >= SPLIT_MIN_WIDTH {
        let width = SETS_WIDTH.min(upper.width / 2);
        let sets = Rect::new(upper.x, upper.y, width, upper.height);
        let details = Rect::new(upper.x + width, upper.y, upper.width - width, upper.height);
        (Some(sets), Some(details))
    } else if dialog.focus == CatalogueFocus::Sets && dialog.question.is_none() {
        (Some(upper), None)
    } else {
        (None, Some(upper))
    };
    dialog.drawn = Drawn::default();
    if let Some(sets) = sets {
        render_sets(frame, sets, dialog, styles);
    }
    if let Some(details) = details {
        render_details(frame, details, dialog, loading, styles);
    }

    let inner = block.inner(actions);
    frame.render_widget(block, actions);
    if dialog.question.is_some() {
        let options = Rect::new(
            inner.x,
            inner.y + inner.height.saturating_sub(1),
            inner.width,
            1,
        );
        let asked = Rect {
            height: inner.height.saturating_sub(1),
            ..inner
        };
        frame.render_widget(Paragraph::new(question), asked);
        frame.render_widget(
            Paragraph::new(keymap::modal_hint_line(
                dialog.context(),
                styles,
                usize::from(inner.width),
            )),
            options,
        );
        dialog.chooser.forget_drawn();
    } else {
        let focused = dialog.focus == CatalogueFocus::Actions;
        chooser::render_footer(frame, inner, &mut dialog.chooser, styles, focused);
    }
}

/// The glyph of a mark and its colour role.
fn mark_glyph(mark: SourceMark) -> (&'static str, Role) {
    match mark {
        SourceMark::Conflict => ("✖", Role::Problem),
        SourceMark::NeedsAttention => ("!", Role::Attention),
        SourceMark::NewVersion => ("↑", Role::Live),
        SourceMark::UpToDate => ("✓", Role::Done),
    }
}

fn render_sets(frame: &mut Frame, area: Rect, dialog: &mut CatalogueDialog, styles: &Styles) {
    let focused = dialog.focus == CatalogueFocus::Sets && dialog.question.is_none();
    let block = styles.padded(styles.panel(" Sets ", focused));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let height = usize::from(inner.height).max(1);
    let first = (dialog.set + 1).saturating_sub(height);
    let rows: Vec<Line> = dialog
        .sets
        .iter()
        .enumerate()
        .skip(first)
        .take(height)
        .map(|(index, row)| {
            let (glyph, role) = mark_glyph(row.mark);
            let is_selected = index == dialog.set;
            let label_style = match (is_selected, focused) {
                (true, true) => styles.strong(Role::Focus),
                (true, false) => styles.strong(Role::Calm),
                (false, _) => styles.of(Role::Calm),
            };
            Line::from(vec![
                Span::styled(if is_selected { "> " } else { "  " }, label_style),
                Span::styled(glyph, styles.of(role)),
                Span::raw(" "),
                Span::styled(row.label.clone(), label_style),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(rows), inner);
    dialog.drawn.sets = inner;
    dialog.drawn.first_set = first;
}

fn render_details(
    frame: &mut Frame,
    area: Rect,
    dialog: &mut CatalogueDialog,
    loading: Option<&str>,
    styles: &Styles,
) {
    let heading = match &dialog.question {
        Some(question) => question.heading,
        None => "Details",
    };
    let title = match loading {
        Some(loading) => format!(" {heading} {loading} "),
        None => format!(" {heading} "),
    };
    let focused = dialog.focus == CatalogueFocus::Details && dialog.question.is_none();
    let mut block = styles.padded(styles.panel(title, focused));
    let inner = block.inner(area);
    dialog
        .text
        .fit(usize::from(inner.width), usize::from(inner.height));
    if dialog.text.scroll.offset() > 0 {
        block = block.title_top(Line::from(" ▲ more ").right_aligned());
    }
    if dialog.text.has_more_below() {
        block =
            block.title_bottom(Line::styled(" ▼ more ", styles.of(Role::Focus)).right_aligned());
    }
    frame.render_widget(block, area);
    let first = dialog.text.scroll.offset();
    let shown = usize::from(inner.height);
    let rows: Vec<Line> = dialog
        .text
        .rows
        .iter()
        .skip(first)
        .take(shown)
        .map(|row| Line::styled(row.clone(), row_style(row, styles)))
        .collect();
    frame.render_widget(Paragraph::new(rows), inner);
    let kinds = dialog.text.kinds.iter().skip(first).take(shown);
    diff::paint(
        frame.buffer_mut(),
        inner,
        &kinds.copied().collect::<Vec<_>>(),
        styles,
    );
    dialog.drawn.details = inner;
}

/// The headings of this program stand at the left edge; every line of a file
/// is indented.
fn row_style(row: &str, styles: &Styles) -> ratatui::style::Style {
    if row.starts_with("== ") || (!row.starts_with(' ') && row.ends_with(':')) {
        styles.strong(Role::Calm)
    } else if row.starts_with("  Warning:") || row.starts_with("  problem:") {
        styles.of(Role::Attention)
    } else {
        styles.of(Role::Calm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_line_of_a_file_loses_nothing_and_never_starts_at_the_left_edge() {
        let line = format!("    | {}", "漢字 rm -rf / ".repeat(9));
        let rows = wrap(&line, 20);
        assert!(rows.iter().all(|row| Span::raw(row).width() <= 20));
        assert!(rows.iter().all(|row| row.starts_with("    ")), "{rows:?}");
        let joined: String = rows
            .iter()
            .enumerate()
            .map(|(at, row)| if at == 0 { row } else { &row[6..] })
            .collect();
        assert_eq!(joined, line);
    }
}
