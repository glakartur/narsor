//! The details of the selected task: a header (the title when the frame's edge
//! cuts it, the status line, the task's usage when a harness reported any, an
//! optional notice, and a grey rule over a row for each workspace), a rule, the
//! tabs, a second rule, and what the active tab shows. The two rules, in the colour
//! of the frame, join the frame's sides and make the tabs a distinct strip.
//!
//! ```text
//! ● running · step 3 · implement · code-review v3 · 14m
//! total $68.30 · ✨ $34.15 ↑304 ↓72k (👥 2 $12 ↑100 ↓20k) · ⚡ $34.15 ↑304 ↓72k
//!  ── workspaces ──────────────────────────────────────────────────
//! [code] orders-api  · ⎇ feat/nar-12-orders → main · +120 −34 · #42 ↗
//! [docs] orders-docs · ⎇ main
//! ├──────────────────────────────────────────────────────────────────┤
//! │  Conversation   Progress   Events   Conductor   State   Info      │
//! ├──━━━━━━━─────────────────────────────────────────────────────────┤
//!   ● ✨ review #1 · ✓ ✨ plan #1
//! ──━━━━━━━━━━━──────────────────────────────────────────────────────
//!   … the conversation of the selected step …
//!   ⠋ agent works · tracking
//! ```
//!
//! # What it remembers
//!
//! [`TaskDetail`] is the state of one task's details — a tab's cursor, the
//! step the timeline follows, the transcript position, what was last read —
//! kept in [`super::DetailState`] under the task's id. Moving to another task
//! and back, or a refresh, finds it as it was left; that is requirement R18.
//!
//! # Reading
//!
//! [`TaskApp::sync_detail`] reads what the selected task's visible tab needs
//! and has not got: the timeline always (the header's `step n` and the
//! following need it), the attempts of the conversation for *Progress* and
//! *Conversation*, the events for *Events*. A task whose row moved to a newer
//! revision, or a list that was read again, makes the data due; nothing is
//! read twice for the same revision. Every answer goes through
//! [`TaskApp::on_detail_read`], so a test can hand over any answer — a relay
//! error included — without a server. A failed read stays in its tab; only an
//! unreachable server counts against the connection. A finished task without
//! a runner defers these reads until Enter; once opened, its reads continue in
//! the background if the operator switches to another task.
//!
//! The conductor's tab is read with the same answer as the answer panel's
//! ([`DetailRead::Conductor`]); see [`super::tabs::conductor`].
//!
//! # The answer panel (U10)
//!
//! [`areas`] takes the height of the panel and returns where it goes; the tab
//! content gives up that many rows at the bottom. [`render`] asks
//! [`super::panel::WaitingPanel::preferred_height`] for it and draws the
//! panel there; the conductor's state, which a failed step and a proposal are
//! made of, is read with the other tabs' data ([`DetailRead::Conductor`]).

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::time::Instant;

use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::api::ClientError;
pub use crate::cli::task_text::short_age;
use crate::controller_protocol::{
    ConductorReadResponse, ExecutionEventsQuery, ExecutionEventsResponse, ExecutionStateResponse,
    TaskSummary, TimelineResponse,
};
use crate::task_usage_text::{self, TaskUsage};
use narsor_protocol::api::{ConversationState, Position};
use narsor_protocol::controller::{
    ExecutionCursor, QueueReason, TaskState, STORAGE_DELETED_AT_ARCHIVE,
};

use super::super::keymap::{key_of, Action, Context};
use super::super::scroll::one_line;
use super::super::style::{PanelEdge, Role, Styles};
use super::actions::{self, ActionPanel};
use super::background::{DetailJob, JobKey, Outcome};
use super::list::{describe_loss, state_icon, title_of, StateIcon};
use super::mouse::Panel;
use super::notify::Severity;
use super::panel::WaitingPanel;
use super::problems::{self, Problem};
use super::tabs::activity::Glyphs;
use super::tabs::conductor::{self, Conductor};
use super::tabs::conversation::{
    self, transcript_action, AttemptRead, Attempts, Conversation, ReadFailure,
};
use super::tabs::events::{self, Events};
use super::tabs::info::{self, DriftOutcome, Info};
use super::tabs::progress::{self, AxisRows, Progress, Spot, StepView};
use super::tabs::state::{self as state_tab, State};
use super::workspace_rows::{self, Part, Piece};
use super::{failure_reason, DetailTab, DetailView, StepFocus, TaskApp};

/// How many lines one notch of the wheel moves a text window: a few, so the
/// eye keeps its place.
pub const WHEEL_LINES: usize = 3;

/// Everything the details of one task remember.
#[derive(Debug, Clone)]
pub struct TaskDetail {
    pub(super) progress: Progress,
    pub(super) attempts: Attempts,
    pub(super) conversation: Conversation,
    pub(super) events: Events,
    info: Info,
    pub(super) state: State,
    pub(super) conductor: Conductor,
    /// The answer panel at the bottom (U10).
    pub(super) waiting: WaitingPanel,
    /// Whether the operator explicitly opened this task's details.
    pub(super) details_opened: bool,
}

/// Finished tasks whose runner is gone need an explicit open before their
/// execution details are fetched.
pub(super) fn requires_explicit_open(task: &TaskSummary) -> bool {
    task.state == TaskState::Finished && task.runner.is_none()
}

impl TaskDetail {
    /// Details of `task_id` with nothing read.
    pub fn new(task_id: &str) -> Self {
        Self {
            progress: Progress::default(),
            attempts: Attempts::default(),
            conversation: Conversation::new(task_id),
            events: Events::default(),
            info: Info::default(),
            state: State::new(),
            conductor: Conductor::new(task_id),
            waiting: WaitingPanel::default(),
            details_opened: false,
        }
    }

    /// The answer panel.
    pub fn waiting(&self) -> &WaitingPanel {
        &self.waiting
    }

    /// *Progress*.
    pub fn progress(&self) -> &Progress {
        &self.progress
    }

    /// *Conversation*.
    pub fn conversation(&self) -> &Conversation {
        &self.conversation
    }

    /// The attempts read so far.
    pub fn attempts(&self) -> &Attempts {
        &self.attempts
    }

    /// *Events*.
    pub fn events(&self) -> &Events {
        &self.events
    }

    /// *Info*.
    pub fn info(&self) -> &Info {
        &self.info
    }

    pub(super) fn info_mut(&mut self) -> &mut Info {
        &mut self.info
    }

    /// *State*.
    pub fn state(&self) -> &State {
        &self.state
    }

    /// *Conductor*.
    pub fn conductor(&self) -> &Conductor {
        &self.conductor
    }

    /// What the operator wrote and has not sent: in the answer panel and in
    /// the text box of *Conductor*.
    pub fn draft_text(&self) -> String {
        let chat = self.conductor.draft();
        let panel = self.waiting.draft_text();
        match (panel.is_empty(), chat.is_empty()) {
            (_, true) => panel,
            (true, false) => chat.to_string(),
            (false, false) => format!("{panel}\n{chat}"),
        }
    }

    /// Turns on the follow of *Progress* (the running step) and of *Conversation*
    /// (the newest step at its newest entry). A follow already on stays on.
    pub(super) fn follow_running(&mut self) {
        self.progress.follow_running();
        let rebuild = self.conversation.follow_on();
        // An unbuilt conversation is built later, and its first build follows.
        if rebuild && self.conversation.is_built() {
            rebuild_conversation(self);
        }
    }

    /// Makes everything due for a new read, keeping what is shown.
    pub fn invalidate(&mut self) {
        self.invalidate_task_reads();
        self.invalidate_conductor_reads();
    }

    /// Makes what the task's own revision tells apart (the timeline, the
    /// attempts' conversations, the events) due for a new read.
    pub fn invalidate_task_reads(&mut self) {
        self.progress.invalidate();
        self.attempts.invalidate();
        self.events.invalidate();
    }

    /// Makes the conductor's state due for a new read: its chat grows without
    /// the task's revision moving.
    pub fn invalidate_conductor_reads(&mut self) {
        self.conductor.invalidate();
        self.waiting.invalidate();
    }

    /// What a key does in `tab`; on *Progress* `step` says whether the keys
    /// pick the step or read its conversation. Cursors, scroll positions and
    /// modes live here and survive anything but the task being gone.
    pub fn on_action(&mut self, tab: DetailTab, step: StepFocus, action: Action) {
        match tab {
            DetailTab::Progress => self.on_progress_action(step, action),
            DetailTab::Conversation => self.on_conversation_action(action),
            DetailTab::Events => self.events.on_action(action),
            DetailTab::Info => self.info.on_action(action),
            DetailTab::Conductor => self.conductor.on_action(action),
            DetailTab::State => self.state.on_action(action),
        }
    }

    /// A notch of the wheel over the content of `tab`, at `column`, `row`:
    /// `by` is 1 down, -1 up. The text under the pointer moves
    /// [`WHEEL_LINES`] lines, as far as its line keys take it; the
    /// conversations move by lines rather than by entries, as their page
    /// keys do, so a long entry does not jump past. On *Progress* a notch
    /// over the axis moves the selection one step, as `↓` and `↑` move it,
    /// and a notch over the step's conversation scrolls it without entering
    /// it.
    pub fn on_wheel(&mut self, tab: DetailTab, by: isize, column: u16, row: u16) {
        let lines = by.saturating_mul(WHEEL_LINES as isize);
        let line_key = if by > 0 { Action::Down } else { Action::Up };
        match tab {
            DetailTab::Conversation => self.conversation.scroll_by(lines),
            DetailTab::Conductor => self.conductor.scroll_by(lines),
            DetailTab::Events if self.events.detail_at(column, row) => {
                self.events.scroll_detail(lines)
            }
            DetailTab::Events | DetailTab::State | DetailTab::Info => {
                for _ in 0..WHEEL_LINES {
                    self.on_action(tab, StepFocus::Axis, line_key);
                }
            }
            DetailTab::Progress => match self.progress.spot_at(column, row) {
                Some(Spot::Axis(_)) => self.progress.step(by),
                Some(Spot::Step) => self.progress.scroll_step(lines),
                None => {}
            },
        }
    }

    /// A click on the content of `tab` at `column`, `row`: in a conversation
    /// the entry drawn there gets the cursor, as the line keys give it. A
    /// click on *Progress* moves the level of the focus, so the application
    /// takes it.
    pub fn on_click(&mut self, tab: DetailTab, column: u16, row: u16) {
        match tab {
            DetailTab::Conversation => {
                self.conversation.click(column, row);
            }
            DetailTab::Conductor => self.conductor.click(column, row),
            DetailTab::Progress | DetailTab::Events | DetailTab::State | DetailTab::Info => {}
        }
    }

    /// In *Conversation* `←` / `→` pick the step, `f` follows the newest one and
    /// the other keys read it.
    fn on_conversation_action(&mut self, action: Action) {
        let rebuild = match action {
            Action::NewerStep => self.conversation.select_newer(),
            Action::OlderStep => self.conversation.select_older(),
            Action::Follow => self.conversation.toggle_follow(),
            _ => {
                self.conversation.read(action);
                false
            }
        };
        if rebuild {
            rebuild_conversation(self);
        }
    }

    /// On the timeline `↑` / `↓` / `Home` / `End` pick the step and `f` follows;
    /// in the step's conversation the reading keys read it. Entering and
    /// leaving are the application's: they move the focus.
    fn on_progress_action(&mut self, step: StepFocus, action: Action) {
        match step {
            StepFocus::Axis => self.on_axis_action(action),
            StepFocus::Conversation => self.on_step_conversation_action(action),
        }
    }

    /// A key on the timeline: it picks the step, or switches the following.
    fn on_axis_action(&mut self, action: Action) {
        match action {
            Action::Down => self.progress.step(1),
            Action::Up => self.progress.step(-1),
            Action::Top => self.progress.first(),
            Action::Bottom => self.progress.last(),
            Action::Follow => self.progress.toggle_follow(),
            _ => {}
        }
    }

    /// A key in the selected step's conversation: it reads the transcript.
    /// `f` is the timeline's, and entering and leaving the application's, so
    /// they do not reach it.
    fn on_step_conversation_action(&mut self, action: Action) {
        if matches!(
            action,
            Action::Follow | Action::EnterStep | Action::LeaveStep
        ) {
            return;
        }
        self.ensure_step_built();
        if let Some(view) = self.progress.step_view_mut() {
            transcript_action(view.transcript_mut(), action);
        }
    }

    /// Puts the selected step's conversation together when the selection
    /// came to it, or a read changed it, since it was last put together.
    pub(super) fn ensure_step_built(&mut self) {
        if self.progress.step_unbuilt() {
            rebuild_step(self);
        }
    }

    /// The selected step's conversation when it has something to show (R2):
    /// an attempt of the entry was read, with a record and at least one
    /// entry. A banner of a failed read over entries read before does not
    /// take it away.
    pub fn step_conversation(&self) -> Option<&StepView> {
        self.progress
            .step_view()
            .filter(|view| view.has_conversation())
    }

    /// `Enter` / `→` on the timeline: whether the selected step's
    /// conversation can take the focus. When it can, the timeline holds the
    /// step until [`Self::leave_step`].
    pub(super) fn enter_step(&mut self) -> bool {
        self.ensure_step_built();
        if self.step_conversation().is_none() {
            return false;
        }
        self.progress.pause();
        true
    }

    /// Back on the timeline: it lets the step go, and with the follow on
    /// picks the running one up.
    pub(super) fn leave_step(&mut self) {
        self.progress.resume();
    }

    /// After a read, while the operator is in the step's conversation:
    /// `None` when it can stay; otherwise the timeline lets the step go and
    /// the answer says why the focus has to fall back on it.
    fn recheck_step(&mut self) -> Option<StepDrop> {
        if !self.progress.is_paused() {
            return Some(StepDrop::Gone);
        }
        if self.step_conversation().is_some() {
            return None;
        }
        self.leave_step();
        Some(StepDrop::Unavailable)
    }
}

/// The level of the focus on *Progress* of a set of details — the tasks' or
/// the history's — and the moves between the levels, which keep every
/// timeline's hold on its step in line with it.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct StepLevel {
    level: StepFocus,
}

impl StepLevel {
    /// The level the keys are on.
    pub(super) fn get(self) -> StepFocus {
        self.level
    }

    /// `Enter` / `→` on the timeline of `selected`: into its step's
    /// conversation when it has one to show; otherwise nothing happens (AE2).
    pub(super) fn enter(&mut self, selected: &mut TaskDetail) {
        if selected.enter_step() {
            self.level = StepFocus::Conversation;
        }
    }

    /// Back on the timeline. Every timeline of `details` lets its step go, so
    /// none stays held by details the operator has left.
    pub(super) fn back_to_axis(&mut self, details: &mut BTreeMap<String, TaskDetail>) {
        self.level = StepFocus::Axis;
        for detail in details.values_mut() {
            detail.leave_step();
        }
    }

    /// The step whose conversation has the focus, when it is the details
    /// `key`'s and those are the `selected` ones.
    pub(super) fn held(
        self,
        details: &BTreeMap<String, TaskDetail>,
        selected: Option<&str>,
        key: &str,
    ) -> Option<String> {
        if self.level != StepFocus::Conversation || selected != Some(key) {
            return None;
        }
        let label = details.get(key)?.progress.selected_label()?;
        Some(label.to_string())
    }

    /// After a read of the details `key`, whose step `label` the operator
    /// reads: back on the timeline when its conversation cannot stay. The
    /// answer is the word for the bar when the step left the run.
    pub(super) fn recheck(
        &mut self,
        details: &mut BTreeMap<String, TaskDetail>,
        key: &str,
        label: &str,
    ) -> Option<String> {
        let drop = details.get_mut(key)?.recheck_step()?;
        self.back_to_axis(details);
        (drop == StepDrop::Gone).then(|| step_gone_notice(label))
    }
}

/// Why the focus fell from a step's conversation back on the timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepDrop {
    /// The conversation has nothing to show any more (no record): quietly.
    Unavailable,
    /// The step is no longer in the run: the operator is told.
    Gone,
}

/// What the bar says when the step whose conversation was read left the run.
fn step_gone_notice(label: &str) -> String {
    format!(
        "{}: the step is gone from the run — focus returned to the timeline",
        one_line(label)
    )
}

/// An answer to one of the reads the details make.
#[derive(Debug)]
pub enum DetailRead {
    /// The timeline.
    Timeline(Result<TimelineResponse, ClientError>),
    /// One page of events after `after`.
    Events {
        /// The sequence the page continued after.
        after: u64,
        /// The answer.
        result: Result<ExecutionEventsResponse, ClientError>,
    },
    /// The conversation of an attempt, from entry `from`.
    Attempt {
        /// The attempt.
        attempt_id: String,
        /// The entry the read started from.
        from: u64,
        /// The answer.
        result: Result<AttemptRead, ClientError>,
    },
    /// The conductor's state: a failed step's diagnosis, the proposals.
    Conductor(Result<ConductorReadResponse, ClientError>),
}

/// Where the details of a task can be read from at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    /// The task has (or had) an execution to read.
    Started,
    /// No execution yet: queued, or provisioning without a runner.
    NotStarted,
    /// Archived: the storage went away with the archiving.
    Archived,
}

/// Whether there is an execution to read for `task`.
pub fn readiness(task: &TaskSummary) -> Readiness {
    if task.state == TaskState::Archived {
        Readiness::Archived
    } else if task.runner.is_none() && task.state == TaskState::Queued {
        Readiness::NotStarted
    } else {
        Readiness::Started
    }
}

/// What *Progress*, *Conversation*, *Events* and *Conductor* say when there is
/// nothing to show, or `None` when there is. *Progress* of a history entry
/// asks [`closed_run_message`] instead: the archive kept its run.
pub fn unstarted_message(task: &TaskSummary) -> Option<String> {
    match readiness(task) {
        Readiness::Started => None,
        Readiness::Archived => Some(STORAGE_DELETED_AT_ARCHIVE.to_string()),
        Readiness::NotStarted => Some("not started yet, queued".to_string()),
    }
}

/// What *Progress* of an archived task says instead of its steps: only an
/// answer without any timeline means the run is gone. While the read is under
/// way or failed, the tab itself says so.
pub fn closed_run_message(progress: &Progress) -> Option<String> {
    progress
        .timeline()
        .is_some_and(|response| response.timeline.is_none())
        .then(|| STORAGE_DELETED_AT_ARCHIVE.to_string())
}

/// Whether the terminal named by the environment draws OSC 8 hyperlinks.
/// `var` reads one variable; passing it in keeps the environment out of this
/// module, so a test says what the terminal is.
pub fn hyperlinks_supported(var: impl Fn(&str) -> Option<String>) -> bool {
    let has = |name: &str| var(name).is_some_and(|value| !value.is_empty());
    if var("TERM").is_some_and(|term| term == "dumb" || term.starts_with("linux")) {
        return false;
    }
    if has("WT_SESSION") || has("KITTY_WINDOW_ID") || has("WEZTERM_EXECUTABLE") {
        return true;
    }
    if var("TERM_PROGRAM").is_some_and(|program| {
        matches!(
            program.as_str(),
            "iTerm.app" | "WezTerm" | "vscode" | "ghostty" | "Hyper"
        )
    }) {
        return true;
    }
    if var("VTE_VERSION")
        .and_then(|version| version.parse::<u32>().ok())
        .is_some_and(|version| version >= 5000)
    {
        return true;
    }
    var("TERM").is_some_and(|term| {
        term.contains("kitty") || term.contains("foot") || term.contains("ghostty")
    })
}

/// Where the parts of the details go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Areas {
    /// The header lines, their separator, and the optional notice
    /// ([`notice`]).
    pub header: Rect,
    /// The tab titles and active-tab marker.
    pub tabs: Rect,
    /// What the tab shows.
    pub content: Rect,
    /// The answer panel at the bottom, when there is one.
    pub panel: Option<Rect>,
}

/// How much of the task id the frame's edge and the task list show: the
/// number the operator reads out loud. The edge never cuts it further; a
/// shorter id is shown whole.
pub const TASK_ID_CHARS: usize = 11;

/// The first [`TASK_ID_CHARS`] characters of `task_id`.
pub fn short_task_id(task_id: &str) -> String {
    task_id.chars().take(TASK_ID_CHARS).collect()
}
const SEPARATOR_ROW: u16 = 1;

/// Splits the details `area`: a header `header_lines` high — the lines of
/// [`header`] (the notice included) and the rule —
/// the content and — when `panel_height` is not zero — a panel at
/// the bottom. The content never goes below one row.
pub fn areas(area: Rect, header_lines: u16, panel_height: u16) -> Areas {
    let header = Rect::new(area.x, area.y, area.width, header_lines.min(area.height));
    let tabs = Rect::new(
        area.x,
        area.y + header.height,
        area.width,
        2.min(area.height - header.height),
    );
    let used = header.height + tabs.height;
    let remaining = area.height - used;
    let panel_height = panel_height.min(remaining.saturating_sub(2));
    let gap = u16::from(panel_height > 0);
    let content = Rect::new(
        area.x,
        area.y + used,
        area.width,
        remaining - panel_height - gap,
    );
    let panel = (panel_height > 0).then(|| {
        Rect::new(
            area.x,
            content.y + content.height + gap,
            area.width,
            panel_height,
        )
    });
    Areas {
        header,
        tabs,
        content,
        panel,
    }
}

// ---------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------

/// How long the loop waits for a read the runner has to answer (the
/// conversation, the events, the conductor) before it gives the tab a note
/// instead: the runner answers on its next poll, and a silent one would
/// otherwise freeze keys and redraw for as long as the server's relay waits.
pub const RELAYED_READ_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);

/// The failure a read gets when the runner did not answer in time: a note
/// in the tab, like the relay's own `503`, and no mark against the
/// connection.
pub fn runner_not_answering() -> ClientError {
    ClientError::Degraded {
        code: "runner_timeout".to_string(),
        message: "the runner does not answer — will try again at the next change".to_string(),
        retry_after: None,
    }
}

/// `read`, but no longer than `limit`: past it, [`runner_not_answering`].
pub async fn bounded_read<T>(
    limit: std::time::Duration,
    read: impl std::future::Future<Output = Result<T, ClientError>>,
) -> Result<T, ClientError> {
    tokio::time::timeout(limit, read)
        .await
        .unwrap_or_else(|_| Err(runner_not_answering()))
}

impl TaskApp {
    /// Takes an answer of a read of `task_id`'s details in. `revision` is the
    /// revision of the row the read was made for. A failure stays in its tab;
    /// one that says the server is unreachable also counts against the
    /// connection, a `503` with a reason (the relay missing its deadline) does
    /// not.
    pub fn on_detail_read(&mut self, task_id: &str, revision: u64, read: DetailRead) {
        let held = self
            .step_focus
            .held(&self.detail.views, self.list.selected_id(), task_id);
        let changed = matches!(
            read,
            DetailRead::Timeline(_) | DetailRead::Events { .. } | DetailRead::Attempt { .. }
        );
        match read {
            DetailRead::Timeline(result) => {
                let result = self.settle(DetailTab::Progress.title(), task_id, result);
                self.detail
                    .view_mut(task_id)
                    .progress
                    .apply(revision, result);
                self.reread_waiting(task_id);
            }
            DetailRead::Events { after, result } => {
                let result = self.settle(DetailTab::Events.title(), task_id, result);
                self.detail
                    .view_mut(task_id)
                    .events
                    .apply(revision, after, result);
            }
            DetailRead::Attempt {
                attempt_id,
                from,
                result,
            } => {
                let place = format!("{}, attempt {attempt_id}", DetailTab::Conversation.title());
                let result = self.settle_with(&place, task_id, result, ReadFailure::of);
                self.detail
                    .view_mut(task_id)
                    .attempts
                    .apply(&attempt_id, revision, from, result);
            }
            DetailRead::Conductor(result) => self.apply_conductor_read(task_id, revision, result),
        }
        if changed {
            if self.detail.tab() == DetailTab::Progress && self.list.selected_id() == Some(task_id)
            {
                rebuild_step(self.detail.view_mut(task_id));
            } else {
                self.detail.view_mut(task_id).progress.invalidate_step();
            }
        }
        if let Some(label) = held {
            let notice = self
                .step_focus
                .recheck(&mut self.detail.views, task_id, &label);
            if let Some(notice) = notice {
                self.notify(Severity::Warning, notice);
            }
        }
    }

    /// A failed read as the words of its tab. Only a server that cannot be
    /// reached counts against the connection: a `503` with a reason is the
    /// relay missing its deadline (the connection is fine), and a refusal is
    /// an answer. The words go to the problem log under `place` (the tab)
    /// and `task_id`, the task the read was for.
    pub(super) fn settle<T>(
        &mut self,
        place: &str,
        task_id: &str,
        result: Result<T, ClientError>,
    ) -> Result<T, String> {
        self.settle_with(place, task_id, result, |_, reason| reason)
    }

    /// [`Self::settle`], with the failure made by `failure` from the error
    /// and its words.
    pub(super) fn settle_with<T, E>(
        &mut self,
        place: &str,
        task_id: &str,
        result: Result<T, ClientError>,
        failure: impl FnOnce(&ClientError, String) -> E,
    ) -> Result<T, E> {
        result.map_err(|error| {
            if matches!(error, ClientError::Unavailable(_) | ClientError::Server(_)) {
                self.note_transport(&error);
            }
            let reason = failure_reason(&error);
            let now = Instant::now();
            self.problems().record(
                Problem::shown(problems::task_label(place, task_id), "error", &reason, now),
                now,
            );
            failure(&error, reason)
        })
    }

    /// Starts the reads the selected task's visible tab needs and has not
    /// got, and waits for them — all of them, the ones the answers make due
    /// too. The loop does not wait: it calls [`Self::start_detail_reads`]
    /// and applies the answers as they come.
    pub async fn sync_detail(&mut self) {
        for _ in 0..SYNC_ROUNDS {
            self.start_detail_reads();
            if !self.has_running() {
                return;
            }
            self.drain_jobs().await;
        }
    }

    /// Starts the reads the selected task's visible tab needs and has not
    /// got. Cheap when nothing is due: no request is made, and a read that
    /// runs is not started again. Call it after a key, an event, a refresh and
    /// an answer: what an answer makes due starts then.
    pub fn start_detail_reads(&mut self) {
        // The history reads only the run the archive kept, into its own
        // entries: an archived task's storage is gone.
        if matches!(self.view, super::View::History(_)) {
            self.start_history_read();
            return;
        }
        let Some(task) = self.list.selected() else {
            return;
        };
        let id = task.task_id.to_string();
        let (generation, revision) = (task.generation, task.revision);
        let unopened = requires_explicit_open(task)
            && !self
                .detail
                .views
                .get(&id)
                .is_some_and(|view| view.details_opened);
        let started = readiness(task) == Readiness::Started;
        let tab = self.detail.tab();
        // Before the runner's reads: the comparison with the catalogue is
        // the control plane's, and matters most for a task that is stopped.
        if tab == DetailTab::Info {
            self.start_drift_read(&id, generation);
        }
        if unopened || !started {
            return;
        }
        if tab == DetailTab::State {
            self.start_state_read(&id);
        }

        // The timeline first: the other reads are made of what it says.
        if self.detail.view_mut(&id).progress.needs_read(revision) {
            self.start_timeline_read(&id, revision);
            return;
        }
        self.start_conductor_read(&id, revision);
        match tab {
            DetailTab::Progress => {
                self.start_events_read(&id, revision);
                let attempts = self.detail.view_mut(&id).progress.selected_attempts();
                for attempt in &attempts {
                    self.start_attempt_read(&id, revision, attempt);
                }
                if !self.background.task_running(&id) {
                    let view = self.detail.view_mut(&id);
                    if view.progress.step_unbuilt() {
                        rebuild_step(view);
                    }
                }
            }
            DetailTab::Conversation => {
                self.start_events_read(&id, revision);
                let attempts: Vec<String> = self
                    .detail
                    .view_mut(&id)
                    .progress
                    .positions()
                    .iter()
                    .flat_map(recorded_attempts)
                    .collect();
                for attempt in &attempts {
                    self.start_attempt_read(&id, revision, attempt);
                }
                if !self.background.task_running(&id) {
                    let view = self.detail.view_mut(&id);
                    if !view.conversation.is_built() {
                        rebuild_conversation(view);
                    }
                }
            }
            DetailTab::Events => self.start_events_read(&id, revision),
            DetailTab::Conductor | DetailTab::State | DetailTab::Info => {}
        }
    }

    /// Whether a read of the selected task's details runs: what a tab shows
    /// the loading marker for while it has nothing yet.
    pub fn detail_loading(&self) -> bool {
        match &self.view {
            super::View::History(_) => false,
            _ => self
                .list
                .selected_id()
                .is_some_and(|id| self.background.task_running(id)),
        }
    }

    /// Whether the activity row of the tab shown moves: on *Conversation* and
    /// *Progress* the selected step runs, on *Conductor* an invocation of the conductor runs.
    pub fn activity_moves(&self) -> bool {
        if !matches!(self.view, super::View::Tasks) {
            return false;
        }
        let Some(view) = self.list.selected_id().and_then(|id| self.detail.view(id)) else {
            return false;
        };
        match self.detail.tab {
            DetailTab::Conversation => view.conversation.agent_works(),
            DetailTab::Progress => view.progress.agent_works(),
            DetailTab::Conductor => view.conductor.works(),
            _ => false,
        }
    }

    /// Starts the comparison of the task's environment with the catalogue
    /// when it is due (*Info*).
    fn start_drift_read(&mut self, id: &str, generation: u64) {
        if self
            .detail
            .view(id)
            .is_some_and(|view| !view.info.needs_drift_read(generation))
        {
            return;
        }
        let client = self.client.clone();
        let task_id = id.to_string();
        self.background.start(
            JobKey::Detail(task_id.clone(), DetailJob::Drift),
            async move {
                let result = client.control_task_with_drift(&task_id).await;
                Outcome::new(move |app: &mut TaskApp| {
                    app.on_drift_read(&task_id, generation, result);
                })
            },
        );
    }

    /// Takes the answer of a comparison of `task_id`'s environment with the
    /// catalogue in, asked for the task at `generation`. A failure shows that
    /// the comparison is unknown; only an unreachable server counts against
    /// the connection.
    pub fn on_drift_read(
        &mut self,
        task_id: &str,
        generation: u64,
        result: Result<TaskSummary, ClientError>,
    ) {
        if !self
            .list
            .tasks()
            .iter()
            .any(|task| task.task_id.as_str() == task_id)
        {
            return;
        }
        // Filed under the generation asked for, so a response that is ahead
        // of the list still settles the read the list is waiting on.
        let outcome = match self.settle(DetailTab::Info.title(), task_id, result) {
            Ok(task) => DriftOutcome::Known(task.environment_drift),
            Err(_) => DriftOutcome::Unknown,
        };
        self.detail
            .view_mut(task_id)
            .info
            .apply_drift(generation, outcome);
    }

    fn start_state_read(&mut self, id: &str) {
        if !self.detail.view_mut(id).state.needs_read(Instant::now()) {
            return;
        }
        let client = self.client.clone();
        let task_id = id.to_string();
        let started = self.background.start(
            JobKey::Detail(task_id.clone(), DetailJob::State),
            async move {
                let result =
                    bounded_read(RELAYED_READ_LIMIT, client.control_execution_state(&task_id))
                        .await;
                Outcome::new(move |app: &mut TaskApp| app.on_state_read(&task_id, result))
            },
        );
        if started {
            self.detail.view_mut(id).state.begin_read();
        }
    }

    pub fn on_state_read(
        &mut self,
        task_id: &str,
        result: Result<ExecutionStateResponse, ClientError>,
    ) {
        if !self
            .list
            .tasks()
            .iter()
            .any(|task| task.task_id.as_str() == task_id)
        {
            return;
        }
        let result = self.settle(DetailTab::State.title(), task_id, result);
        self.detail
            .view_mut(task_id)
            .state
            .apply(Instant::now(), result);
    }

    pub(super) fn reread_state(&mut self) {
        let Some(id) = self.list.selected_id().map(str::to_string) else {
            return;
        };
        if self.detail.tab != DetailTab::State {
            let key = key_of(Context::Details, Action::RereadState).unwrap_or_default();
            self.notify(
                Severity::Warning,
                format!("{key}: this works on the State tab"),
            );
            return;
        }
        self.detail.view_mut(&id).state.request_read();
    }

    fn start_timeline_read(&mut self, id: &str, revision: u64) {
        let client = self.client.clone();
        let task_id = id.to_string();
        self.background.start(
            JobKey::Detail(task_id.clone(), DetailJob::Timeline),
            async move {
                let result = client.control_timeline(&task_id).await;
                Outcome::new(move |app: &mut TaskApp| {
                    app.on_detail_reads(&task_id, revision, vec![DetailRead::Timeline(result)]);
                })
            },
        );
    }

    /// Starts the read of one attempt's conversation when it is due.
    fn start_attempt_read(&mut self, id: &str, revision: u64, attempt_id: &str) {
        let view = self.detail.view_mut(id);
        if !view.attempts.needs_read(attempt_id, revision) {
            return;
        }
        let from = view.attempts.from(attempt_id);
        let client = self.client.clone();
        let (task_id, attempt_id) = (id.to_string(), attempt_id.to_string());
        self.background.start(
            JobKey::Detail(task_id.clone(), DetailJob::Attempt(attempt_id.clone())),
            async move {
                let result = conversation::read_attempt(&client, &task_id, &attempt_id, from).await;
                Outcome::new(move |app: &mut TaskApp| {
                    let read = DetailRead::Attempt {
                        attempt_id,
                        from,
                        result,
                    };
                    app.on_detail_reads(&task_id, revision, vec![read]);
                })
            },
        );
    }

    /// Starts the read of the events when it is due: the pages up to
    /// [`events::MAX_PAGES`] of them, one answer after the other.
    fn start_events_read(&mut self, id: &str, revision: u64) {
        let first = {
            let view = self.detail.view_mut(id);
            if !view.events.needs_read(revision) {
                return;
            }
            view.events.after()
        };
        let client = self.client.clone();
        let task_id = id.to_string();
        self.background.start(
            JobKey::Detail(task_id.clone(), DetailJob::Events),
            async move {
                let mut reads = Vec::new();
                let mut after = first;
                for _ in 0..events::MAX_PAGES {
                    let query = ExecutionEventsQuery {
                        after,
                        limit: Some(events::PAGE_LIMIT),
                    };
                    let result = bounded_read(
                        RELAYED_READ_LIMIT,
                        client.control_execution_events(&task_id, &query),
                    )
                    .await;
                    let next = match &result {
                        Ok(ExecutionEventsResponse::Available {
                            events,
                            has_more: true,
                            ..
                        }) => events.last().map(|event| event.sequence),
                        _ => None,
                    };
                    reads.push(DetailRead::Events { after, result });
                    match next {
                        Some(next) => after = next,
                        None => break,
                    }
                }
                Outcome::new(move |app: &mut TaskApp| {
                    app.on_detail_reads(&task_id, revision, reads)
                })
            },
        );
    }

    /// Takes the answers of one job of `task_id`'s details in, in the order
    /// they were read. A task that left the list has no details to put them in.
    pub fn on_detail_reads(&mut self, task_id: &str, revision: u64, reads: Vec<DetailRead>) {
        if !self
            .list
            .tasks()
            .iter()
            .any(|task| task.task_id.as_str() == task_id)
        {
            return;
        }
        let rebuild = reads.iter().any(|read| {
            matches!(
                read,
                DetailRead::Timeline(_) | DetailRead::Events { .. } | DetailRead::Attempt { .. }
            )
        });
        for read in reads {
            self.on_detail_read(task_id, revision, read);
        }
        if rebuild
            && self.detail.tab() == DetailTab::Conversation
            && self.list.selected_id() == Some(task_id)
        {
            rebuild_conversation(self.detail.view_mut(task_id));
        }
    }
}

/// How many times [`TaskApp::sync_detail`] starts reads and waits for them: the
/// answers make more due (the timeline, then what it names), and a bound keeps
/// a read that never settles from holding it for ever.
const SYNC_ROUNDS: usize = 64;

/// Puts the conversation together again from what was read.
fn rebuild_conversation(view: &mut TaskDetail) {
    let positions = view.progress.positions().to_vec();
    view.conversation
        .rebuild_with_events(&positions, &view.attempts, view.events.events());
}

/// Puts the selected step's conversation together again from what was read.
pub(super) fn rebuild_step(view: &mut TaskDetail) {
    view.progress
        .rebuild_step(&view.attempts, view.events.events());
}

/// The attempts of a position whose conversation can be read.
pub(super) fn recorded_attempts(position: &narsor_protocol::api::Position) -> Vec<String> {
    match position.conversation {
        ConversationState::Recorded => position
            .attempt_ids()
            .into_iter()
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------

/// A link that may be made clickable: the line it is on, where it starts in
/// the line, how wide it is, and where it points.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkSpot {
    /// The line of the header's own lines (not counting the quiet row above
    /// them).
    row: u16,
    column: u16,
    width: u16,
    url: String,
}

/// The title of a panel showing `title`, cut to fit a frame `width` wide.
pub(super) fn panel_title(title: &str, width: u16) -> String {
    format!(
        " {} ",
        fit_cells(&one_line(title), usize::from(width).saturating_sub(4))
    )
}

/// The smallest a cut title or ticket gets: one character and `…`.
const MIN_TITLE_CELLS: usize = 2;
const MIN_TICKET_CELLS: usize = 3;

/// What stands on the top edge of the frame of `task`, cut to fit a frame
/// `width` cells wide: the ticket and the title on the left, the short task id
/// on the right. The id is never cut; the title is cut first, then the ticket,
/// then the title and the ticket leave one after the other. Without a ticket
/// and a title the left side is the task id.
/// `loading` is the marker of a task being loaded.
pub fn edge_layout(
    task: &TaskSummary,
    width: u16,
    pill_overhead: usize,
    focused: bool,
    loading: Option<&str>,
) -> PanelEdge {
    let plain = |text: &Option<String>| {
        text.as_deref()
            .map(one_line)
            .filter(|text| !text.trim().is_empty())
    };
    let (ticket, title) = (plain(&task.ticket), plain(&task.title));
    let id = short_task_id(task.task_id.as_ref());
    // The corners, the id's pill and one cell of line between the two sides.
    let tail = loading.map_or(0, |glyph| 1 + cells(glyph));
    let marker = usize::from(focused);
    let room =
        usize::from(width).saturating_sub(2 + cells(&id) + pill_overhead + 1 + marker + tail);
    let mut edge = PanelEdge {
        right: Some(id),
        tail: loading.map(str::to_string),
        ..PanelEdge::default()
    };

    if ticket.is_none() && title.is_none() {
        let text = title_of(task);
        let text = fit_cells(&one_line(&text), room.saturating_sub(2));
        edge.plain = Some(format!(" {text} "));
        return edge;
    }

    let pill = |text: &str| cells(text) + pill_overhead;
    let whole = |ticket: &Option<String>, title: &Option<String>| {
        let gap = usize::from(ticket.is_some() && title.is_some());
        ticket.as_deref().map_or(0, pill) + title.as_deref().map_or(0, pill) + gap
    };
    let cut_ticket = |ticket: Option<String>, cells_left: usize| {
        ticket.and_then(|text| {
            if cells(&text) <= cells_left {
                Some(text)
            } else if cells_left >= MIN_TICKET_CELLS {
                Some(fit_cells(&text, cells_left))
            } else {
                None
            }
        })
    };
    let (mut ticket, mut title) = (ticket, title);
    if whole(&ticket, &title) > room {
        let ticket_part = ticket.as_deref().map_or(0, |text| pill(text) + 1);
        let title_room = room.saturating_sub(ticket_part + pill_overhead);
        if let Some(text) = title.take() {
            if title_room >= MIN_TITLE_CELLS {
                title = Some(fit_cells(&text, title_room));
            } else if ticket.is_some() {
                // The title at its least, the ticket cut to what is left.
                let ticket_room = room.saturating_sub(2 * pill_overhead + MIN_TITLE_CELLS + 1);
                match cut_ticket(ticket.clone(), ticket_room) {
                    Some(cut) => {
                        ticket = Some(cut);
                        title = Some(fit_cells(&text, MIN_TITLE_CELLS));
                    }
                    None => ticket = cut_ticket(ticket, room.saturating_sub(pill_overhead)),
                }
            }
        } else {
            ticket = cut_ticket(ticket, room.saturating_sub(pill_overhead));
        }
    }
    edge.left = ticket.into_iter().chain(title).collect();
    edge
}

/// Whether the frame's `edge` shows less than the whole title of `task`: the
/// header then says the title on a line of its own. A task without a title
/// never has one cut.
pub fn title_is_cut(task: &TaskSummary, edge: &PanelEdge) -> bool {
    let Some(title) = task
        .title
        .as_deref()
        .map(one_line)
        .filter(|title| !title.trim().is_empty())
    else {
        return false;
    };
    edge.left.last() != Some(&title)
}

/// Draws the details of the selected task into `area`: a frame named after
/// the task, lit while the keys are in the details — in the answer panel too
/// (R4) — and what it holds inside it.
pub fn render(frame: &mut Frame, area: Rect, app: &mut TaskApp, styles: &Styles, stale: bool) {
    let frame_focused = !app.keys_on_list();
    let keys = match (frame_focused, app.panel_focused()) {
        (false, _) => KeysAt::Elsewhere,
        (true, true) => KeysAt::Panel,
        (true, false) => KeysAt::Content(app.step_focus()),
    };
    let hyperlinks = app.detail().hyperlinks();
    let axis_rows = app.detail().axis_rows();
    let glyph = app.loading_glyph();
    let still = app.standing_glyph();
    let loading = app.detail_loading();
    // A task created here that the server has not confirmed has no summary
    // yet: its row says where it stands (the new-task form).
    if let Some(pending) = app.list().selected_pending().cloned() {
        let inner = styles.render_panel(
            frame,
            area,
            panel_title(&pending.title, area.width),
            frame_focused,
        );
        super::new_task::render_pending(
            frame,
            inner,
            &pending,
            app.send_data(&pending.task_id),
            styles,
        );
        return;
    }
    // The action panel of the selected task takes the place of the
    // conversation's form (R12); it goes back over the screen after the draw.
    let mut panel = app.take_action_panel();
    let Some(view) = app.detail_view() else {
        app.restore_action_panel(panel);
        let inner = styles.render_panel(frame, area, " Details ", frame_focused);
        frame.render_widget(
            Paragraph::new(Line::styled("no task selected", styles.of(Role::Done))),
            inner,
        );
        return;
    };
    let edge = edge_layout(
        view.task,
        area.width,
        Styles::PILL_OVERHEAD,
        frame_focused,
        loading.then_some(glyph),
    );
    let inner = styles.render_panel_edge(frame, area, &edge, frame_focused, stale);
    let options = ViewOptions {
        frame_focused,
        stale,
        keys,
        hyperlinks,
        glyph,
        still,
        deferred: view.deferred,
        details_opened: view.details_opened,
        loading,
        title_cut: title_is_cut(view.task, &edge),
        closed_run: false,
        axis_rows,
    };
    let in_details = panel.is_some();
    let drawn = render_view(frame, inner, view, styles, options, panel.as_deref_mut());
    app.restore_action_panel(panel);
    if let Some(content) = drawn.content {
        app.panels_mut().record(Panel::Content, content);
    }
    if let Some(place) = drawn.panel {
        // The action panel drawn in the details is the window over the
        // screen, only drawn in another place.
        let drawn_as = if in_details {
            Panel::Overlay
        } else {
            Panel::Answer
        };
        app.panels_mut().record(drawn_as, place);
    }
}

/// Where the keys are, as the details draw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeysAt {
    /// In the tab's content; on *Progress* at this level.
    Content(StepFocus),
    /// In the answer panel.
    Panel,
    /// Outside the details: on the list.
    Elsewhere,
}

/// How the details are drawn, apart from what they show.
#[derive(Debug, Clone, Copy)]
pub(super) struct ViewOptions {
    /// The frame of the panel has the keyboard: the rules take its colour.
    pub(super) frame_focused: bool,
    /// No connection: everything is grey.
    pub(super) stale: bool,
    /// Where the keys are.
    pub(super) keys: KeysAt,
    /// Links are written as OSC 8 hyperlinks.
    pub(super) hyperlinks: bool,
    /// The glyph of the loading marker at the current frame.
    pub(super) glyph: &'static str,
    /// The glyph of the marker that does not move.
    pub(super) still: &'static str,
    /// The task is awaiting Enter before showing its execution details.
    pub(super) deferred: bool,
    /// Enter has requested its execution details.
    pub(super) details_opened: bool,
    /// A background read of the selected task is under way.
    pub(super) loading: bool,
    /// The frame's edge cuts the title, so the header says it in full.
    pub(super) title_cut: bool,
    /// A history entry: *Progress* shows the run the archive kept, with
    /// nothing to follow and no step to open.
    pub(super) closed_run: bool,
    /// How many rows a step takes on the axis of *Progress*.
    pub(super) axis_rows: AxisRows,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ViewAreas {
    pub(super) content: Option<Rect>,
    pub(super) panel: Option<Rect>,
}

/// Draws `view` — the details of a task, or of an entry of the history —
/// into `area`. Returns where the tab's content and the panel under it
/// went.
pub(super) fn render_view(
    frame: &mut Frame,
    area: Rect,
    view: DetailView<'_>,
    styles: &Styles,
    options: ViewOptions,
    actions: Option<&mut ActionPanel>,
) -> ViewAreas {
    let ViewOptions {
        frame_focused,
        stale,
        keys,
        hyperlinks,
        glyph,
        still,
        deferred,
        details_opened,
        loading,
        title_cut,
        closed_run,
        axis_rows,
    } = options;
    let content_keys = match keys {
        KeysAt::Content(step) => Some(step),
        KeysAt::Panel | KeysAt::Elsewhere => None,
    };
    let focused = content_keys.is_some();
    let inner_width = area.width.saturating_sub(3);
    let timeline = view.detail.progress.timeline();
    let usage = timeline
        .and_then(|response| response.timeline.as_ref())
        .and_then(task_usage_text::sum);
    let notice = notice(view.task, styles, stale, inner_width);
    let (lines, spots) = header(
        view.task,
        &view.detail.progress,
        usage.as_ref(),
        notice,
        styles,
        HeaderOptions {
            stale,
            title_cut,
            width: inner_width,
            wrap_usage: closed_run,
        },
    );
    let base_lines = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(SEPARATOR_ROW);
    // The *Conductor* tab has no answer panel: one waiting line, or nothing.
    let panel_height = match actions.as_deref() {
        Some(panel) => actions::panel_height(panel, area.width),
        None if view.tab == DetailTab::Conductor => u16::from(
            view.detail
                .waiting
                .wait_summary(&view.task.attention)
                .is_some(),
        ),
        None => view
            .detail
            .waiting
            .preferred_height(inner_width, area.height, base_lines),
    };
    let parts = areas(area, base_lines, panel_height);
    let content = Rect::new(
        parts.content.x.saturating_add(2),
        parts.content.y.saturating_add(1),
        parts.content.width.saturating_sub(3),
        parts.content.height.saturating_sub(2),
    );
    let header_content = Rect::new(
        parts.header.x.saturating_add(2),
        parts.header.y,
        parts.header.width.saturating_sub(3),
        parts.header.height,
    );
    frame.render_widget(Paragraph::new(lines), header_content);
    if hyperlinks {
        link_spots(frame.buffer_mut(), header_content, &spots);
    }
    let rule_role = if frame_focused && !stale {
        Role::Focus
    } else {
        Role::Done
    };
    let rule_style = styles.of(rule_role);
    // A frame too low for every header row has no room for the rule: it would
    // overwrite the last visible header row.
    if parts.header.height > 0 && parts.header.height == base_lines {
        let y = parts.header.y + parts.header.height - 1;
        draw_rule(
            frame.buffer_mut(),
            area,
            y,
            &rule_line(area.width, rule_style, None, None),
            rule_style,
        );
    }
    if deferred {
        let message = Rect::new(
            area.x.saturating_add(2),
            area.y.saturating_add(parts.header.height),
            area.width.saturating_sub(3),
            area.height.saturating_sub(parts.header.height),
        );
        frame.render_widget(
            Paragraph::new(Line::styled(
                "more data appears after you enter the task (Enter)",
                styles.of(Role::Attention),
            )),
            message,
        );
        return ViewAreas::default();
    }
    let tabs_content = Rect::new(
        parts.tabs.x.saturating_add(2),
        parts.tabs.y,
        parts.tabs.width.saturating_sub(3),
        parts.tabs.height.min(1),
    );
    let (names, selected_start, selected_width) = tab_bar(
        if closed_run {
            &DetailTab::HISTORY
        } else {
            &DetailTab::ALL
        },
        view.tab,
        focused,
        styles,
        tabs_content.width,
    );
    frame.render_widget(Paragraph::new(names), tabs_content);
    if parts.tabs.height > 1 {
        // The segment stays inside the names' room, as the names do.
        let room = usize::from(tabs_content.width);
        let start = (2 + selected_start).min(2 + room);
        let end = (start + selected_width).min(2 + room);
        let segment_role = if focused && !stale {
            Role::Focus
        } else {
            Role::Done
        };
        let segment = (
            start,
            end.saturating_sub(start),
            styles.of(segment_role).add_modifier(Modifier::BOLD),
        );
        draw_rule(
            frame.buffer_mut(),
            area,
            parts.tabs.y + 1,
            &rule_line(area.width, rule_style, Some(segment), None),
            rule_style,
        );
    }
    if requires_explicit_open(view.task)
        && details_opened
        && view.detail.progress.timeline().is_none()
        && loading
    {
        frame.render_widget(
            Paragraph::new(Line::styled("loading the details…", styles.of(Role::Done))),
            content,
        );
        return ViewAreas {
            content: Some(parts.content),
            panel: None,
        };
    }

    let unstarted = if closed_run && view.tab == DetailTab::Progress {
        closed_run_message(&view.detail.progress)
    } else {
        unstarted_message(view.task)
    };
    match (view.tab, unstarted) {
        (
            DetailTab::Progress
            | DetailTab::Conversation
            | DetailTab::Events
            | DetailTab::Conductor
            | DetailTab::State,
            Some(message),
        ) => {
            frame.render_widget(
                Paragraph::new(Line::styled(message, styles.of(Role::Done))),
                content,
            );
        }
        (DetailTab::Progress, None) => {
            if !closed_run {
                view.detail.ensure_step_built();
            }
            progress::render(
                frame,
                content,
                styles,
                &mut view.detail.progress,
                view.task.gate_automation.as_ref(),
                view.task
                    .runner
                    .as_ref()
                    .and_then(|runner| runner.last_contact_at),
                stale,
                content_keys,
                Glyphs {
                    moving: glyph,
                    still,
                },
                axis_rows,
                closed_run,
            )
        }
        (DetailTab::Conversation, None) => {
            // The strip spans the whole pane, from right under the tabs.
            let (strip, content) = under_strip(parts.content, content);
            conversation::render_step_strip(
                frame,
                strip,
                styles,
                &view.detail.conversation,
                focused,
                stale,
            );
            conversation::render(
                frame,
                content,
                styles,
                &mut view.detail.conversation,
                stale,
                focused,
                Glyphs {
                    moving: glyph,
                    still,
                },
            );
        }
        (DetailTab::Events, None) => {
            events::render(
                frame,
                content,
                styles,
                &mut view.detail.events,
                stale,
                focused,
                glyph,
            );
        }
        (DetailTab::Conductor, None) => {
            // The chat list, when the runner keeps chat threads, spans the
            // whole pane, from right under the tabs.
            let content = if view.detail.conductor.shows_chat_list() {
                let (list, content) = under_strip(parts.content, content);
                conductor::render_chat_list(
                    frame,
                    list,
                    styles,
                    &view.detail.conductor,
                    focused,
                    stale,
                );
                content
            } else {
                content
            };
            conductor::render(
                frame,
                content,
                styles,
                &mut view.detail.conductor,
                view.task,
                stale,
                focused,
                Glyphs {
                    moving: glyph,
                    still,
                },
            );
        }
        (DetailTab::State, None) => {
            state_tab::render(
                frame,
                content,
                styles,
                &mut view.detail.state,
                stale,
                focused,
                glyph,
            );
        }
        (DetailTab::Info, _) => {
            info::render(
                frame,
                content,
                styles,
                &mut view.detail.info,
                view.task,
                stale,
            );
        }
    }
    if let (Some(place), Some(panel)) = (parts.panel, actions) {
        actions::render_panel(frame, place, "", panel, styles);
        panel.in_details = true;
    } else if let Some(panel) = parts.panel.filter(|_| view.tab == DetailTab::Conductor) {
        view.detail.waiting.render_wait_line(
            frame,
            panel,
            styles,
            stale,
            &view.task.attention,
            view.task.as_of,
        );
    } else if let Some(panel) = parts.panel {
        view.detail.waiting.render(
            frame,
            panel,
            styles,
            stale,
            keys == KeysAt::Panel,
            view.task.as_of,
        );
    }
    ViewAreas {
        content: Some(parts.content),
        panel: parts.panel,
    }
}

/// A strip of [`conversation::STEP_STRIP_ROWS`] rows at the top of `pane`,
/// right under the tabs and across the whole pane, and what is left of the
/// tab's `content` under it.
fn under_strip(pane: Rect, content: Rect) -> (Rect, Rect) {
    let strip = Rect::new(
        pane.x,
        pane.y,
        pane.width,
        conversation::STEP_STRIP_ROWS.min(pane.height),
    );
    let below = strip.bottom().saturating_sub(content.y).min(content.height);
    (
        strip,
        Rect::new(
            content.x,
            content.y + below,
            content.width,
            content.height - below,
        ),
    )
}

/// The tab titles, the active one in the focus role while the details have
/// the keyboard; and where the active one starts and how wide it is.
fn tab_bar(
    tabs: &[DetailTab],
    active: DetailTab,
    focused: bool,
    styles: &Styles,
    width: u16,
) -> (Line<'static>, usize, usize) {
    let names_width: usize = tabs.iter().map(|tab| Span::raw(tab.title()).width()).sum();
    let padded_width = names_width + tabs.len() * 2 + tabs.len().saturating_sub(1);
    let pad = usize::from(padded_width <= usize::from(width));
    let mut spans = Vec::new();
    let mut column = 0usize;
    let mut selected_start = 0usize;
    let mut selected_width = 0usize;
    for (index, &tab) in tabs.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw(" "));
            column += 1;
        }
        if pad > 0 {
            spans.push(Span::raw(" "));
            column += 1;
        }
        let style = if tab == active {
            let role = if focused { Role::Focus } else { Role::Calm };
            styles.selected_tab(role)
        } else {
            styles.of(Role::Done)
        };
        let tab_width = Span::raw(tab.title()).width();
        if tab == active {
            selected_start = column;
            selected_width = tab_width;
        }
        spans.push(Span::styled(tab.title().to_string(), style));
        column += tab_width;
        if pad > 0 {
            spans.push(Span::raw(" "));
            column += 1;
        }
    }
    (Line::from(spans), selected_start, selected_width)
}

/// A rule `width` cells wide in `style`. `segment` is `(start, width, style)`
/// of a heavy stretch (`━`); `label` is a text with its style, written near
/// the right end as `─── text ─`. The label is left out when it does not fit
/// with a space and a cell of rule on both sides, or would touch the segment.
pub(super) fn rule_line(
    width: u16,
    style: Style,
    segment: Option<(usize, usize, Style)>,
    label: Option<(&str, Style)>,
) -> Line<'static> {
    let width = usize::from(width);
    let mut cells_of: Vec<(char, Style)> = vec![('─', style); width];
    if let Some((start, length, segment_style)) = segment {
        for cell in cells_of.iter_mut().skip(start).take(length) {
            *cell = ('━', segment_style);
        }
    }
    if let Some((text, text_style)) = label {
        let text_width = cells(text);
        if width >= text_width + 4 {
            let start = width - text_width - 3;
            if segment.is_none_or(|(at, length, _)| at + length <= start) {
                cells_of[start] = (' ', style);
                let mut at = start + 1;
                for ch in text.chars() {
                    let glyph_width = cells(&ch.to_string());
                    cells_of[at] = (ch, text_style);
                    for filler in cells_of
                        .iter_mut()
                        .skip(at + 1)
                        .take(glyph_width.saturating_sub(1))
                    {
                        *filler = ('\u{200b}', text_style);
                    }
                    at += glyph_width.max(1);
                }
                cells_of[width - 2] = (' ', style);
            }
        }
    }
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut run_style = style;
    for (ch, cell_style) in cells_of {
        if ch == '\u{200b}' {
            continue;
        }
        if cell_style != run_style && !run.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut run), run_style));
        }
        run_style = cell_style;
        run.push(ch);
    }
    if !run.is_empty() {
        spans.push(Span::styled(run, run_style));
    }
    Line::from(spans)
}

/// Writes `line` over the row `y` of `area` and joins the frame's sides to it
/// with `├` and `┤`, where the cells beside it hold the frame's `│`.
pub(super) fn draw_rule(buffer: &mut Buffer, area: Rect, y: u16, line: &Line<'_>, style: Style) {
    let mut x = area.x;
    for span in &line.spans {
        for ch in span.content.chars() {
            if x < area.right() {
                if let Some(cell) = buffer.cell_mut((x, y)) {
                    // Drops what the cell held before, e.g. a link's forced width.
                    cell.reset();
                    cell.set_symbol(&ch.to_string());
                    cell.set_style(span.style);
                }
                x += u16::try_from(cells(&ch.to_string())).unwrap_or(1);
            }
        }
    }
    let sides = [(area.x.checked_sub(1), "├"), (Some(area.right()), "┤")];
    for (x, joint) in sides {
        let Some(x) = x else { continue };
        if let Some(cell) = buffer.cell_mut((x, y)) {
            if cell.symbol() == "│" {
                cell.set_symbol(joint);
                cell.set_style(style);
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct HeaderOptions {
    stale: bool,
    /// The frame's edge cuts the title: the header's first line says it.
    title_cut: bool,
    width: u16,
    /// The usage line keeps its whole split at any width, on more lines,
    /// where it would otherwise lose its subagents and then be cut (the
    /// History, R12).
    wrap_usage: bool,
}

fn greyed(role: Role, stale: bool) -> Role {
    if stale {
        Role::Done
    } else {
        role
    }
}

fn header(
    task: &TaskSummary,
    progress: &Progress,
    usage: Option<&TaskUsage>,
    notice: Option<Line<'static>>,
    styles: &Styles,
    options: HeaderOptions,
) -> (Vec<Line<'static>>, Vec<LinkSpot>) {
    let HeaderOptions {
        stale,
        title_cut,
        width,
        wrap_usage,
    } = options;
    let width = usize::from(width);

    let mut lines = Vec::new();
    if title_cut {
        lines.push(title_line(task, styles, greyed(Role::Calm, stale), width));
    }
    lines.push(status_line(task, progress, styles, stale, width));

    if let Some(usage) = usage {
        let texts = if wrap_usage {
            usage_wrapped(usage, width)
        } else {
            usage_text(usage, width).into_iter().collect()
        };
        for text in texts {
            lines.push(Line::from(Span::styled(
                text,
                styles.of(greyed(Role::Calm, stale)),
            )));
        }
    }
    lines.extend(notice);

    let mut spots = Vec::new();
    if !task.workspaces.is_empty() {
        lines.push(workspaces_rule(task.workspaces.len(), styles, width));
    }
    for row in workspace_rows::rows(&task.workspaces, width) {
        let row_index = u16::try_from(lines.len()).unwrap_or(u16::MAX);
        let (line, link) = workspace_line(&row, styles, stale);
        spots.extend(link.map(|(column, width, url)| LinkSpot {
            row: row_index,
            column,
            width,
            url,
        }));
        lines.push(line);
    }
    (lines, spots)
}

/// The grey rule above the workspace rows, ` ── workspaces ───── `, with a
/// blank cell at each end; `workspace` when the task has one (a monorepo).
fn workspaces_rule(count: usize, styles: &Styles, width: usize) -> Line<'static> {
    let label = if count == 1 {
        "workspace"
    } else {
        "workspaces"
    };
    let lead = format!(" ── {label} ");
    let fill = width.saturating_sub(cells(&lead) + 1);
    let text = fit_cells(&format!("{lead}{} ", "─".repeat(fill)), width);
    Line::from(Span::styled(text, styles.of(Role::Done)))
}

/// The usage line in `width` cells: whole, else without the subagents, else
/// cut with `…`; `None` when there is nothing to show.
fn usage_text(usage: &TaskUsage, width: usize) -> Option<String> {
    let full = task_usage_text::line(usage, true)?;
    if cells(&full) <= width {
        return Some(full);
    }
    let shorter = task_usage_text::line(usage, false).unwrap_or(full);
    Some(fit_cells(&shorter, width))
}

/// The whole usage line in `width` cells, broken between its groups (` · `)
/// onto as many lines as it needs; a group wider than `width` is cut with `…`.
fn usage_wrapped(usage: &TaskUsage, width: usize) -> Vec<String> {
    let Some(full) = task_usage_text::line(usage, true) else {
        return Vec::new();
    };
    let mut lines: Vec<String> = Vec::new();
    for group in full.split(" · ") {
        match lines.last_mut() {
            Some(last) if cells(last) + cells(" · ") + cells(group) <= width => {
                last.push_str(" · ");
                last.push_str(group);
            }
            _ => lines.push(fit_cells(group, width)),
        }
    }
    lines
}

fn title_line(task: &TaskSummary, styles: &Styles, role: Role, width: usize) -> Line<'static> {
    let title = title_of(task);
    let identity = task.task_id.to_string();
    let identity_is_leading = title.strip_prefix(&identity).is_some_and(|suffix| {
        suffix.is_empty()
            || suffix
                .chars()
                .next()
                .is_some_and(|ch| !ch.is_alphanumeric() && ch != '-' && ch != '_')
    });
    let text = if identity_is_leading {
        fit_cells(&title, width)
    } else {
        let identity_suffix = format!("  {identity}");
        let suffix_width = cells(&identity_suffix);
        if suffix_width <= width {
            format!(
                "{}{identity_suffix}",
                fit_cells(&title, width - suffix_width)
            )
        } else {
            fit_cells(&identity, width)
        }
    };
    Line::from(Span::styled(text, styles.strong(role)))
}

fn status_line(
    task: &TaskSummary,
    progress: &Progress,
    styles: &Styles,
    stale: bool,
    width: usize,
) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let icon = state_icon(task);
    let state = format!("{} {}", icon.glyph(), status_word(task, icon));
    spans.push(Span::styled(
        state.clone(),
        styles.of(greyed(icon.role(), stale)),
    ));
    let mut used = cells(&state);
    let mut ordered = status_parts(task, progress);
    // Preserve warning cues before optional duration and secondary detail.
    ordered.sort_by_key(|(_, role)| match role {
        Role::Attention => 0,
        Role::Calm => 1,
        Role::Done => 2,
        _ => 3,
    });
    for (text, role) in ordered {
        let separator = " · ";
        let remaining = width.saturating_sub(used);
        let needed = cells(separator) + cells(&text);
        if used + needed <= width {
            spans.push(Span::styled(separator, styles.of(Role::Done)));
            spans.push(Span::styled(text.clone(), styles.of(greyed(role, stale))));
            used += needed;
        } else if role == Role::Done {
            continue;
        } else if remaining > cells(separator) {
            let shortened = fit_cells(&text, remaining - cells(separator));
            if !shortened.is_empty() {
                spans.push(Span::styled(separator, styles.of(Role::Done)));
                spans.push(Span::styled(shortened, styles.of(greyed(role, stale))));
            }
            break;
        }
    }
    Line::from(spans)
}

/// One workspace row as a line and, when it has a pull request link, where
/// the link is in it: `(column, width, url)`.
fn workspace_line(
    row: &[Piece],
    styles: &Styles,
    stale: bool,
) -> (Line<'static>, Option<(u16, u16, String)>) {
    let mut spans = Vec::new();
    let mut link = None;
    let mut column = 0usize;
    for piece in row {
        let role = match piece.part {
            Part::Name | Part::Repo | Part::Branch | Part::PrText => Role::Calm,
            Part::Gap | Part::Separator => Role::Done,
            Part::Added => Role::Added,
            Part::Removed => Role::Removed,
            Part::PrLink => Role::Link,
        };
        let width = cells(&piece.text);
        if let (Some(url), Ok(column), Ok(width)) =
            (&piece.url, u16::try_from(column), u16::try_from(width))
        {
            link = Some((column, width, url.clone()));
        }
        column += width;
        let role = if stale { Role::Done } else { role };
        spans.push(Span::styled(piece.text.clone(), styles.of(role)));
    }
    (Line::from(spans), link)
}

/// Display width of `text` in terminal cells.
pub(super) fn cells(text: &str) -> usize {
    Span::raw(text).width()
}

/// The icon that shows who runs a step and what it is, from the step's action
/// type and, for a `decision`, who decides.
///
/// `None` for a kind without an icon: the unsupported `human` type, an unknown
/// type and the terminal state.
fn step_icon(action_type: Option<&str>, decision_by: Option<&str>) -> Option<&'static str> {
    match (action_type?, decision_by) {
        ("agent", _) => Some("✨"),
        ("script", _) => Some("💻"),
        ("profile", _) => Some("⚖️"),
        ("wait", _) => Some("✋"),
        ("decision", Some("conductor")) => Some("⚡🔀"),
        ("decision", Some("human")) => Some("🧑🔀"),
        ("decision", _) => Some("🔀"),
        _ => None,
    }
}

/// The icon of the kind of a timeline entry's step, when it has one.
pub(super) fn position_icon(position: &Position) -> Option<&'static str> {
    step_icon(
        position.action_type.as_deref(),
        position.decision_by.as_deref(),
    )
}

/// The icon of the kind of the step the runner cursor is in, when it has one.
pub(super) fn cursor_icon(cursor: &ExecutionCursor) -> Option<&'static str> {
    step_icon(
        cursor.current_action_type.as_deref(),
        cursor.current_decision_by.as_deref(),
    )
}

pub(super) fn step_name(icon: Option<&str>, label: &str) -> String {
    icon.map_or_else(|| label.to_string(), |icon| format!("{icon} {label}"))
}

pub(super) fn fit_step_name(icon: Option<&str>, label: &str, width: usize) -> String {
    let icon_cells = icon.map_or(0, |icon| cells(icon) + 1);
    match icon {
        Some(icon) if width >= icon_cells => {
            format!("{icon} {}", fit_cells(label, width - icon_cells))
        }
        Some(_) => fit_cells(&step_name(icon, label), width),
        None => fit_cells(label, width),
    }
}

pub(super) fn fit_cells(text: &str, width: usize) -> String {
    if Span::raw(text).width() <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut output = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let cells = Span::raw(ch.to_string()).width();
        if used + cells > width.saturating_sub(1) {
            break;
        }
        used += cells;
        output.push(ch);
    }
    output.push('…');
    output
}

/// The one line under the header: what an interrupted task waits for — the
/// automatic resume, or its owner (R6, R7) — or why the control plane paused
/// it and when it resumes, or else that the
/// installation's default harness cannot be used by this task, and which one
/// it keeps (R16c), cut to `width`; `None` when there is nothing to say. The
/// harness's full reason is in *Info*.
fn notice(task: &TaskSummary, styles: &Styles, stale: bool, width: u16) -> Option<Line<'static>> {
    if let Some(loss) = narsor_protocol::display::loss_state(task.runner_state, &task.resume) {
        let role = if loss.needs_owner() {
            Role::Problem
        } else {
            Role::Attention
        };
        return Some(Line::styled(
            fit_cells(&describe_loss(&loss), usize::from(width)),
            styles.of(greyed(role, stale)),
        ));
    }
    if task.state == TaskState::Paused {
        if let Some(reason) = crate::cli::task_text::pause_reason_text(task) {
            return Some(Line::styled(
                fit_cells(&one_line(&reason), usize::from(width)),
                styles.of(greyed(Role::Calm, stale)),
            ));
        }
    }
    let unavailable = task.runner.as_ref()?.default_harness_unavailable.as_ref()?;
    let text = format!(
        "{} unavailable here — {} stays",
        one_line(&unavailable.harness),
        one_line(&unavailable.kept)
    );
    Some(Line::styled(
        fit_cells(&text, usize::from(width)),
        styles.of(greyed(Role::Attention, stale)),
    ))
}

/// The state in a word, from the same icon the list draws, so the two never
/// disagree. A task in the error state is `failed`; any other problem is
/// just a `problem`.
fn status_word(task: &TaskSummary, icon: StateIcon) -> &'static str {
    if icon == StateIcon::Problem && task.state == TaskState::Error {
        "failed"
    } else {
        icon.word()
    }
}

/// What follows the state on the status line: the queue, or the step, the
/// workflow, the time and a controller that is not there.
fn status_parts(task: &TaskSummary, progress: &Progress) -> Vec<(String, Role)> {
    let workflow = (
        format!("{} v{}", one_line(&task.workflow_id), task.workflow_version),
        Role::Done,
    );
    let mut parts = Vec::new();
    if task.state == TaskState::Queued {
        parts.push((queue_text(task), Role::Calm));
        parts.push(workflow);
        return parts;
    }
    let named = task.runner.as_ref().and_then(|runner| {
        let cursor = &runner.execution_cursor;
        let name = one_line(cursor.current_state.as_deref()?);
        (!name.trim().is_empty()).then(|| step_name(cursor_icon(cursor), &name))
    });
    let step_number = progress.step_count().map(|(at, _)| at);
    match (step_number, named) {
        (Some(at), Some(name)) => parts.push((format!("step {at} · {name}"), Role::Calm)),
        (Some(at), None) => parts.push((format!("step {at}"), Role::Calm)),
        (None, Some(name)) => parts.push((format!("step {name}"), Role::Calm)),
        (None, None) => {}
    }
    parts.push(workflow);
    if let Some(seconds) = elapsed(task) {
        parts.push((short_age(seconds), Role::Done));
    }
    if task.state == TaskState::Running {
        if let Some(offline) = controller_offline(task) {
            parts.push((offline, Role::Attention));
        }
    }
    parts
}

/// The whole life of a task so far, or what it took: it runs until the
/// runner's last word when the runner finished.
fn elapsed(task: &TaskSummary) -> Option<i64> {
    let finished = task
        .runner
        .as_ref()
        .is_some_and(|runner| runner.execution_status.is_terminal());
    let until = match (&task.runner, finished) {
        (Some(runner), true) => runner.observed_at,
        _ => task.as_of,
    };
    Some((until - task.created_at).num_seconds())
}

/// `controller offline 4m` when no live controller holds the task's backend.
fn controller_offline(task: &TaskSummary) -> Option<String> {
    use crate::controller_protocol::Freshness;
    match &task.controller {
        Some(controller) if controller.freshness == Freshness::Live => None,
        Some(controller) => Some(match controller.last_heartbeat_at {
            Some(at) => format!(
                "controller offline {}",
                short_age((task.as_of - at).num_seconds())
            ),
            None => "controller offline".to_string(),
        }),
        None => Some("no controller".to_string()),
    }
}

/// What line 2 says of a queued task: why it waits. The place in the queue
/// is not shown: the row order, which the server sets, is the queue.
pub fn queue_text(task: &TaskSummary) -> String {
    match task.queue.as_ref() {
        Some(queue) => match &queue.reason {
            QueueReason::WaitingForCapacity { running, limit, .. } => {
                format!("waits for a slot ({running}/{limit})")
            }
            QueueReason::ControllerOffline => format!(
                "controller offline {}",
                short_age((task.as_of - queue.since).num_seconds())
            ),
            QueueReason::Admitted => "admitted, waits to start".to_string(),
            QueueReason::BackendUnknown { .. } => "backend unknown".to_string(),
        },
        None => "queued".to_string(),
    }
}

/// Whether `url` may be embedded in an OSC 8 sequence: `http(s)` and nothing
/// but printable ASCII, which rules out ESC, BEL, C1 controls, spaces and
/// bidirectional overrides that could end the sequence or disguise the target.
fn is_safe_link_target(url: &str) -> bool {
    (url.starts_with("http://") || url.starts_with("https://"))
        && url.chars().all(|c| c.is_ascii_graphic())
}

/// Makes the links at `spots` clickable by writing OSC 8 into the buffer.
///
/// Each link becomes one cell holding the escape sequences and the whole
/// visible text, told to occupy its true width ([`CellDiffOption::ForcedWidth`])
/// so the terminal backend neither counts the escape bytes as columns nor
/// draws over the cells the text spans. A link that does not fit on the line is
/// left as plain text.
fn link_spots(buffer: &mut Buffer, header: Rect, spots: &[LinkSpot]) {
    for spot in spots {
        let y = header.y.saturating_add(spot.row);
        if y >= header.y.saturating_add(header.height) {
            continue;
        }
        let end = u32::from(spot.column) + u32::from(spot.width);
        let (Some(width), true) = (NonZeroU16::new(spot.width), end <= u32::from(header.width))
        else {
            continue;
        };
        if !is_safe_link_target(&spot.url) {
            continue;
        }
        let x = header.x + spot.column;
        let text: String = (0..spot.width)
            .map(|offset| buffer[(x + offset, y)].symbol().to_string())
            .collect();
        // Last line of defence: nothing but the text itself may sit between the sequences.
        if one_line(&text) != text {
            continue;
        }
        let cell = &mut buffer[(x, y)];
        cell.set_symbol(&format!("\x1b]8;;{}\x1b\\{text}\x1b]8;;\x1b\\", spot.url));
        cell.set_diff_option(CellDiffOption::ForcedWidth(width));
    }
}

#[cfg(test)]
mod step_icon_tests {
    use super::step_icon;

    #[test]
    fn step_icon_names_who_runs_the_step_and_what_it_is() {
        assert_eq!(step_icon(Some("agent"), None), Some("✨"));
        assert_eq!(step_icon(Some("script"), None), Some("💻"));
        assert_eq!(step_icon(Some("profile"), None), Some("⚖️"));
        assert_eq!(step_icon(Some("profile"), Some("human")), Some("⚖️"));
        assert_eq!(step_icon(Some("wait"), None), Some("✋"));
        assert_eq!(step_icon(Some("decision"), Some("conductor")), Some("⚡🔀"));
        assert_eq!(step_icon(Some("decision"), Some("human")), Some("🧑🔀"));
        assert_eq!(step_icon(Some("decision"), None), Some("🔀"));
    }

    #[test]
    fn step_icon_is_none_for_a_kind_without_an_icon() {
        for kind in [Some("human"), Some("none"), Some("terminal"), None] {
            assert_eq!(step_icon(kind, None), None);
            assert_eq!(step_icon(kind, Some("human")), None);
        }
    }
}
