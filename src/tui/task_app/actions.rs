//! The action panel and the operator's actions (U11, origin §3).
//!
//! `.` opens one panel of
//! everything the operator can do to the selected task. The server says what
//! that is: [`TaskSummary::actions`] holds only the actions that can be done
//! now, each described whole — its name, what it does, whether it cannot be
//! undone, whether it opens a submenu, the fields it needs and the command to
//! send. The panel draws that on the multi-step form ([`SteppedForm`]):
//! choose, fill in, confirm. It has no list of its own and no `match` on the
//! id of an action: an action it does not know is shown, confirmed and sent
//! like any other (R15, R16).
//!
//! The panel takes the place of the conversation's form at the bottom of the
//! details ([`super::detail::render`]); where the details are not drawn it
//! sits in the middle of the screen.
//!
//! Two actions are the client's own: moving a queued task (`+` / `-`)
//! is not in the panel, and opening a link of the task is its
//! last entry, done without a confirmation. A comment is the conversation's.
//!
//! # Confirmation
//!
//! Every action of the server ends in the confirmation step of the panel:
//! what will happen, what was typed, `!` for an action that cannot be undone,
//! then `Enter` to do it and `Esc` to go back. The `y` / `n` window
//! ([`Confirmation`], keys of [`Context::Confirm`]) stays for the answer panel
//! (U10) and the repositories.
//!
//! # What goes where
//!
//! The server names the command: an owner command (`POST …/commands`, the
//! answer is the new runner state), a command for the runner
//! (`POST …/operator-commands`, the answer only says "queued" and the verdict
//! comes as `OperatorCommandResolved`, [`CommandResolved`]), a comment or an
//! environment refresh (`POST …/refresh-environment`, the bar tells what it
//! found: [`environment_refresh_notice`]).
//! What was typed goes into it where the server put the field's placeholder
//! ([`TaskActionSend::resolve`]).
//!
//! Every send passes [`TaskApp::mutation_allowed`] and carries an
//! [`idempotency_key`] that a retry of the same decision reuses. A refusal of
//! the server (`action_unavailable`) says why on the bar and reads the tasks
//! again.

use crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::api::ClientError;
use crate::controller_protocol::{
    EnvironmentRefreshResult, OwnerCommandRequest, RefreshEnvironmentRequest, SubmitCommentRequest,
    SubmitOperatorCommandRequest, TaskSummary,
};
use crate::domain::display::safe_link_url;
use narsor_api_client::task_image::text::title as image_title;
use narsor_protocol::controller::{
    OperatorCommand, OperatorCommandStatus, ResolvedActionSend, RunnerState, TaskActionFieldKind,
    TaskActionId, TaskActionKind, TaskActionOffer, TaskActionSend, TaskActionSurface, TaskState,
};

use super::super::chooser::{
    self, Chooser, ChooserAction, ChooserField, ChooserItem, ListMouse, Submission,
};
use super::super::keymap::{self, Action, Context};
use super::super::scroll::{one_line, wrapped_rows};
use super::super::stepped::{self, Stage, StepEntry, SteppedForm, SteppedOutcome};
use super::super::style::{Role, Styles};
use super::harness::HarnessList;
use super::limit::LimitList;
use super::list::{title_of, CommandResolved};
use super::new_task::CloneSource;
use super::notify::Severity;
use super::panel::AnswerRequest;
use super::task_image::{LineKind, TaskImageDialog};
use super::{failure_reason, idempotency_key, is_transport, Request, TaskApp};

// ---------------------------------------------------------------------
// What can be done, and when
// ---------------------------------------------------------------------

/// An action of the client's own, or the conversation's comment: the actions
/// of the panel are the server's ([`ActionPanel`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskAction {
    /// `o`: open a link of the task.
    OpenLink,
    /// `c`: a comment to the agent; the server picks what it does by the
    /// way the task is stopped. Not in the panel: the conversation owns it.
    Comment,
}

impl TaskAction {
    /// The action a key of the map asks for.
    pub fn of_key(action: Action) -> Option<Self> {
        match action {
            Action::OpenLink => Some(Self::OpenLink),
            Action::Comment => Some(Self::Comment),
            _ => None,
        }
    }

    /// Whether it changes anything on the server (and so is blocked without a
    /// connection). Opening a link does not.
    pub fn changes_state(self) -> bool {
        self != Self::OpenLink
    }
}

/// Whether an action can be done to a task now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// It can.
    Available,
    /// It cannot, and this is why — in words for the bar.
    Unavailable(String),
}

impl Availability {
    /// Whether it can be done.
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }

    /// Why it cannot be done.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Available => None,
            Self::Unavailable(reason) => Some(reason),
        }
    }

    fn because(reason: impl Into<String>) -> Self {
        Self::Unavailable(reason.into())
    }
}

/// Said when the server gave no list of actions (a server from before the
/// offer, or no data).
pub const NO_OFFER: &str = "unavailable: no data from the server";
/// Said of an action the server does not offer now: it offers only what can
/// be done.
pub const NOT_OFFERED: &str = "unavailable now";
/// What the panel says when the server gave no list of actions (R6).
pub const NO_DATA_TEXT: &str = "No data from the server: the server gave no list of actions.";
/// What the panel says when the list of actions is empty.
pub const NOTHING_TEXT: &str = "No actions are available for this task.";

/// The offer of the server for `id`, if it made one.
fn offer_of(task: &TaskSummary, id: TaskActionId) -> Option<&TaskActionOffer> {
    task.actions.as_ref()?.iter().find(|offer| offer.id == id)
}

/// What the server says of `id` for `task`: it is in the offer, or it is
/// not. An older server still lists what is not available, with its reason.
fn offered(task: &TaskSummary, id: TaskActionId) -> Availability {
    if task.actions.is_none() {
        return Availability::because(NO_OFFER);
    }
    match offer_of(task, id) {
        None => Availability::because(NOT_OFFERED),
        Some(offer) if offer.available => Availability::Available,
        Some(offer) => Availability::because(offer.reason.as_deref().unwrap_or("unavailable")),
    }
}

/// Whether `action` can be done to `task` now, and if not, why.
///
/// A comment is the server's to allow (it offers it, or it does not);
/// opening a link is the client's own. A pure function of the
/// summary, so the shortcuts and the notifications cannot disagree. It knows
/// nothing of the connection — that gate is [`TaskApp::mutation_allowed`].
pub fn availability(task: &TaskSummary, action: TaskAction) -> Availability {
    match action {
        TaskAction::OpenLink => {
            if openable_links(task).next().is_some() {
                Availability::Available
            } else {
                Availability::because("the task has no PR link yet")
            }
        }
        TaskAction::Comment => offered(task, TaskActionId::Comment),
    }
}

/// Whether `task` can be moved in the queue with `+` / `-`, and if not, why.
///
/// Moving is an operation on the queue itself: only a task that waits there
/// (not one admitted and about to start) can be moved. The client's own, like
/// [`availability`] it knows nothing of the connection.
pub fn movability(task: &TaskSummary) -> Availability {
    match task.runner_state {
        RunnerState::Queued => Availability::Available,
        _ => Availability::because("the task is not queued"),
    }
}

/// The pull request links a browser can be pointed at: the workspace's name,
/// what the header shows for the pull request and its safe address.
fn openable_links(task: &TaskSummary) -> impl Iterator<Item = (&str, String, String)> {
    task.workspaces.iter().filter_map(|workspace| {
        let label = workspace.pr_label();
        let text = label.text();
        Some((workspace.name.as_str(), text, label.url?))
    })
}

/// The word that opens a notification about `action`
/// ("link: the task has no PR link yet").
pub fn verb(action: TaskAction) -> &'static str {
    match action {
        TaskAction::OpenLink => "link",
        TaskAction::Comment => "comment",
    }
}

// ---------------------------------------------------------------------
// What is sent
// ---------------------------------------------------------------------

/// What an action sends.
#[derive(Debug, Clone, PartialEq)]
pub enum ActionSend {
    /// A runner state command of the owner: pause, resume, start, archive.
    Owner(narsor_protocol::controller::OwnerCommand),
    /// A command for the runner: interrupt, a transition.
    Operator(OperatorCommand),
    /// A comment to the agent: what it does, the server decides.
    Comment(String),
    /// The environment of a stopped task, read again from the catalogue.
    RefreshEnvironment,
}

/// An action chosen and confirmed, ready to be sent: [`TaskApp::perform`]
/// carries it out.
#[derive(Debug, Clone, PartialEq)]
pub struct ActionRequest {
    /// The task.
    pub task_id: String,
    /// What its row shows, for the notification.
    pub title: String,
    /// The generation the screen shows; the command is refused if the task
    /// has moved on.
    pub generation: u64,
    /// The key a retry of this decision reuses.
    pub key: String,
    /// What the action is called, for a refusal ("pause").
    pub verb: String,
    /// What the notification says when it was accepted.
    pub summary: String,
    /// What to send.
    pub send: ActionSend,
}

/// A link chosen, ready to be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkRequest {
    /// What the link is called: `[workspace] PR #24`.
    pub label: String,
    /// Where it leads: an `http(s)` address.
    pub url: String,
}

/// What a confirmed window sends.
#[derive(Debug, Clone, PartialEq)]
pub enum Confirmed {
    /// An action of the client.
    Act(Box<ActionRequest>),
    /// A chosen action of the answer panel.
    Answer(Box<AnswerRequest>),
    /// Removing the repository with this id (the repositories, U13).
    RemoveRepository(String),
}

// ---------------------------------------------------------------------
// What sits over the screen
// ---------------------------------------------------------------------

/// The `y` / `n` window of an action `!`: what it will do, in words.
#[derive(Debug, Clone, PartialEq)]
pub struct Confirmation {
    task_id: String,
    heading: String,
    lines: Vec<String>,
    confirmed: Confirmed,
}

impl Confirmation {
    /// A window for `confirmed` over the task `task_id`, titled `heading` and
    /// saying what it does in `lines`.
    pub fn new(
        task_id: impl Into<String>,
        heading: impl Into<String>,
        lines: Vec<String>,
        confirmed: Confirmed,
    ) -> Self {
        Self {
            task_id: task_id.into(),
            heading: heading.into(),
            lines,
            confirmed,
        }
    }

    /// What is being confirmed.
    pub fn heading(&self) -> &str {
        &self.heading
    }

    /// What it will do.
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// What `y` sends.
    pub fn confirmed(&self) -> &Confirmed {
        &self.confirmed
    }
}

/// What the server gave the panel to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelContent {
    /// Actions, or the client's own link.
    Entries,
    /// An empty list: nothing can be done now.
    Nothing,
    /// No list at all (R6): nothing is drawn in place of it.
    NoData,
}

/// The action panel of one task: the server's actions on the multi-step
/// form, and the client's links at the end, set apart, in a submenu of their
/// own.
#[derive(Debug, Clone)]
pub struct ActionPanel {
    task_id: String,
    /// The actions of the panel as the server offered them, in their order:
    /// what the form's entries stand for, at the same indices.
    offers: Vec<TaskActionOffer>,
    /// The links of the submenu after the offers, in its order; with none,
    /// the panel has no such entry.
    links: Vec<LinkRequest>,
    content: PanelContent,
    form: SteppedForm,
    /// The generation of the task the operator decides on: the one of the
    /// refresh before the operator chose an action. A later refresh does
    /// not change it, so an action confirmed on a task that changed since
    /// is refused as stale.
    generation: u64,
    /// The generation of the last refresh. Back on the choice, the operator
    /// sees the offer of this generation, so `generation` takes it again.
    latest_generation: u64,
    /// Whether the last frame drew the panel in the details.
    pub(super) in_details: bool,
}

impl ActionPanel {
    /// The panel of `task`. `blocked` is why nothing that changes state can
    /// be done right now (no connection), if that is so.
    fn new(task: &TaskSummary, blocked: Option<&str>) -> Self {
        let (offers, content) = panel_offers(task);
        let links = link_requests(task);
        let entries = panel_entries(&offers, &links, blocked);
        Self {
            task_id: task.task_id.to_string(),
            offers,
            content: if links.is_empty() {
                content
            } else {
                PanelContent::Entries
            },
            links,
            form: SteppedForm::new("Actions", entries),
            generation: task.generation,
            latest_generation: task.generation,
            in_details: false,
        }
    }

    /// What the server gave the panel to draw.
    pub fn content(&self) -> PanelContent {
        self.content
    }

    /// The form of the panel.
    pub fn form(&self) -> &SteppedForm {
        &self.form
    }

    /// The labels of the entries of the level open now, as drawn.
    pub fn labels(&self) -> Vec<String> {
        self.form
            .chooser()
            .items()
            .iter()
            .map(|item| item.label.clone())
            .collect()
    }

    /// The keys that apply now: the menu's on a choice.
    fn context(&self) -> Context {
        match self.form.stage() {
            Stage::Choice => Context::Menu,
            _ => self.form.context(),
        }
    }

    /// The same panel over what `task` offers now, keeping the level, the
    /// step and what was typed. The label of a chosen entry that is gone
    /// comes back, for the bar.
    fn rebuilt(self, task: &TaskSummary, blocked: Option<&str>) -> (Self, Option<String>) {
        let fresh = Self::new(task, blocked);
        let entries = panel_entries(&fresh.offers, &fresh.links, blocked);
        let (form, lost) = self.form.rebuilt(entries);
        let mut panel = Self {
            form,
            generation: self.generation,
            in_details: self.in_details,
            ..fresh
        };
        panel.sync_generation();
        (panel, lost)
    }

    /// On a choice, the operator sees the offer of the last refresh: the
    /// action chosen from it is sent with that generation.
    fn sync_generation(&mut self) {
        if self.form.stage() == Stage::Choice {
            self.generation = self.latest_generation;
        }
    }

    /// The offer the entry at `path` stands for; `None` for a link.
    fn offer_at(&self, path: &[usize]) -> Option<&TaskActionOffer> {
        let (first, rest) = path.split_first()?;
        let mut offer = self.offers.get(*first)?;
        for index in rest {
            offer = drawn(&offer.children).nth(*index)?;
        }
        Some(offer)
    }

    /// The link the entry at `path` of the link submenu stands for.
    fn link_at(&self, path: &[usize]) -> Option<&LinkRequest> {
        match path {
            [submenu, index] if *submenu == self.offers.len() => self.links.get(*index),
            _ => None,
        }
    }

    /// The index of the link submenu on the first level, when there is one.
    fn links_entry(&self) -> Option<usize> {
        (!self.links.is_empty()).then_some(self.offers.len())
    }
}

/// The offers a client can draw, in their order: described, of a kind it
/// knows. An older server describes none.
fn drawn(offers: &[TaskActionOffer]) -> impl Iterator<Item = &TaskActionOffer> {
    offers
        .iter()
        .filter(|offer| offer.is_described() && offer.kind != TaskActionKind::Unrecognized)
}

/// The actions of the panel in `task`'s offer, and what the panel shows.
fn panel_offers(task: &TaskSummary) -> (Vec<TaskActionOffer>, PanelContent) {
    let Some(actions) = task.actions.as_ref() else {
        return (Vec::new(), PanelContent::NoData);
    };
    // A server from before the descriptions lists actions it does not
    // describe: the panel has nothing to draw them with.
    if !actions.is_empty() && !actions.iter().any(TaskActionOffer::is_described) {
        return (Vec::new(), PanelContent::NoData);
    }
    let mut offers: Vec<TaskActionOffer> = drawn(actions)
        .filter(|offer| offer.surface == TaskActionSurface::Panel)
        .cloned()
        .collect();
    offers.sort_by_key(|offer| offer.order);
    let content = if offers.is_empty() {
        PanelContent::Nothing
    } else {
        PanelContent::Entries
    };
    (offers, content)
}

/// The label of the client's entry that opens the link submenu.
const OPEN_LINK: &str = "Open the link";

/// The entries of the form for `offers`, and the submenu of `links` at the
/// end, set apart from the server's actions. Opening a link changes nothing,
/// so no connection blocks it.
fn panel_entries(
    offers: &[TaskActionOffer],
    links: &[LinkRequest],
    blocked: Option<&str>,
) -> Vec<StepEntry> {
    let mut entries: Vec<StepEntry> = offers
        .iter()
        .map(|offer| entry_of(offer, blocked))
        .collect();
    if !links.is_empty() {
        let children = links
            .iter()
            .map(|link| {
                StepEntry::immediate(ChooserItem::new(
                    link.label.clone(),
                    format!("Opens in the browser:\n{}", link.url),
                ))
            })
            .collect();
        entries.push(StepEntry::submenu(
            ChooserItem::new(
                OPEN_LINK,
                "Opens the selected PR link of the task in the browser.",
            )
            .separated(),
            children,
        ));
    }
    entries
}

/// One entry of the form, as the server described it.
fn entry_of(offer: &TaskActionOffer, blocked: Option<&str>) -> StepEntry {
    let mut item = ChooserItem::new(
        offer.label.clone().unwrap_or_default(),
        offer.description.clone().unwrap_or_default(),
    );
    if offer.irreversible {
        item = item.irreversible();
    }
    for field in &offer.fields {
        item = item.with_field(field_of(field));
    }
    match offer.kind {
        // The exits are not drawn here: the entry opens the answer panel.
        TaskActionKind::Submenu if offer.id == TaskActionId::Transition => {
            StepEntry::immediate(item)
        }
        TaskActionKind::Submenu => StepEntry::submenu(
            item,
            drawn(&offer.children)
                .map(|child| entry_of(child, blocked))
                .collect(),
        ),
        _ => {
            // Opening the panel changes nothing: no connection blocks it.
            if let Some(reason) = blocked.filter(|_| offer.id != TaskActionId::Transition) {
                item = item.unavailable(reason);
            }
            StepEntry::leaf(item)
        }
    }
}

/// A field of the form, as the server described it.
fn field_of(field: &narsor_protocol::controller::TaskActionField) -> ChooserField {
    let made = match field.kind {
        TaskActionFieldKind::Multiline => ChooserField::multiline(field.name.clone()),
        TaskActionFieldKind::Select => {
            ChooserField::select(field.name.clone(), field.options.clone())
        }
        TaskActionFieldKind::Text | TaskActionFieldKind::Unrecognized => {
            ChooserField::text(field.name.clone())
        }
    };
    let made = match &field.hint {
        Some(hint) => made.described(hint.clone()),
        None => made,
    };
    if field.required {
        made.required()
    } else {
        made
    }
}

/// The field a comment is typed into.
#[derive(Debug, Clone)]
pub struct CommentForm {
    task_id: String,
    chooser: Chooser,
}

/// What sits over the screen, taking the keys.
#[derive(Debug, Clone)]
pub enum Overlay {
    /// The action panel (`.`).
    Actions(Box<ActionPanel>),
    /// The installation's default harness (Harness in the view menu); about no task.
    Harness(HarnessList),
    /// The limit of tasks processed at once (Limit in the view menu); about no task.
    Limit(LimitList),
    /// The task image of this computer (Task image in the view menu); about no task.
    TaskImage(TaskImageDialog),
    /// The text of a comment (`c`).
    Comment(CommentForm),
    /// The `y` / `n` window.
    Confirm(Confirmation),
}

impl Overlay {
    /// The chooser of the windows that are one list.
    fn chooser_mut(&mut self) -> Option<&mut Chooser> {
        match self {
            Self::Comment(form) => Some(&mut form.chooser),
            Self::Harness(list) => Some(list.chooser_mut()),
            Self::Limit(list) => Some(list.chooser_mut()),
            Self::TaskImage(dialog) => Some(dialog.chooser_mut()),
            Self::Actions(_) | Self::Confirm(_) => None,
        }
    }

    /// Whether it is about a task of the list: one that left the list takes it
    /// away. The window that removes a repository is about none.
    pub fn is_task_bound(&self) -> bool {
        match self {
            Self::Harness(_) | Self::Limit(_) | Self::TaskImage(_) => false,
            Self::Confirm(confirmation) => {
                !matches!(confirmation.confirmed, Confirmed::RemoveRepository(_))
            }
            _ => true,
        }
    }

    /// The task it is about; the harness list is about none.
    pub fn task_id(&self) -> Option<&str> {
        match self {
            Self::Actions(panel) => Some(&panel.task_id),
            Self::Comment(form) => Some(&form.task_id),
            Self::Harness(_) | Self::Limit(_) | Self::TaskImage(_) => None,
            Self::Confirm(confirmation) => Some(&confirmation.task_id),
        }
    }

    /// The list it shows, when it is one; the action panel's open level.
    pub fn chooser(&self) -> Option<&Chooser> {
        match self {
            Self::Actions(panel) => Some(panel.form.chooser()),
            Self::Comment(form) => Some(&form.chooser),
            Self::Harness(list) => Some(list.chooser()),
            Self::Limit(list) => Some(list.chooser()),
            Self::TaskImage(dialog) => Some(dialog.chooser()),
            Self::Confirm(_) => None,
        }
    }

    /// The action panel, when it is open.
    pub fn actions(&self) -> Option<&ActionPanel> {
        match self {
            Self::Actions(panel) => Some(panel),
            _ => None,
        }
    }

    /// The window, when it is one.
    pub fn confirmation(&self) -> Option<&Confirmation> {
        match self {
            Self::Confirm(confirmation) => Some(confirmation),
            _ => None,
        }
    }

    /// The keys that apply while it is open.
    pub fn context(&self) -> Context {
        match self {
            Self::Actions(panel) => panel.context(),
            Self::Confirm(_) => Context::Confirm,
            Self::Comment(form) => chooser_context(&form.chooser),
            Self::Harness(list) => chooser_context(list.chooser()),
            Self::Limit(list) => chooser_context(list.chooser()),
            Self::TaskImage(dialog) => chooser_context(dialog.chooser()),
        }
    }
}

/// A list typed into is a form (`q` and `?` are text); otherwise it is the
/// panel's keys.
pub(super) fn chooser_context(chooser: &Chooser) -> Context {
    if chooser.is_confirming() {
        Context::FormConfirm
    } else if chooser.is_typing() {
        Context::Form
    } else {
        chooser.context()
    }
}

// ---------------------------------------------------------------------
// Building the lists
// ---------------------------------------------------------------------

/// What a comment does to `task`, in words: the server says, by the way the
/// task is stopped.
fn comment_effect(task: &TaskSummary) -> String {
    offer_of(task, TaskActionId::Comment)
        .and_then(|offer| offer.effect.clone())
        .unwrap_or_else(|| "Sends the text to the agent.".to_string())
}

/// The label of action 0: the way to write to the agent from any wait.
pub(super) const WRITE_TO_AGENT: &str = "Write to the agent";

/// Action 0, as an entry of a list that stands alone of any panel (KTD3).
///
/// The server says whether it is available and what it does. With `field`,
/// the entry holds the field the text is typed into; without it, the caller
/// has a field of its own for the text.
pub(super) fn write_to_agent_item(task: &TaskSummary, field: bool) -> ChooserItem {
    let item = ChooserItem::new(WRITE_TO_AGENT, comment_effect(task));
    let item = match availability(task, TaskAction::Comment) {
        Availability::Unavailable(reason) => item.unavailable(reason),
        Availability::Available => item,
    };
    if field {
        item.with_field(ChooserField::multiline(COMMENT_FIELD).required())
    } else {
        item
    }
}

/// The text a submission of [`write_to_agent_item`] carries.
pub(super) fn written_text(submission: &Submission) -> String {
    submission
        .values
        .iter()
        .find(|(field, _)| field == COMMENT_FIELD)
        .map(|(_, value)| value.trim().to_string())
        .unwrap_or_default()
}

/// The field of a comment.
fn comment_form(task: &TaskSummary, unsent: Option<&str>) -> CommentForm {
    let mut item = write_to_agent_item(task, true);
    if let (Some(text), Some(field)) = (unsent, item.fields.first_mut()) {
        *field = std::mem::replace(field, ChooserField::text("")).with_value(text);
    }
    CommentForm {
        task_id: task.task_id.to_string(),
        chooser: Chooser::new(vec![item]),
    }
}

/// The name of the field a comment is typed into: the one of the panel's
/// action form, so the two chooser forms agree.
pub(super) use super::panel::input::COMMENT_FIELD;

/// The links of `task` the panel offers, one per workspace with a pull
/// request address, labelled `[workspace] PR #24`.
fn link_requests(task: &TaskSummary) -> Vec<LinkRequest> {
    openable_links(task)
        .map(|(name, text, url)| LinkRequest {
            label: format!("[{}] {}", one_line(name), one_line(&text)),
            url,
        })
        .collect()
}

/// What the bar says when the server accepted `send` for the action
/// `label`.
fn accepted_summary(label: &str, send: &ActionSend) -> String {
    let label = one_line(label);
    match send {
        ActionSend::Owner(_) | ActionSend::RefreshEnvironment => format!("\"{label}\" ordered"),
        ActionSend::Operator(_) => format!("\"{label}\" sent to the runner"),
        ActionSend::Comment(_) => "comment sent".to_string(),
    }
}

// ---------------------------------------------------------------------
// The application's part
// ---------------------------------------------------------------------

impl TaskApp {
    /// What sits over the screen, if anything.
    pub fn overlay(&self) -> Option<&Overlay> {
        self.overlay.as_ref()
    }

    /// Why nothing that changes state can be done now, for the panel.
    fn mutation_block(&self) -> Option<String> {
        self.connection
            .mutation_gate(std::time::Instant::now())
            .err()
            .map(|blocked| blocked.reason)
    }

    /// Takes the action panel of the selected task out from over the screen,
    /// for the details to draw it in the place of the conversation's form.
    pub(super) fn take_action_panel(&mut self) -> Option<Box<ActionPanel>> {
        let selected = self.list.selected_id()?.to_string();
        match self.overlay.take() {
            Some(Overlay::Actions(mut panel)) if panel.task_id == selected => {
                panel.in_details = false;
                Some(panel)
            }
            other => {
                self.overlay = other;
                None
            }
        }
    }

    /// Puts the panel [`Self::take_action_panel`] took back over the screen.
    pub(super) fn restore_action_panel(&mut self, panel: Option<Box<ActionPanel>>) {
        if let Some(panel) = panel {
            self.overlay = Some(Overlay::Actions(panel));
        }
    }

    /// Marks the action panel as not drawn yet in this frame.
    pub(super) fn unplace_action_panel(&mut self) {
        if let Some(Overlay::Actions(panel)) = self.overlay.as_mut() {
            panel.in_details = false;
        }
    }

    /// `.`: the action panel of the selected task.
    pub(super) fn open_menu(&mut self) {
        let Some(task) = self.list.selected() else {
            return;
        };
        let blocked = self.mutation_block();
        self.overlay = Some(Overlay::Actions(Box::new(ActionPanel::new(
            task,
            blocked.as_deref(),
        ))));
    }

    /// `o`: the action panel of the selected task, open on its link
    /// submenu; `Esc` goes up to the panel's first level.
    fn open_links(&mut self) -> Request {
        self.open_menu();
        let Some(Overlay::Actions(panel)) = self.overlay.as_mut() else {
            return Request::None;
        };
        let Some(index) = panel.links_entry() else {
            self.overlay = None;
            return Request::None;
        };
        let outcome = panel.form.open(index);
        self.on_panel_outcome(outcome)
    }

    /// Keeps what sits over the screen true to the list: a task that left it
    /// takes its window with it; the action panel takes the task's new offer
    /// and keeps where the operator is (R14).
    pub(super) fn sync_overlay(&mut self) {
        let Some(overlay) = &self.overlay else {
            return;
        };
        if !overlay.is_task_bound() {
            return;
        }
        let Some(task) = self
            .list
            .tasks()
            .iter()
            .find(|task| Some(task.task_id.as_str()) == overlay.task_id())
            .cloned()
        else {
            self.overlay = None;
            return;
        };
        let blocked = self.mutation_block();
        if let Some(Overlay::Actions(panel)) = self.overlay.take() {
            let (panel, lost) = panel.rebuilt(&task, blocked.as_deref());
            self.overlay = Some(Overlay::Actions(Box::new(panel)));
            if let Some(label) = lost {
                self.notify(
                    Severity::Warning,
                    format!(
                        "\"{}\": the action is no longer available",
                        one_line(&label)
                    ),
                );
            }
        }
    }

    /// A key while something sits over the screen.
    pub(super) fn on_overlay_key(&mut self, key: KeyEvent) -> Request {
        let Some(overlay) = self.overlay.as_ref() else {
            return Request::None;
        };
        let context = overlay.context();
        let typing = context == Context::Form;
        if !typing {
            match keymap::lookup(context, &key) {
                Some(Action::Help) => {
                    self.help_open = true;
                    return Request::None;
                }
                Some(Action::Quit) => {
                    self.on_quit();
                    return Request::None;
                }
                _ => {}
            }
        }
        match overlay {
            Overlay::Actions(_) => self.on_actions_key(key),
            Overlay::Confirm(_) => self.on_confirm_key(&key),
            Overlay::Comment(_) => self.on_list_key(key),
            Overlay::Harness(_) => self.on_harness_key(key),
            Overlay::Limit(_) => self.on_limit_key(key),
            Overlay::TaskImage(_) => self.on_task_image_key(key),
        }
    }

    /// A key in the action panel: on a choice, the menu's own shortcuts
    /// first (moving in the queue, the link); otherwise the form's. After a
    /// refresh took away what the operator chose, the shortcuts wait like
    /// the choice does: the keys were meant for the entry that is gone.
    fn on_actions_key(&mut self, key: KeyEvent) -> Request {
        let choosing = matches!(
            self.overlay.as_ref().and_then(Overlay::actions),
            Some(panel) if panel.form.stage() == Stage::Choice && !panel.form.is_disarmed()
        );
        if choosing {
            match keymap::lookup(Context::Menu, &key) {
                Some(Action::MoveUp) => return self.on_move_shortcut(true),
                Some(Action::MoveDown) => return self.on_move_shortcut(false),
                Some(other @ Action::OpenLink) => {
                    if let Some(action) = TaskAction::of_key(other) {
                        return self.invoke(action);
                    }
                }
                _ => {}
            }
        }
        let Some(Overlay::Actions(panel)) = self.overlay.as_mut() else {
            return Request::None;
        };
        panel.sync_generation();
        let outcome = panel.form.on_key(key);
        self.on_panel_outcome(outcome)
    }

    /// What the panel's form said after a key.
    fn on_panel_outcome(&mut self, outcome: SteppedOutcome) -> Request {
        match outcome {
            SteppedOutcome::None => Request::None,
            SteppedOutcome::Blocked(reason) => {
                self.notify(Severity::Warning, reason);
                Request::None
            }
            SteppedOutcome::Cancelled => {
                self.overlay = None;
                Request::None
            }
            SteppedOutcome::Submitted(submission) => {
                let Some(Overlay::Actions(panel)) = self.overlay.as_ref() else {
                    return Request::None;
                };
                if let Some(link) = panel.link_at(&submission.path).cloned() {
                    self.overlay = None;
                    return Request::OpenLink(link);
                }
                let Some(offer) = panel.offer_at(&submission.path).cloned() else {
                    return Request::None;
                };
                // The exits are chosen in the answer panel, not in a submenu.
                if offer.id == TaskActionId::Transition {
                    self.overlay = None;
                    self.open_exit_choice();
                    return Request::None;
                }
                self.chosen_action(&offer, &submission.values)
            }
        }
    }

    /// The operator confirmed `offer` with `values`: the command the server
    /// described, sent. The panel closes; a refusal says why on the bar.
    fn chosen_action(&mut self, offer: &TaskActionOffer, values: &[(String, String)]) -> Request {
        let Some((task_id, generation)) = self
            .overlay
            .as_ref()
            .and_then(Overlay::actions)
            .map(|panel| (panel.task_id.clone(), panel.generation))
        else {
            return Request::None;
        };
        self.send_chosen(&task_id, generation, offer, values)
    }

    /// The exit labelled `label` in the offer of *Choose the exit*, sent as
    /// the menu sent it. The offer may have changed since the panel was drawn:
    /// then nothing is sent and the bar says so.
    pub(super) fn send_exit_choice(&mut self, label: &str) -> Request {
        let Some(task) = self.list.selected() else {
            return Request::None;
        };
        let (task_id, generation) = (task.task_id.to_string(), task.generation);
        let child = task
            .actions
            .iter()
            .flatten()
            .filter(|offer| offer.id == TaskActionId::Transition)
            .flat_map(|offer| &offer.children)
            .find(|child| child.label.as_deref() == Some(label))
            .cloned();
        let Some(child) = child else {
            self.notify(
                Severity::Warning,
                format!("„{}”: {NOT_OFFERED}", one_line(label)),
            );
            return Request::None;
        };
        self.send_chosen(&task_id, generation, &child, &[])
    }

    /// Sends `offer` to the task `task_id`, as the operator saw it at
    /// `generation`.
    fn send_chosen(
        &mut self,
        task_id: &str,
        generation: u64,
        offer: &TaskActionOffer,
        values: &[(String, String)],
    ) -> Request {
        let label = offer.label.clone().unwrap_or_default();
        let send = offer
            .send
            .as_ref()
            .unwrap_or(&TaskActionSend::Unrecognized)
            .resolve(values);
        let send = match send {
            Ok(ResolvedActionSend::Owner(command)) => ActionSend::Owner(command),
            Ok(ResolvedActionSend::Operator(command)) => ActionSend::Operator(command),
            Ok(ResolvedActionSend::Comment(text)) => ActionSend::Comment(text),
            Ok(ResolvedActionSend::RefreshEnvironment) => ActionSend::RefreshEnvironment,
            // Nothing is sent: the draft is read and the new-task form opens
            // filled from it; creating the task is the form's own send.
            Ok(ResolvedActionSend::Clone) => return self.clone_chosen(task_id),
            Err(reason) => {
                self.notify(Severity::Warning, format!("{}: {reason}", one_line(&label)));
                return Request::None;
            }
        };
        if !self.mutation_allowed() {
            return Request::None;
        }
        let Some(task) = self
            .list
            .tasks()
            .iter()
            .find(|task| task.task_id.as_str() == task_id)
            .cloned()
        else {
            return Request::None;
        };
        self.overlay = None;
        let summary = accepted_summary(&label, &send);
        Request::Act(Box::new(self.action_request(
            &task,
            generation,
            &label.to_lowercase(),
            summary,
            send,
        )))
    }

    /// *Clone* on the task `task_id`: the panel closes and the draft is read.
    fn clone_chosen(&mut self, task_id: &str) -> Request {
        let Some(task) = self
            .list
            .tasks()
            .iter()
            .find(|task| task.task_id.as_str() == task_id)
        else {
            return Request::None;
        };
        let source = CloneSource {
            task_id: task_id.to_string(),
            title: title_of(task),
        };
        self.overlay = None;
        Request::OpenClone(source)
    }

    /// `+` / `-` inside the panel: moves one place, and closes the
    /// panel once there is a move to make.
    fn on_move_shortcut(&mut self, up: bool) -> Request {
        let request = self.step_move(up);
        if request != Request::None {
            self.overlay = None;
        }
        request
    }

    fn on_confirm_key(&mut self, key: &KeyEvent) -> Request {
        match keymap::lookup(Context::Confirm, key) {
            Some(Action::Accept) => {
                let Some(Overlay::Confirm(confirmation)) = self.overlay.take() else {
                    return Request::None;
                };
                if !self.mutation_allowed() {
                    return Request::None;
                }
                match confirmation.confirmed {
                    Confirmed::Act(request) => Request::Act(request),
                    Confirmed::Answer(request) => Request::Answer(request),
                    Confirmed::RemoveRepository(id) => Request::RemoveRepository(id),
                }
            }
            Some(Action::Cancel) => {
                self.overlay = None;
                Request::None
            }
            _ => Request::None,
        }
    }

    /// A paste while something sits over the screen: only a text field (of
    /// the panel's fields step, of a list) takes it. A choice, a harness list
    /// or a `y` / `n` window ignores it.
    pub(super) fn on_overlay_paste(&mut self, pasted: &str) {
        match &mut self.overlay {
            Some(Overlay::Actions(panel)) => {
                panel.form.paste(pasted);
            }
            Some(Overlay::Comment(form)) => {
                form.chooser.paste(pasted);
            }
            _ => {}
        }
    }

    /// Nothing is chosen; the `y` / `n` window has no list.
    pub(super) fn on_overlay_mouse(&mut self, mouse: ListMouse, column: u16, row: u16) {
        if let Some(Overlay::Actions(panel)) = &mut self.overlay {
            panel.sync_generation();
            panel.form.on_choice_mouse(mouse, column, row);
        } else if let Some(chooser) = self.overlay.as_mut().and_then(Overlay::chooser_mut) {
            chooser.on_mouse(mouse, column, row);
        }
    }

    /// A key in the field of a comment: the list's own keys.
    fn on_list_key(&mut self, key: KeyEvent) -> Request {
        let chooser = match &mut self.overlay {
            Some(Overlay::Comment(form)) => &mut form.chooser,
            _ => return Request::None,
        };
        match chooser.on_key(key) {
            ChooserAction::None | ChooserAction::Cleared => Request::None,
            ChooserAction::Cancel => {
                self.overlay = None;
                Request::None
            }
            ChooserAction::Blocked(reason) => {
                self.notify(Severity::Warning, reason);
                Request::None
            }
            ChooserAction::Submit(submission) => match self.overlay.take() {
                Some(Overlay::Comment(form)) => self.chosen_comment(form, &submission),
                _ => Request::None,
            },
        }
    }

    /// The operator wrote a comment: one step, sent at once. What it does is
    /// the server's rule, told on the bar in the words of the stop.
    fn chosen_comment(&mut self, form: CommentForm, submission: &Submission) -> Request {
        if !self.mutation_allowed() {
            return Request::None;
        }
        let Some(task) = self
            .list
            .tasks()
            .iter()
            .find(|task| task.task_id.as_str() == form.task_id)
            .cloned()
        else {
            return Request::None;
        };
        let text = written_text(submission);
        if text.is_empty() {
            self.notify(
                Severity::Warning,
                "write to the agent: type what the agent should see",
            );
            return Request::None;
        }
        self.unsent_messages
            .insert(form.task_id.clone(), text.clone());
        Request::Act(Box::new(self.action_request(
            &task,
            task.generation,
            "comment",
            "comment sent".to_string(),
            ActionSend::Comment(text),
        )))
    }

    /// An action of the client's own or the comment, from a key. Says why on
    /// the bar when it cannot be done; otherwise opens what it needs.
    pub(super) fn invoke(&mut self, action: TaskAction) -> Request {
        let Some(task) = self.list.selected().cloned() else {
            return Request::None;
        };
        if let Availability::Unavailable(reason) = availability(&task, action) {
            self.notify(Severity::Warning, format!("{}: {reason}", verb(action)));
            return Request::None;
        }
        if action.changes_state() && !self.mutation_allowed() {
            return Request::None;
        }
        self.overlay = None;
        match action {
            TaskAction::OpenLink => return self.open_links(),
            TaskAction::Comment => {
                let unsent = self.unsent_messages.get(task.task_id.as_str());
                self.overlay = Some(Overlay::Comment(comment_form(
                    &task,
                    unsent.map(String::as_str),
                )));
            }
        }
        Request::None
    }

    /// Opens the window for a chosen action of the answer panel that cannot
    /// be undone, saying what it does.
    pub(super) fn confirm_answer(
        &mut self,
        request: Box<AnswerRequest>,
        heading: String,
        lines: Vec<String>,
    ) {
        self.overlay = Some(Overlay::Confirm(Confirmation::new(
            request.task_id.clone(),
            heading,
            lines,
            Confirmed::Answer(request),
        )));
    }

    /// The request for `send` to `task`, as the operator saw it at
    /// `generation`. A retry of the same decision — the same command to the
    /// same task, after one that got no answer — reuses its key; an answer,
    /// or a refusal, forgets it.
    pub(super) fn action_request(
        &mut self,
        task: &TaskSummary,
        generation: u64,
        verb: &str,
        summary: String,
        send: ActionSend,
    ) -> ActionRequest {
        let key = self
            .action_keys
            .entry(key_signature(task.task_id.as_str(), &send))
            .or_insert_with(idempotency_key)
            .clone();
        ActionRequest {
            task_id: task.task_id.to_string(),
            title: title_of(task),
            generation,
            key,
            verb: verb.to_string(),
            summary,
            send,
        }
    }

    // -----------------------------------------------------------------
    // Sending
    // -----------------------------------------------------------------

    /// Sends an action. An owner command is answered with the task's new
    /// runner state, which the stream puts in the row; an operator command is
    /// answered with "queued", and the runner's verdict follows as an event.
    /// A refusal says why on the bar and reads the tasks again.
    pub(super) async fn act(&mut self, request: ActionRequest) {
        let ActionRequest {
            task_id,
            title,
            generation,
            key,
            verb,
            mut summary,
            send,
        } = request;
        let signature = key_signature(&task_id, &send);
        let conductor = conductor_command(&send);
        let is_message = matches!(send, ActionSend::Comment(_));
        let had_slot = self.holds_slot(&task_id);
        let result = match send {
            ActionSend::Owner(command) => self
                .client
                .control_command(
                    &task_id,
                    &OwnerCommandRequest {
                        command,
                        idempotency_key: key,
                        expected_generation: Some(generation),
                    },
                )
                .await
                .map(|response| {
                    (
                        None,
                        response.queued_for_slot || response.task.state == TaskState::Queued,
                    )
                }),
            ActionSend::Operator(command) => self
                .client
                .control_operator_command(
                    &task_id,
                    &SubmitOperatorCommandRequest {
                        command,
                        idempotency_key: key,
                        expected_generation: Some(generation),
                    },
                )
                .await
                .map(|response| (Some(response.command), false)),
            ActionSend::Comment(text) => self
                .client
                .control_comment(
                    &task_id,
                    &SubmitCommentRequest {
                        text,
                        idempotency_key: key,
                        expected_generation: Some(generation),
                    },
                )
                .await
                .map(|response| {
                    // Work for a task without a slot resumes it, and the
                    // resume waits when the backend is full.
                    (None, response.task.state == TaskState::Queued)
                }),
            // The bar tells what the refresh found, not only that it went.
            ActionSend::RefreshEnvironment => self
                .client
                .control_refresh_environment(
                    &task_id,
                    &RefreshEnvironmentRequest {
                        expected_generation: Some(generation),
                    },
                )
                .await
                .map(|response| {
                    summary = environment_refresh_notice(&response.outcome);
                    (None, false)
                }),
        };
        match result {
            Ok((None, queued)) => {
                self.action_keys.remove(&signature);
                if is_message {
                    self.unsent_messages.remove(&task_id);
                }
                let note = if queued { QUEUED_FOR_SLOT } else { "" };
                self.notify(Severity::Success, format!("{title}: {summary}{note}"));
            }
            Ok((Some(command), _)) => {
                self.action_keys.remove(&signature);
                // Work for a task without a slot resumes it, and the resume
                // waits when the backend is full.
                if let Some(sent) = conductor {
                    self.conductor_command_sent(&task_id, &sent, command.status);
                }
                let (severity, text) = match command.status {
                    OperatorCommandStatus::Queued => (Severity::Success, summary),
                    OperatorCommandStatus::Applied => (Severity::Success, format!("{verb} done")),
                    OperatorCommandStatus::Rejected => (
                        Severity::Error,
                        rejection_text(&verb, command.detail.as_deref()),
                    ),
                };
                let work = command.status != OperatorCommandStatus::Rejected;
                self.list.note_operator_command(&task_id, command);
                self.after_work_check(
                    &task_id,
                    had_slot || !work,
                    severity,
                    format!("{title}: {text}"),
                );
            }
            Err(error) => {
                let retryable = is_transport(&error);
                if !retryable {
                    self.action_keys.remove(&signature);
                    if let Some(sent) = &conductor {
                        self.conductor_command_refused(&task_id, sent);
                    }
                }
                self.note_transport(&error);
                let (severity, text) = refusal_notice(&title, &verb, &error);
                if matches!(
                    error,
                    ClientError::Refused { .. } | ClientError::Conflict | ClientError::NotFound
                ) {
                    // The read changes the list; the reason is the last word
                    // on the bar once it is in.
                    self.notify_after_refresh(severity, text);
                } else {
                    self.notify(severity, text);
                }
            }
        }
    }

    /// Whether the task holds a slot of its backend (`true` for a task the
    /// list does not know: nothing to wait for).
    pub(super) fn holds_slot(&self, task_id: &str) -> bool {
        self.list
            .tasks()
            .iter()
            .find(|task| task.task_id.as_str() == task_id)
            .is_none_or(|task| task.holds_slot)
    }

    /// Points the browser at a link.
    pub(super) fn open_link(&mut self, link: LinkRequest) {
        let Some(url) = safe_link_url(&link.url) else {
            self.notify(
                Severity::Error,
                format!("{}: the link address is unsafe", link.label),
            );
            return;
        };
        match launch_browser(&url) {
            Ok(()) => self.notify(Severity::Success, format!("opened the link {}", link.label)),
            Err(error) => self.notify(
                Severity::Error,
                format!("link {}: could not start the browser ({error})", link.label),
            ),
        }
    }

    /// Tells the verdict of an operator command on the bar.
    pub(super) fn notify_resolved(&mut self, resolved: &CommandResolved) {
        if let Some(command) = resolved
            .command
            .as_ref()
            .filter(|command| conductor_kind(command).is_some())
        {
            self.conductor_command_settled(&resolved.task_id, command, resolved.status);
        }
        let (severity, text) = resolved_notice(resolved);
        self.notify(severity, text);
    }
}

/// What the bar says of the outcome of an environment refresh.
pub fn environment_refresh_notice(outcome: &EnvironmentRefreshResult) -> String {
    match outcome {
        EnvironmentRefreshResult::Requested { .. } => {
            "environment refresh requested — the controller assembles it at the next start"
                .to_string()
        }
        EnvironmentRefreshResult::Unrecognized => "environment refresh accepted".to_string(),
    }
}

/// What the bar adds when the task waits for a slot after the command.
pub(super) const QUEUED_FOR_SLOT: &str = " — queued, waits for a slot";

/// What the *Conductor* tab sent through the shared path of operator commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ConductorSent {
    /// A message to the conductor; `starts` names the thread it starts.
    Chat { starts: Option<String> },
    /// An undone decision.
    Undo,
}

/// Which command of the conductor's `command` is, if it is one of the two
/// the tab sends.
fn conductor_kind(command: &OperatorCommand) -> Option<ConductorSent> {
    match command {
        OperatorCommand::ConductorChat {
            thread_id,
            new_thread,
            ..
        } => Some(ConductorSent::Chat {
            starts: thread_id.clone().filter(|_| *new_thread),
        }),
        OperatorCommand::UndoDecision { .. } => Some(ConductorSent::Undo),
        _ => None,
    }
}

fn conductor_command(send: &ActionSend) -> Option<ConductorSent> {
    match send {
        ActionSend::Operator(command) => conductor_kind(command),
        ActionSend::Owner(_) | ActionSend::Comment(_) | ActionSend::RefreshEnvironment => None,
    }
}

/// What a command is called in a verdict: "step interruption".
fn command_name(command: Option<&OperatorCommand>) -> String {
    match command {
        Some(OperatorCommand::Interrupt) => "step interruption".to_string(),
        Some(OperatorCommand::StopStep) => "step stop".to_string(),
        Some(OperatorCommand::SelectStep { target, .. }) => {
            format!("selection of the step \"{target}\"")
        }
        Some(OperatorCommand::Transition {
            target,
            forced: false,
            ..
        }) => format!("transition to \"{}\"", one_line(target)),
        Some(OperatorCommand::Transition {
            target,
            forced: true,
            ..
        }) => format!("override to \"{}\"", one_line(target)),
        Some(OperatorCommand::RestartStep { .. }) => "step restart".to_string(),
        Some(OperatorCommand::ConductorChat { .. }) => "message to the conductor".to_string(),
        Some(OperatorCommand::ConfirmProposal { .. } | OperatorCommand::RejectProposal { .. }) => {
            "decision on the conductor proposal".to_string()
        }
        Some(OperatorCommand::UndoDecision { .. }) => "undo of the conductor decision".to_string(),
        // Historical: no longer sent, but still in old event logs.
        Some(OperatorCommand::SetConductorHarness { .. }) => {
            "change of the conductor harness".to_string()
        }
        None => "operator command".to_string(),
    }
}

/// The verdict of the runner on a command, for the bar.
pub fn resolved_notice(resolved: &CommandResolved) -> (Severity, String) {
    let name = command_name(resolved.command.as_ref());
    match resolved.status {
        OperatorCommandStatus::Applied => {
            let tail = match resolved.command {
                Some(OperatorCommand::Transition { .. }) => " — the runner continues",
                _ => "",
            };
            (
                Severity::Success,
                format!("{}: {name} done{tail}", resolved.title),
            )
        }
        _ => (
            Severity::Error,
            format!(
                "{}: {}",
                resolved.title,
                rejection_text(&name, resolved.detail.as_deref())
            ),
        ),
    }
}

fn rejection_text(name: &str, detail: Option<&str>) -> String {
    let reason = detail
        .map(one_line)
        .filter(|reason| !reason.trim().is_empty())
        .unwrap_or_else(|| "no reason given".to_string());
    format!("{name} rejected by the runner — {reason}")
}

/// What the bar says about a command the server refused or could not carry.
pub(super) fn refusal_notice(title: &str, verb: &str, error: &ClientError) -> (Severity, String) {
    if let ClientError::Refused { code, message } = error {
        if code == "backend_at_capacity" {
            return (
                Severity::Warning,
                format!(
                    "{title}: the backend is full — {verb} not done, the task keeps its state \
                     ({}); try again when a slot frees up",
                    one_line(message)
                ),
            );
        }
    }
    if is_transport(error) {
        return (
            Severity::Error,
            format!("{title}: not sent ({verb}) — {}", failure_reason(error)),
        );
    }
    (
        Severity::Error,
        format!("{title}: {verb} rejected — {}", refusal_reason(error)),
    )
}

/// Why the server refused an operator command, in words: the early refusals
/// of the control plane by their code, the rest as the server said it.
pub fn refusal_reason(error: &ClientError) -> String {
    let (ClientError::Refused { code, message } | ClientError::Request { code, message }) = error
    else {
        return failure_reason(error);
    };
    let said = one_line(message);
    let known = match code.as_str() {
        "operator_command_refused" => return said,
        "override_reason_required" => "override needs a reason",
        "override_not_allowed" => "override is not allowed here",
        "illegal_transition" => "this transition is not allowed from the current state",
        "missing_target" => "the transition has no target state",
        "stale_generation" => "the task changed in the meantime",
        "idempotency_key_reused" => "this key was already used for another command",
        _ => return said,
    };
    if said.trim().is_empty() {
        known.to_string()
    } else {
        format!("{known} ({said})")
    }
}

fn key_signature(task_id: &str, send: &ActionSend) -> String {
    format!("{task_id}:{send:?}")
}

/// Points the system's browser at `url`, without waiting for it.
fn launch_browser(url: &str) -> std::io::Result<()> {
    use std::process::{Command, Stdio};
    let mut command = if cfg!(target_os = "macos") {
        Command::new("open")
    } else if cfg!(target_os = "windows") {
        let mut command = Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else {
        Command::new("xdg-open")
    };
    let mut child = command
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // Reaped in the background, so the opener never lingers as a zombie.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

// ---------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------

/// Draws what sits over the screen, if anything, centred in `area`. Where
/// it drew a window that takes clicks: not the action panel drawn in the
/// details.
pub fn render(frame: &mut Frame, area: Rect, app: &mut TaskApp, styles: &Styles) -> Option<Rect> {
    // The dialog's lines are read before the overlay is borrowed to draw.
    let image_lines = app
        .task_image_dialog()
        .map(|dialog| app.task_image_lines(dialog.runtime()))
        .unwrap_or_default();
    let title = app
        .overlay
        .as_ref()
        .and_then(|overlay| {
            app.list
                .tasks()
                .iter()
                .find(|task| Some(task.task_id.as_str()) == overlay.task_id())
        })
        .map(title_of)
        .unwrap_or_default();
    let place = match app.overlay.as_mut()? {
        Overlay::Confirm(confirmation) => render_confirmation(frame, area, confirmation, styles),
        Overlay::Actions(panel) => {
            // Drawn in the details, in the place of the conversation's
            // form, when the details were drawn; here otherwise.
            if panel.in_details {
                return None;
            }
            render_panel_popup(frame, area, &title, panel, styles)
        }
        Overlay::Comment(form) => render_list(
            frame,
            area,
            &format!("Comment · {title}"),
            &mut form.chooser,
            styles,
        ),
        Overlay::Harness(list) => {
            render_list(frame, area, "Default harness", list.chooser_mut(), styles)
        }
        Overlay::Limit(list) => render_list(frame, area, "Task limit", list.chooser_mut(), styles),
        Overlay::TaskImage(dialog) => {
            let title = image_title(dialog.runtime());
            render_task_image(
                frame,
                area,
                title,
                &image_lines,
                dialog.chooser_mut(),
                styles,
            )
        }
    };
    Some(place)
}

fn popup(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

/// Clears `place`, draws a frame in `role` with `title` on it and returns
/// what is inside, one blank column in from either side of the frame.
pub(super) fn framed(
    frame: &mut Frame,
    place: Rect,
    role: Role,
    title: &str,
    styles: &Styles,
) -> Rect {
    let block = styles.popup(&one_line(title), role);
    let inner = block.inner(place);
    frame.render_widget(Clear, place);
    frame.render_widget(block, place);
    inner
}

/// The rows of the action panel's frame and its gap: the panel's own rows
/// come on top.
const PANEL_FRAME_ROWS: u16 = 2;

/// The fewest rows the action panel takes: two entries, or the message that
/// it has none (R7). Below it, the list scrolls.
pub const PANEL_MIN_ROWS: u16 = 4;

/// The rows the action panel would like for an area `width` columns wide,
/// inside its frame.
pub fn panel_height(panel: &ActionPanel, width: u16) -> u16 {
    let inner = match panel.content {
        PanelContent::Entries => panel.form.preferred_height(width.saturating_sub(4)),
        PanelContent::Nothing | PanelContent::NoData => 3,
    };
    inner.max(PANEL_MIN_ROWS) + PANEL_FRAME_ROWS
}

/// Draws the action panel into `place`: a frame titled with the task, and
/// the form, or the message that there is nothing to choose (R6).
pub fn render_panel(
    frame: &mut Frame,
    place: Rect,
    title: &str,
    panel: &mut ActionPanel,
    styles: &Styles,
) {
    // With a form, the frame title carries its path and step. Without one it
    // is `Actions`, which is also the start of the path.
    let mut heading = match panel.content {
        PanelContent::Entries => {
            format!("{} · {}", panel.form.heading(), panel.form.step_text())
        }
        PanelContent::Nothing | PanelContent::NoData => "Actions".to_string(),
    };
    if !title.is_empty() {
        heading.push_str(" · ");
        heading.push_str(title);
    }
    let inner = framed(frame, place, Role::Focus, &heading, styles);
    let message = match panel.content {
        PanelContent::Entries => None,
        PanelContent::Nothing => Some(NOTHING_TEXT),
        PanelContent::NoData => Some(NO_DATA_TEXT),
    };
    match message {
        Some(text) => {
            let mut keys = Vec::new();
            for (key, label) in keymap::hints(Context::Menu)
                .into_iter()
                .filter(|(_, label)| *label == "close")
            {
                keys.push(Span::styled(format!(" {key} "), styles.key_cap()));
                keys.push(Span::raw(format!("{label} ")));
            }
            let lines = vec![
                Line::styled(text, styles.of(Role::Attention)),
                Line::raw(""),
                Line::from(keys),
            ];
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }
        None => stepped::render(frame, inner, &mut panel.form, styles, true),
    }
}

/// The action panel in the middle of `area`, where the details are not drawn.
fn render_panel_popup(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    panel: &mut ActionPanel,
    styles: &Styles,
) -> Rect {
    let width = area.width.saturating_sub(4).min(100);
    let height = panel_height(panel, width).min(area.height.saturating_sub(2));
    let place = popup(area, width, height);
    render_panel(frame, place, title, panel, styles);
    place
}

fn render_list(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    chooser: &mut Chooser,
    styles: &Styles,
) -> Rect {
    let width = area.width.saturating_sub(4).min(100);
    let height = chooser.preferred_height(width.saturating_sub(4)) + 2;
    let place = popup(area, width, height.min(area.height.saturating_sub(2)));
    let inner = framed(frame, place, Role::Focus, title, styles);
    // An overlay has the keys for as long as it is open.
    chooser::render(frame, inner, chooser, styles, true);
    place
}

/// The dialog of an image: what is known, then the entries.
fn render_task_image(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    lines: &[(LineKind, String)],
    chooser: &mut Chooser,
    styles: &Styles,
) -> Rect {
    let width = area.width.saturating_sub(4).min(100);
    let text_width = usize::from(width.saturating_sub(4)).max(1);
    let text_rows = u16::try_from(wrapped_rows(
        lines.iter().map(|(_, line)| one_line(line)),
        text_width,
    ))
    .unwrap_or(u16::MAX);
    let list_rows = chooser.preferred_height(width.saturating_sub(4));
    let height = text_rows
        .saturating_add(1)
        .saturating_add(list_rows)
        .saturating_add(2);
    let place = popup(area, width, height.min(area.height.saturating_sub(2)));
    let inner = framed(frame, place, Role::Focus, title, styles);
    // The list keeps at least a few rows on a low screen; the text gives way.
    let list_height = list_rows.min(inner.height).max(inner.height.min(4));
    let text_height = inner.height.saturating_sub(list_height).saturating_sub(1);
    let text_area = Rect::new(inner.x, inner.y, inner.width, text_height);
    let list_area = Rect::new(
        inner.x,
        inner.y + inner.height - list_height,
        inner.width,
        list_height,
    );
    let text: Vec<Line> = lines
        .iter()
        .map(|(kind, line)| {
            let style = match kind {
                LineKind::Fact => styles.of(Role::Calm),
                LineKind::Heading => styles.strong(Role::Calm),
                LineKind::Warning => styles.of(Role::Attention),
                LineKind::Error => styles.of(Role::Problem),
            };
            Line::styled(one_line(line), style)
        })
        .collect();
    frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), text_area);
    chooser::render(frame, list_area, chooser, styles, true);
    place
}

fn render_confirmation(
    frame: &mut Frame,
    area: Rect,
    confirmation: &Confirmation,
    styles: &Styles,
) -> Rect {
    let width = area.width.saturating_sub(4).min(72);
    let text_width = usize::from(width.saturating_sub(4)).max(1);
    let rows = wrapped_rows(
        confirmation.lines.iter().map(|line| one_line(line)),
        text_width,
    );
    let height = u16::try_from(rows).unwrap_or(u16::MAX).saturating_add(5);
    let place = popup(area, width, height.min(area.height.saturating_sub(2)));
    let inner = framed(frame, place, Role::Problem, &confirmation.heading, styles);
    let mut lines: Vec<Line> = confirmation
        .lines
        .iter()
        .map(|line| {
            let role = if line.starts_with('!') {
                Role::Problem
            } else {
                Role::Calm
            };
            Line::styled(one_line(line), styles.of(role))
        })
        .collect();
    lines.push(Line::raw(""));
    // Only the window's own keys: what else the bar offers is not the point.
    let mut keys = Vec::new();
    for (key, label) in keymap::hints(Context::Confirm).into_iter().take(2) {
        keys.push(Span::styled(format!(" {key} "), styles.key_cap()));
        keys.push(Span::raw(format!("{label} ")));
    }
    lines.push(Line::from(keys));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
    place
}
