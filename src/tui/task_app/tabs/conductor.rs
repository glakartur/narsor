//! *Conductor*: the chat with the task's conductor and the history of its
//! decisions with the undo (U12). The status line names the harness the
//! conductor runs on; it is not chosen per task — the conductor follows the
//! installation's default harness.
//!
//! # What is read
//!
//! One read, `GET /control/v1/tasks/:id/conductor`, serves this tab and the
//! answer panel (U10): [`super::super::detail::DetailRead::Conductor`] lands in
//! [`Conductor::apply`] and in the panel alike, so the conductor is never read
//! twice for the same revision. The chat comes a page at a time, oldest first,
//! continued `?after=<seq>` from the last entry held; `chat_has_more` says the
//! history goes on and `w` asks for the next pages. While the conductor owes an
//! answer (an unanswered message, an invocation under way) the tab is read
//! again every [`POLL`], because the answer is a chat entry and no event says
//! so.
//!
//! The answer is one of four things, each with its place in the tab:
//!
//! * the conductor's view — shown; when it says `available = false` the tab
//!   shows the reason and has no field to write in (the history stays, to read);
//! * `Unavailable { message }` (a remote task whose runner is not there) — the
//!   message, in the tab;
//! * a failed read (`503` with a reason, a refusal) — the reason, in the tab;
//!   neither touches the state of the connection;
//! * nothing yet — "loading the conductor…".
//!
//! # What the operator can do
//!
//! * `Tab` writes to the conductor: a text box (the shared [`Chooser`] field, so
//!   `Ctrl+J` is a new line, `Tab` or `Esc` leaves it with the text kept and
//!   `Shift+Delete` clears it);
//!   `Enter` sends `ConductorChat` through the operator commands. What is typed
//!   survives a refresh and a move to another task, and counts as a draft when
//!   the operator quits.
//! * `u` undoes the selected decision after a `y` / `n` window.
//!
//! Nothing that waits for the operator is answered here, a proposal of the
//! conductor's (an `AttentionKind::ConductorProposal`) included: the tab shows
//! no answer panel, only one waiting line that says who waits, for what, and
//! that the answer is given on *Progress* ([`super::super::panel::line`]).
//!
//! Every text that comes from the conductor or the runner is passed through
//! [`sanitize`] or [`one_line`] before it is drawn; the operator's own text is
//! sent exactly as typed.

use std::time::{Duration, Instant};

use crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::conductor::{ChatEntry, ConductorView, ConductorWork};
use crate::controller_protocol::{
    ConductorReadResponse, ConversationUnavailableReason, TaskSummary,
};
use crate::domain::ConductorPurpose;
use crate::tui::chat::{tab_entry, tab_items, undo_lines, ChatItem, TAB_KEYS};
use crate::tui::chooser::{self, Chooser, ChooserAction, ChooserField, ChooserItem, Submission};
use crate::tui::form::events::{Direction, Growth};
use crate::tui::keymap::{key_of, Action, Context};
use crate::tui::style::{Role, Styles};
use crate::tui::transcript::{DisplayMode, TranscriptId, TranscriptState};
use narsor_protocol::controller::{
    thread_title, OperatorCommand, OperatorCommandStatus, MAIN_THREAD_ID,
};

use super::super::super::scroll::one_line;
use super::super::actions::{ActionSend, ConductorSent, Confirmation, Confirmed, Overlay};
use super::super::background::{DetailJob, JobKey};
use super::super::detail::{fit_cells, short_age};
use super::super::layout::first_row;
use super::super::notify::Severity;
use super::super::{DetailTab, Focus, Request, TaskApp};
use super::activity::{activity_line, Glyphs};
use super::conversation::{
    render_strip, render_transcript, select_drawn, transcript_action, StripItem,
};
use super::READER_RETRY;

/// Pages of the chat read in one go; a longer history is read on with `w`.
pub const MAX_PAGES: usize = 10;

/// How often the tab is read again while the conductor owes an answer.
pub const POLL: Duration = Duration::from_secs(2);

/// The name of the one field of the text box.
const MESSAGE: &str = "message";

/// A thread a message from this tab started, while the conductor's view
/// does not list it yet.
#[derive(Debug, Clone)]
struct Started {
    id: String,
    /// Its title, as the runner gives it.
    title: String,
    /// The text of the message that starts it.
    text: String,
    /// Whether the control plane took the message that starts it. Until it
    /// did, every message to the thread still starts it.
    taken: bool,
}

/// What the tab can say of the conductor right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// Nothing was read yet.
    Loading,
    /// The first read failed, for this reason.
    Failed(String),
    /// There is no conductor to talk to, for this reason.
    Unavailable(String),
    /// A conductor runs and can be written to.
    Ready,
}

/// What the tab remembers per task.
#[derive(Debug, Clone)]
pub struct Conductor {
    entries: Vec<ChatEntry>,
    items: Vec<ChatItem>,
    view: Option<ConductorView>,
    /// The runner or the relay said "not now", in words.
    note: Option<String>,
    /// Why the last read failed.
    failure: Option<String>,
    /// The last read was told "the reader is starting" (D63): the tab says
    /// it is loading and asks again after [`READER_RETRY`].
    starting: bool,
    has_more: bool,
    more_wanted: bool,
    revision: Option<u64>,
    read_at: Option<Instant>,
    transcript: TranscriptState,
    composer: Chooser,
    window: Option<Rect>,
    task_id: String,
    /// The chat thread shown, by its id; none while "new chat" is selected.
    thread: Option<String>,
    /// A thread a message from this tab started, while the conductor's view
    /// does not list it yet.
    started: Option<Started>,
}

impl Conductor {
    /// An empty tab for `task_id`.
    pub fn new(task_id: &str) -> Self {
        Self {
            task_id: task_id.to_string(),
            thread: Some(MAIN_THREAD_ID.to_string()),
            started: None,
            entries: Vec::new(),
            items: Vec::new(),
            view: None,
            note: None,
            failure: None,
            starting: false,
            has_more: false,
            more_wanted: false,
            revision: None,
            read_at: None,
            transcript: TranscriptState::new(TranscriptId::from(format!("conductor:{task_id}"))),
            composer: new_composer(""),
            window: None,
        }
    }

    /// The conductor's view as last read, without the chat (that is
    /// [`Self::items`]).
    pub fn view(&self) -> Option<&ConductorView> {
        self.view.as_ref()
    }

    /// The history read so far, with the state of each entry.
    pub fn items(&self) -> &[ChatItem] {
        &self.items
    }

    /// The reader of the history.
    pub fn transcript(&self) -> &TranscriptState {
        &self.transcript
    }

    /// Why the last read failed.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// What the runner or the relay said when it could not answer.
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// Whether the history goes on after the last entry held.
    pub fn has_more(&self) -> bool {
        self.has_more
    }

    /// Whether the operator asked for the next page and it is not read yet.
    pub fn wants_more(&self) -> bool {
        self.more_wanted
    }

    /// The sequence of the last entry held: the next read continues after it.
    pub fn last_sequence(&self) -> u64 {
        self.entries.last().map_or(0, |entry| entry.sequence)
    }

    /// Whether the conductor owes an answer: a message unanswered, or an
    /// invocation under way.
    pub fn awaits_answer(&self) -> bool {
        self.view.as_ref().is_some_and(|view| {
            !view.unanswered_chat.is_empty() || view.working.iter().any(|work| work.running)
        })
    }

    /// What the tab can say of the conductor of `task`: the read's own word
    /// first, then the row's — a runner that reports no conductor says why
    /// before the tab was ever read.
    pub fn standing(&self, task: &TaskSummary) -> Standing {
        if let Some(note) = &self.note {
            return Standing::Unavailable(note.clone());
        }
        if let Some(view) = &self.view {
            return if view.available {
                Standing::Ready
            } else {
                Standing::Unavailable(unavailable_text(view.unavailable_reason.as_deref()))
            };
        }
        if let Some(runner) = task
            .runner
            .as_ref()
            .filter(|runner| !runner.conductor_available)
        {
            return Standing::Unavailable(unavailable_text(
                runner.conductor_unavailable_reason.as_deref(),
            ));
        }
        match &self.failure {
            Some(reason) => Standing::Failed(reason.clone()),
            None => Standing::Loading,
        }
    }

    /// Whether the tab must be read for a task at `revision`: it was not read
    /// at this revision, the operator asked for more, or the conductor owes an
    /// answer and a moment has passed.
    pub fn needs_read(&self, revision: u64, now: Instant) -> bool {
        if self.revision != Some(revision) {
            return true;
        }
        if self.more_wanted && self.has_more {
            return true;
        }
        if self.starting {
            return self
                .read_at
                .is_none_or(|at| now.saturating_duration_since(at) >= READER_RETRY);
        }
        self.works()
            && self
                .read_at
                .is_none_or(|at| now.saturating_duration_since(at) >= POLL)
    }

    /// Whether the last read was told "the reader is starting".
    pub fn is_starting(&self) -> bool {
        self.starting
    }

    /// Makes the tab due for a new read, keeping what is shown.
    pub fn invalidate(&mut self) {
        self.revision = None;
    }

    /// Asks for the next page of the chat. Returns whether there is one.
    pub fn request_more(&mut self) -> bool {
        self.more_wanted = self.has_more;
        self.more_wanted
    }

    // -- the chat threads ----------------------------------------------------

    /// Whether the tab shows the chat list: the runner keeps chat threads.
    /// An older runner lists none, and the tab works as before threads: one
    /// chat, read and written with no thread named.
    pub fn shows_chat_list(&self) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| !view.threads.is_empty())
    }

    /// The id of the chat thread shown; none while "new chat" is selected.
    pub fn selected_thread(&self) -> Option<&str> {
        self.thread.as_deref()
    }

    /// The chat list, left to right: "new chat" (no thread), the main
    /// thread, then the others in the order the view gives — a thread this
    /// tab started and the view does not list yet comes first among them.
    /// Empty while the tab shows no chat list.
    fn chat_list(&self) -> Vec<(Option<&str>, String)> {
        let Some(view) = self.view.as_ref().filter(|_| self.shows_chat_list()) else {
            return Vec::new();
        };
        let mut list = vec![
            (None, "new chat".to_string()),
            (Some(MAIN_THREAD_ID), "main".to_string()),
        ];
        if let Some(started) = &self.started {
            list.push((Some(started.id.as_str()), started.title.clone()));
        }
        list.extend(
            view.threads
                .iter()
                .filter(|thread| thread.id != MAIN_THREAD_ID)
                .map(|thread| {
                    // A thread whose first message was not written has no
                    // title; it shows the start of its id, as on the web.
                    let title = if thread.title.trim().is_empty() {
                        thread.id.chars().take(8).collect()
                    } else {
                        thread.title.clone()
                    };
                    (Some(thread.id.as_str()), one_line(&title))
                }),
        );
        list
    }

    /// Where the selected chat is on the list.
    fn chat_index(&self) -> usize {
        let selected = self.thread.as_deref();
        self.chat_list()
            .iter()
            .position(|(id, _)| *id == selected)
            .unwrap_or(1)
    }

    /// `←` / `→`: the chat `by` places along the list, with its own history
    /// read from the start. Returns whether the selection moved.
    pub fn select_chat(&mut self, by: isize) -> bool {
        let list = self.chat_list();
        let to = self.chat_index() as isize + by;
        let Some((id, _)) = usize::try_from(to).ok().and_then(|to| list.get(to)) else {
            return false;
        };
        let id = id.map(str::to_string);
        self.show_thread(id);
        true
    }

    /// Shows the thread `id` (none: "new chat") with an empty history and
    /// its own reader, due for a read.
    fn show_thread(&mut self, id: Option<String>) {
        let reader = format!("conductor:{}:{}", self.task_id, id.as_deref().unwrap_or(""));
        self.thread = id;
        self.entries.clear();
        self.items.clear();
        self.has_more = false;
        self.more_wanted = false;
        self.transcript = TranscriptState::new(TranscriptId::from(reader));
        self.invalidate();
    }

    /// Whether `id` is the thread this tab started and the view does not
    /// list yet.
    fn is_started(&self, id: &str) -> bool {
        self.started
            .as_ref()
            .is_some_and(|started| started.id == id)
    }

    /// The thread the chat is read from. None without a chat list (the one
    /// chat of an older runner), and while the selected chat has no history
    /// to read yet ("new chat", a thread the view does not list yet): that
    /// read serves the conductor's view only.
    pub fn read_thread(&self) -> Option<String> {
        if !self.shows_chat_list() {
            return None;
        }
        self.thread
            .as_deref()
            .filter(|id| !self.is_started(id))
            .map(str::to_string)
    }

    /// Whether a read of [`Self::read_thread`] brings the chat shown.
    fn reads_chat(&self) -> bool {
        !self.shows_chat_list() || self.read_thread().is_some()
    }

    /// Where a message of `text` goes: `(thread_id, new_thread)`. Without a
    /// chat list, to the one chat. On "new chat" it starts a thread under an
    /// id chosen here, which the list then selects. Until the control plane
    /// took that message, a message to the thread still starts it: the same
    /// text again is the same command under the same key, so the control
    /// plane takes it once. Once it took it, a message goes to the thread as
    /// to any other: the runner applies a task's commands in order, so the
    /// thread exists when it gets there, and it refuses to start a thread
    /// twice. A start that is refused takes the tab back to "new chat"
    /// ([`Self::start_refused`]).
    fn send_target(&mut self, text: &str) -> (Option<String>, bool) {
        if !self.shows_chat_list() {
            return (None, false);
        }
        let Some(id) = self.thread.clone() else {
            // The same text sent again from "new chat" before the control
            // plane took the first send is the same start, not a new thread.
            let pending = self
                .started
                .as_ref()
                .filter(|started| !started.taken && started.text == text);
            let id = pending.map_or_else(
                || uuid::Uuid::new_v4().to_string(),
                |started| started.id.clone(),
            );
            self.started = Some(Started {
                id: id.clone(),
                title: one_line(&thread_title(text)),
                text: text.to_string(),
                taken: false,
            });
            self.show_thread(Some(id.clone()));
            return (Some(id), true);
        };
        let starts = self
            .started
            .as_ref()
            .is_some_and(|started| started.id == id && !started.taken);
        (Some(id), starts)
    }

    /// The control plane took the message that starts `thread_id`.
    fn start_taken(&mut self, thread_id: &str) {
        if let Some(started) = self
            .started
            .as_mut()
            .filter(|started| started.id == thread_id)
        {
            started.taken = true;
        }
    }

    /// The control plane or the runner refused the message that starts
    /// `thread_id`: there is no such thread. When it is the thread this tab
    /// started, the tab forgets it and, if it was shown, goes back to "new
    /// chat", so the next message starts a thread again. Returns whether it
    /// was that thread.
    fn start_refused(&mut self, thread_id: &str) -> bool {
        if !self.is_started(thread_id) {
            return false;
        }
        self.started = None;
        if self.thread.as_deref() == Some(thread_id) {
            self.show_thread(None);
        }
        true
    }

    /// Whether the conductor works: an invocation of it is pending, or it
    /// owes an answer. The activity row under the chat shows only then.
    pub fn works(&self) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| !view.working.is_empty())
            || self.awaits_answer()
    }

    /// Takes a read in. A failed read keeps what is shown and says why; the
    /// chat of a good one is added after the entries held.
    pub fn apply(
        &mut self,
        revision: u64,
        now: Instant,
        result: Result<ConductorReadResponse, String>,
    ) {
        self.revision = Some(revision);
        self.read_at = Some(now);
        self.more_wanted = false;
        self.starting = matches!(
            result,
            Ok(ConductorReadResponse::Unavailable {
                reason: ConversationUnavailableReason::ReaderStarting,
                ..
            })
        );
        match result {
            Ok(ConductorReadResponse::Available { conductor, .. }) => {
                let mut view = *conductor;
                let after = self.last_sequence();
                let page = std::mem::take(&mut view.chat);
                // A read that serves the view only brings no chat to show.
                let reads_chat = self.reads_chat();
                if reads_chat {
                    self.entries
                        .extend(page.into_iter().filter(|entry| entry.sequence > after));
                }
                self.has_more = reads_chat && view.chat_has_more;
                let listed = self.started.as_ref().is_some_and(|started| {
                    view.threads.iter().any(|thread| thread.id == started.id)
                });
                self.view = Some(view);
                self.note = None;
                self.failure = None;
                self.rebuild();
                if listed {
                    // The thread this tab started is listed now: its
                    // history is due.
                    self.started = None;
                    self.invalidate();
                }
            }
            // What is held stays, and the tab reads "loading" until the
            // reader answers; the next read is due after a pause.
            Ok(ConductorReadResponse::Unavailable {
                reason: ConversationUnavailableReason::ReaderStarting,
                ..
            }) => {
                self.note = None;
                self.failure = None;
                self.has_more = false;
            }
            Ok(ConductorReadResponse::Unavailable { message, .. }) => {
                self.note = Some(message);
                self.failure = None;
                self.has_more = false;
            }
            Err(reason) => self.failure = Some(reason),
        }
    }

    /// Puts the history together again from the entries and the view.
    fn rebuild(&mut self) {
        let decisions = self
            .view
            .as_ref()
            .map_or(&[][..], |view| view.decisions.as_slice());
        self.items = tab_items(&self.entries, decisions);
        let proposals = self
            .view
            .as_ref()
            .map_or(&[][..], |view| view.proposals.as_slice());
        let entries = self
            .items
            .iter()
            .map(|item| {
                let proposal = proposals
                    .iter()
                    .find(|proposal| proposal.proposal_id == item.entry.id);
                tab_entry(item, proposal)
            })
            .collect();
        self.transcript.replace_entries(entries);
    }

    /// What a key does to the reader of the history.
    pub fn on_action(&mut self, action: Action) {
        transcript_action(&mut self.transcript, action);
    }

    pub fn scroll_by(&mut self, lines: isize) {
        self.transcript.scroll_by(lines);
    }

    pub fn click(&mut self, column: u16, row: u16) {
        select_drawn(&mut self.transcript, self.window, column, row);
    }

    /// The decision the reader is on, when it is one that can be undone.
    pub fn selected_undoable(&self) -> Option<&ChatItem> {
        let selected = self.transcript.selected_entry()?;
        self.items
            .iter()
            .find(|item| item.entry.id == selected.as_str())
            .filter(|item| item.undoable_decision().is_some())
    }

    // -- the text box --------------------------------------------------------

    /// Whether keys are typed into the text box.
    pub fn is_typing(&self) -> bool {
        self.composer.is_typing()
    }

    /// Whether the text box waits for the confirmation of its send.
    pub fn is_confirming(&self) -> bool {
        self.composer.is_confirming()
    }

    /// Puts the keys in the text box.
    pub fn begin_compose(&mut self) {
        self.composer.enter_fields();
    }

    /// Takes the keys out of the text box; what was typed stays.
    pub fn end_compose(&mut self) {
        self.composer.leave_fields();
    }

    /// Folds a key into the text box.
    pub fn compose_key(&mut self, key: KeyEvent) -> ChooserAction {
        self.composer.on_key(key)
    }

    /// Folds pasted text into the text box. Returns whether it took it.
    pub fn compose_paste(&mut self, pasted: &str) -> bool {
        self.composer.paste(pasted)
    }

    /// What was typed and not sent.
    pub fn draft(&self) -> &str {
        self.composer
            .fields_of(0)
            .first()
            .map_or("", ChooserField::value)
    }

    /// Forgets what was typed.
    pub fn clear_draft(&mut self) {
        self.set_draft("");
    }

    /// Puts `text` in the text box in place of what it holds.
    fn set_draft(&mut self, text: &str) {
        let typing = self.composer.is_typing();
        self.composer = new_composer(text);
        if typing {
            self.composer.enter_fields();
        }
    }
}

/// The text box: one entry with one required, multi-line field.
fn new_composer(text: &str) -> Chooser {
    let composer = Chooser::new(vec![ChooserItem::new(
        "Message to the conductor",
        "The conductor answers with an entry in the chat; its proposals are answered on \
         Progress.",
    )
    .with_field(ChooserField::multiline(MESSAGE).required().with_value(text))]);
    composer.confirming_submit().clearing_drafts()
}

fn unavailable_text(reason: Option<&str>) -> String {
    match reason
        .map(one_line)
        .filter(|reason| !reason.trim().is_empty())
    {
        Some(reason) => reason,
        None => "the conductor does not work for this task".to_string(),
    }
}

/// What the conductor is doing, in a word.
fn purpose_word(purpose: ConductorPurpose) -> &'static str {
    match purpose {
        ConductorPurpose::ChooseOutput | ConductorPurpose::ChooseOutputAfterReprompt => {
            "chooses the exit of the step"
        }
        ConductorPurpose::AnswerAgentQuestion => "answers the agent question",
        ConductorPurpose::DiagnoseFailure => "diagnoses the failed step",
        ConductorPurpose::ReplyToChat => "replies to a message",
        ConductorPurpose::SummarizeGate => "summarises the gate",
        ConductorPurpose::GenerateTitle => "gives the task a title",
        ConductorPurpose::DecideFork => "decides the fork",
        ConductorPurpose::Unrecognized => "works",
    }
}

// ---------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------

/// Draws the tab into `area`: what the conductor is, the history, the
/// activity row (while the conductor owes an answer), the text box (while it
/// is written in or holds a draft) and the keys. `focused` says the keys are
/// in the tab; while the operator writes they are in the text box, not on the
/// history.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    styles: &Styles,
    conductor: &mut Conductor,
    task: &TaskSummary,
    stale: bool,
    focused: bool,
    glyphs: Glyphs,
) {
    let glyph = glyphs.moving;
    let grey = |role: Role| if stale { Role::Done } else { role };
    let standing = conductor.standing(task);
    let ready = standing == Standing::Ready;

    let mut top = vec![standing_line(
        &standing, conductor, task, styles, stale, glyph,
    )];
    if ready {
        if let Some(reason) = conductor.failure() {
            top.push(Line::styled(
                format!("✗ could not refresh ({})", one_line(reason)),
                styles.of(grey(Role::Problem)),
            ));
        }
    }
    let top_rows = rows(top.len(), area.height);
    let mut bottom: Vec<Line<'static>> = Vec::new();
    let mut box_rows = 0;
    if ready {
        if conductor.is_typing() {
            // The box grows upward over the history, to half the tab; past
            // that the text scrolls inside it.
            conductor.composer.set_growth(Growth {
                direction: Direction::Up,
                limit_rows: usize::from(area.height / 2),
            });
            box_rows = conductor
                .composer
                .preferred_rows(usize::from(area.width))
                .max(2);
        } else if !conductor.draft().is_empty() {
            bottom.push(Line::styled(
                format!(
                    "✎ draft: {}",
                    fit_cells(
                        &one_line(conductor.draft()),
                        usize::from(area.width).saturating_sub(10)
                    )
                ),
                styles.of(grey(Role::Attention)),
            ));
        }
    }
    bottom.push(key_line(conductor, ready, styles));
    let bottom_rows = rows(bottom.len(), area.height.saturating_sub(top_rows));

    let [header, body, text_box, footer] = split(area, top_rows, box_rows, bottom_rows);
    frame.render_widget(Paragraph::new(top), header);
    // While the conductor works, the activity row is right under the chat;
    // it is gone when the conductor is done.
    let body = if conductor.works() && body.height >= 2 {
        frame.render_widget(
            Paragraph::new(activity_line(
                styles,
                glyphs,
                true,
                Role::Live,
                "the conductor works",
                stale,
            )),
            Rect::new(body.x, body.bottom() - 1, body.width, 1),
        );
        Rect::new(body.x, body.y, body.width, body.height - 1)
    } else {
        body
    };
    let history_focused = focused && !conductor.is_typing();
    render_history(
        frame,
        body,
        styles,
        conductor,
        ready,
        stale,
        history_focused,
    );
    if box_rows > 0 {
        chooser::render_fields(
            frame,
            text_box,
            &conductor.composer,
            styles,
            focused && conductor.is_typing(),
        );
    }
    frame.render_widget(Paragraph::new(bottom), footer);
}

/// Draws the chat list over `area` as the strip of steps is drawn: "new
/// chat", the main thread and the other threads in one row, the selected one
/// marked, and a rule under them.
pub fn render_chat_list(
    frame: &mut Frame,
    area: Rect,
    styles: &Styles,
    conductor: &Conductor,
    focused: bool,
    stale: bool,
) {
    let items: Vec<StripItem> = conductor
        .chat_list()
        .into_iter()
        .map(|(id, name)| StripItem {
            prefix: id
                .is_none()
                .then(|| Span::styled("+ ", styles.of(Role::Done))),
            name,
        })
        .collect();
    render_strip(
        frame,
        area,
        styles,
        &items,
        conductor.chat_index(),
        focused,
        stale,
    );
}

fn rows(wanted: usize, available: u16) -> u16 {
    u16::try_from(wanted).unwrap_or(u16::MAX).min(available)
}

/// The header, the history, the text box and the footer, top to bottom.
fn split(area: Rect, top: u16, text_box: u16, bottom: u16) -> [Rect; 4] {
    let text_box = text_box.min(area.height.saturating_sub(top + bottom));
    let body = area.height.saturating_sub(top + text_box + bottom);
    let at = |y: u16, height: u16| Rect::new(area.x, area.y + y, area.width, height);
    [
        at(0, top),
        at(top, body),
        at(top + body, text_box),
        at(top + body + text_box, bottom),
    ]
}

/// The line over the history: who the conductor is, or why there is none.
fn standing_line(
    standing: &Standing,
    conductor: &Conductor,
    task: &TaskSummary,
    styles: &Styles,
    stale: bool,
    glyph: &str,
) -> Line<'static> {
    let grey = |role: Role| if stale { Role::Done } else { role };
    let mark = Span::styled("◆ ", styles.of(grey(Role::Conductor)));
    match standing {
        Standing::Loading => Line::from(vec![
            mark,
            Span::styled(
                format!("{glyph} loading the conductor…"),
                styles.of(Role::Done),
            ),
        ]),
        Standing::Failed(reason) => Line::styled(
            format!("✗ could not load the conductor ({})", one_line(reason)),
            styles.of(grey(Role::Problem)),
        ),
        Standing::Unavailable(reason) => Line::from(vec![
            mark,
            Span::styled(
                format!("conductor unavailable: {}", one_line(reason)),
                styles.of(grey(Role::Attention)),
            ),
        ]),
        Standing::Ready => {
            let view = conductor.view();
            let harness = view
                .and_then(|view| view.harness.as_deref())
                .map(one_line)
                .filter(|harness| !harness.is_empty());
            let mut spans = vec![
                mark,
                Span::styled("conductor", styles.of(grey(Role::Conductor))),
            ];
            if let Some(harness) = harness {
                spans.push(Span::styled(
                    format!(" · harness {harness}"),
                    styles.of(Role::Done),
                ));
            }
            if let Some(work) = view.and_then(|view| view.working.first()) {
                spans.push(Span::styled(
                    format!(" · {}", working_text(work, task)),
                    styles.of(grey(Role::Live)),
                ));
            } else if conductor.awaits_answer() {
                spans.push(Span::styled(
                    " · will answer soon",
                    styles.of(grey(Role::Live)),
                ));
            }
            Line::from(spans)
        }
    }
}

fn working_text(work: &ConductorWork, task: &TaskSummary) -> String {
    let age = short_age((task.as_of - work.since).num_seconds());
    if work.running {
        format!("{} ({age})", purpose_word(work.purpose))
    } else {
        format!("queued: {} ({age})", purpose_word(work.purpose))
    }
}

/// The keys of the tab, from the key map.
fn key_line(conductor: &Conductor, ready: bool, styles: &Styles) -> Line<'static> {
    let mut parts: Vec<String> = Vec::new();
    if conductor.is_typing() {
        let named =
            |action, what: &str| key_of(Context::Form, action).map(|key| format!("{key} {what}"));
        parts.extend(named(Action::Submit, "send"));
        parts.extend(named(Action::Newline, "new line"));
        parts.extend(
            key_of(Context::Panel, Action::ClearDraft).map(|key| format!("{key} clear draft")),
        );
        parts.extend(
            key_of(Context::Form, Action::Cancel).map(|key| format!("Tab/{key} end typing")),
        );
    } else {
        let named =
            |action, what: &str| key_of(TAB_KEYS, action).map(|key| format!("{key} {what}"));
        if ready {
            parts.extend(named(Action::Compose, "write"));
            if let (true, Some(prev), Some(next)) = (
                conductor.shows_chat_list(),
                key_of(TAB_KEYS, Action::PrevChat),
                key_of(TAB_KEYS, Action::NextChat),
            ) {
                parts.push(format!("{prev}/{next} chat"));
            }
            parts.extend(named(Action::UndoDecision, "undo decision"));
        }
        if conductor.has_more() {
            parts.extend(named(Action::LoadMore, "more entries"));
        }
    }
    Line::styled(parts.join(" · "), styles.of(Role::Done))
}

fn render_history(
    frame: &mut Frame,
    area: Rect,
    styles: &Styles,
    conductor: &mut Conductor,
    ready: bool,
    stale: bool,
    focused: bool,
) {
    conductor.window = None;
    if area.height == 0 {
        return;
    }
    if conductor.transcript.entries().is_empty() {
        let text = if ready && conductor.thread.is_none() {
            "new chat — write the first message"
        } else if ready {
            "no entries — write to the conductor"
        } else {
            ""
        };
        frame.render_widget(
            Paragraph::new(Line::styled(text, styles.of(Role::Done))),
            area,
        );
        return;
    }
    let raw = conductor.transcript.mode() == DisplayMode::Raw;
    let mut body = area;
    if raw {
        frame.render_widget(
            Paragraph::new(Line::styled(
                "raw view (Ctrl+V goes back)",
                styles.of(Role::Attention),
            )),
            first_row(area),
        );
        body = Rect::new(
            area.x,
            area.y + 1,
            area.width,
            area.height.saturating_sub(1),
        );
    }
    conductor.window = Some(body);
    render_transcript(
        frame,
        body,
        styles,
        &mut conductor.transcript,
        stale,
        focused,
    );
}

// ---------------------------------------------------------------------
// The application's part
// ---------------------------------------------------------------------

impl TaskApp {
    /// Whether keys go into the text box of the *Conductor* tab: `q` and `?`
    /// are text then.
    pub(in crate::tui::task_app) fn conductor_typing(&self) -> bool {
        matches!(self.view, super::super::View::Tasks)
            && self.focus == Focus::Details
            && self.detail.tab == DetailTab::Conductor
            && !self.panel_focused()
            && self.overlay.is_none()
            && self
                .list
                .selected_id()
                .and_then(|id| self.detail.view(id))
                .is_some_and(|view| view.conductor().is_typing())
    }

    /// Whether the text box asks to confirm the send.
    pub(in crate::tui::task_app) fn conductor_confirming(&self) -> bool {
        self.conductor_typing()
            && self
                .list
                .selected_id()
                .and_then(|id| self.detail.view(id))
                .is_some_and(|view| view.conductor().is_confirming())
    }

    /// A key typed into the text box.
    pub(in crate::tui::task_app) fn on_conductor_typing_key(&mut self, key: KeyEvent) -> Request {
        let Some(id) = self.list.selected_id().map(str::to_string) else {
            return Request::None;
        };
        let action = self.detail.view_mut(&id).conductor.compose_key(key);
        let request = match action {
            ChooserAction::Cleared => {
                self.notify(Severity::Success, "draft cleared");
                Request::None
            }
            ChooserAction::None => Request::None,
            ChooserAction::Cancel => {
                self.detail.view_mut(&id).conductor.end_compose();
                Request::None
            }
            ChooserAction::Blocked(reason) => {
                self.notify(Severity::Warning, reason);
                Request::None
            }
            ChooserAction::Submit(submission) => self.send_chat(&id, &submission),
        };
        self.sync_draft(&id);
        request
    }

    /// Leaves the text box of the selected task; what was typed stays.
    pub(in crate::tui::task_app) fn end_conductor_compose(&mut self) {
        if let Some(id) = self.list.selected_id().map(str::to_string) {
            self.detail.view_mut(&id).conductor.end_compose();
            self.sync_draft(&id);
        }
    }

    /// A paste into the text box: it stays there as a draft, never sent.
    pub(in crate::tui::task_app) fn on_conductor_paste(&mut self, pasted: &str) {
        let Some(id) = self.list.selected_id().map(str::to_string) else {
            return;
        };
        if self.detail.view_mut(&id).conductor.compose_paste(pasted) {
            self.sync_draft(&id);
        }
    }

    /// Keeps the draft the application remembers for `task_id` true to what
    /// its panel and its text box hold.
    pub(in crate::tui::task_app) fn sync_draft(&mut self, task_id: &str) {
        if let Some(view) = self.detail.view(task_id) {
            let text = view.draft_text();
            self.detail.set_draft(task_id, text);
        }
    }

    /// `Enter` in the text box: the message, as typed, goes to the conductor.
    /// The text stays in the box until the control plane has taken it.
    fn send_chat(&mut self, id: &str, submission: &Submission) -> Request {
        let Some(text) = submission
            .values
            .iter()
            .find(|(name, _)| name == MESSAGE)
            .map(|(_, value)| value.clone())
        else {
            return Request::None;
        };
        let Some(task) = self.selected_conductor_task(id, "message to the conductor") else {
            return Request::None;
        };
        if !self.mutation_allowed() {
            return Request::None;
        }
        let conductor = &mut self.detail.view_mut(id).conductor;
        let shown = conductor.thread.clone();
        let (thread_id, new_thread) = conductor.send_target(&text);
        if conductor.thread != shown {
            self.abort_conductor_read(id);
        }
        let send = ActionSend::Operator(OperatorCommand::ConductorChat {
            text,
            thread_id,
            new_thread,
        });
        Request::Act(Box::new(self.action_request(
            &task,
            task.generation,
            "message to the conductor",
            "message sent to the conductor".to_string(),
            send,
        )))
    }

    /// The task `id` when its conductor can be written to, otherwise says why
    /// on the bar, under `what`.
    fn selected_conductor_task(&mut self, id: &str, what: &str) -> Option<TaskSummary> {
        let task = self
            .list
            .tasks()
            .iter()
            .find(|task| task.task_id.as_str() == id)?
            .clone();
        let standing = self.detail.view_mut(id).conductor().standing(&task);
        let reason = match standing {
            Standing::Ready => return Some(task),
            Standing::Loading => "the conductor state is not loaded yet".to_string(),
            Standing::Failed(reason) => format!("could not load the conductor ({reason})"),
            Standing::Unavailable(reason) => reason,
        };
        self.notify(Severity::Warning, format!("{what}: {}", one_line(&reason)));
        None
    }

    /// A key of the tab that is not about reading: `Tab`, `u`, `w`, and the
    /// arrows of the chat list, which do nothing on another tab.
    pub(in crate::tui::task_app) fn on_conductor_action(&mut self, action: Action) -> Request {
        let Some(id) = self.list.selected_id().map(str::to_string) else {
            return Request::None;
        };
        if matches!(action, Action::PrevChat | Action::NextChat)
            && self.detail.tab != DetailTab::Conductor
        {
            return Request::None;
        }
        if self.detail.tab != DetailTab::Conductor {
            let key = key_of(TAB_KEYS, action).unwrap_or_default();
            self.notify(
                Severity::Warning,
                format!("{key}: this works on the Conductor tab"),
            );
            return Request::None;
        }
        match action {
            Action::Compose => {
                if self
                    .selected_conductor_task(&id, "message to the conductor")
                    .is_some()
                {
                    self.detail.view_mut(&id).conductor.begin_compose();
                }
            }
            Action::UndoDecision => self.ask_undo(&id),
            Action::LoadMore => self.load_more(&id),
            Action::PrevChat | Action::NextChat => {
                let by = if action == Action::PrevChat { -1 } else { 1 };
                if self.detail.view_mut(&id).conductor.select_chat(by) {
                    self.abort_conductor_read(&id);
                }
            }
            _ => {}
        }
        Request::None
    }

    /// Drops the read of the conductor under way for `task_id`: it reads a
    /// chat no longer shown. The next sync reads the one shown.
    fn abort_conductor_read(&mut self, task_id: &str) {
        let job = JobKey::Detail(task_id.to_string(), DetailJob::Conductor);
        self.background.abort_where(|key| *key == job);
    }

    /// `w`: the next page of the chat is read by the next sync.
    fn load_more(&mut self, id: &str) {
        if !self.detail.view_mut(id).conductor.request_more() {
            self.notify(
                Severity::Warning,
                "this is the whole chat — there are no more entries",
            );
        }
    }

    /// `u`: the window that asks before the selected decision is undone.
    fn ask_undo(&mut self, id: &str) {
        let Some(task) = self.selected_conductor_task(id, "undo of the decision") else {
            return;
        };
        let Some(item) = self
            .detail
            .view(id)
            .and_then(|view| view.conductor().selected_undoable().cloned())
        else {
            self.notify(
                Severity::Warning,
                "undo of the decision: select (j / k) a conductor decision that can be undone",
            );
            return;
        };
        let Some(decision_id) = item.undoable_decision().map(str::to_string) else {
            return;
        };
        if !self.mutation_allowed() {
            return;
        }
        let request = self.action_request(
            &task,
            task.generation,
            "undo of the decision",
            "undo of the decision sent to the runner".to_string(),
            ActionSend::Operator(OperatorCommand::UndoDecision { decision_id }),
        );
        self.overlay = Some(Overlay::Confirm(Confirmation::new(
            id,
            "Undo the conductor decision !",
            undo_lines(&item),
            Confirmed::Act(Box::new(request)),
        )));
    }

    /// The control plane answered a command of the conductor's. One it took:
    /// a message leaves the text box, and whatever it was, the tab is read
    /// again. One it rejected is refused ([`Self::conductor_command_refused`]).
    pub(in crate::tui::task_app) fn conductor_command_sent(
        &mut self,
        task_id: &str,
        sent: &ConductorSent,
        status: OperatorCommandStatus,
    ) {
        if status == OperatorCommandStatus::Rejected {
            self.conductor_command_refused(task_id, sent);
            return;
        }
        if let ConductorSent::Chat { starts } = sent {
            let conductor = &mut self.detail.view_mut(task_id).conductor;
            if let Some(thread_id) = starts {
                conductor.start_taken(thread_id);
            }
            conductor.clear_draft();
            self.sync_draft(task_id);
        }
        self.detail.view_mut(task_id).conductor.invalidate();
    }

    /// The control plane did not take a command of the conductor's. A
    /// message stays in the text box; a message that starts a thread takes
    /// the tab back to "new chat", as that thread is not there.
    pub(in crate::tui::task_app) fn conductor_command_refused(
        &mut self,
        task_id: &str,
        sent: &ConductorSent,
    ) {
        if let ConductorSent::Chat {
            starts: Some(thread_id),
        } = sent
        {
            if self
                .detail
                .view_mut(task_id)
                .conductor
                .start_refused(thread_id)
            {
                self.abort_conductor_read(task_id);
            }
        }
    }

    /// The runner settled a command of the conductor's: what the tab shows
    /// is due for a new read. When it rejected the message that starts the
    /// thread this tab started, the tab goes back to "new chat" with that
    /// message in the text box, unless the box holds other text.
    pub(in crate::tui::task_app) fn conductor_command_settled(
        &mut self,
        task_id: &str,
        command: &OperatorCommand,
        status: OperatorCommandStatus,
    ) {
        let Some(view) = self.detail.views.get_mut(task_id) else {
            return;
        };
        view.conductor.invalidate();
        let OperatorCommand::ConductorChat {
            text,
            thread_id: Some(thread_id),
            new_thread: true,
        } = command
        else {
            return;
        };
        if status != OperatorCommandStatus::Rejected || !view.conductor.start_refused(thread_id) {
            return;
        }
        if view.conductor.draft().is_empty() {
            view.conductor.set_draft(text);
        }
        self.sync_draft(task_id);
        self.abort_conductor_read(task_id);
    }
}
