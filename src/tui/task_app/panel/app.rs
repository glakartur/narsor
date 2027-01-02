//! The application's part of the panel: the keys, the sends and the reads
//! that reach the panel of the selected task.

use crossterm::event::{KeyCode, KeyEvent};

use crate::api::ClientError;
use crate::controller_protocol::{
    ConductorReadResponse, OwnerCommandRequest, RefreshEnvironmentRequest, SubmitCommentRequest,
    SubmitInputRequest, SubmitOperatorCommandRequest, TaskSummary,
};

use crate::tui::chooser::Submission;
use crate::tui::keymap::{self, Action, Context};
use crate::tui::scroll::one_line;
use crate::tui::task_app::background::{DetailJob, JobKey, Outcome};
use crate::tui::task_app::notify::Severity;
use crate::tui::task_app::tabs::conductor;
use crate::tui::task_app::{failure_reason, DetailTab, Request, TaskApp};

use super::request::{AnswerRequest, PanelEffect, Submit};
use super::state::{one_line_per_row, WaitingPanel};

// ---------------------------------------------------------------------
// The application's part
// ---------------------------------------------------------------------

impl TaskApp {
    /// Whether the panel has the keyboard: the focus is in the details, on
    /// the panel, and there is a panel.
    /// The panel never has it on the *Conductor* tab, which shows only the
    /// waiting line.
    pub fn panel_focused(&self) -> bool {
        matches!(self.view, crate::tui::task_app::View::Tasks)
            && self.focus == crate::tui::task_app::Focus::Details
            && self.panel_focus
            && self.detail.tab() != DetailTab::Conductor
            && self.selected_panel().is_some_and(WaitingPanel::is_present)
    }

    fn selected_panel(&self) -> Option<&WaitingPanel> {
        let id = self.list.selected_id()?;
        self.detail.view(id).map(|view| &view.waiting)
    }

    /// Whether the panel's form asks the operator to confirm the send.
    pub(in crate::tui::task_app) fn panel_confirming(&self) -> bool {
        self.panel_focused()
            && self
                .selected_panel()
                .is_some_and(WaitingPanel::is_confirming)
    }

    /// Whether a key is typed into a field of the panel.
    pub(in crate::tui::task_app) fn panel_typing(&self) -> bool {
        self.panel_focused() && self.selected_panel().is_some_and(WaitingPanel::is_typing)
    }

    /// `Enter` on the list: the details of the selected task, and — when it
    /// waits — its panel unfolded with the focus on the actions. On the
    /// *Conductor* tab, which has no panel, a task that waits opens on
    /// *Progress*; one that does not stays on *Conductor*.
    pub(in crate::tui::task_app) fn open_selected(&mut self) {
        let Some(id) = self.list.selected_id().map(str::to_string) else {
            return;
        };
        self.focus = crate::tui::task_app::Focus::Details;
        self.panel_focus = false;
        self.back_to_axis();
        self.detail.view_mut(&id).details_opened = true;
        self.sync_waiting();
        if self.detail.tab() == DetailTab::Conductor {
            let waits = self
                .list
                .selected()
                .is_some_and(|task| !task.attention.is_empty());
            if !waits {
                return;
            }
            self.detail.set_tab(DetailTab::Progress);
        }
        if let Some(view) = self.detail.views.get_mut(&id) {
            if view.waiting.is_present() {
                view.waiting.expand();
                self.panel_focus = true;
            }
        }
    }

    /// `.` → *Choose the exit*: the details of the selected task with its
    /// panel unfolded and focused on the *Action* form, the cursor on the
    /// first exit.
    pub(in crate::tui::task_app) fn open_exit_choice(&mut self) {
        let Some(id) = self.list.selected_id().map(str::to_string) else {
            return;
        };
        // The *Action* form lives in the panel, which *Conductor* does not
        // show: the choice is made on *Progress*.
        let from = self.detail.tab();
        if from == DetailTab::Conductor {
            self.detail.set_tab(DetailTab::Progress);
        }
        self.detail.view_mut(&id).waiting.request_exit_choice();
        self.open_selected();
        let shown = self
            .detail
            .views
            .get_mut(&id)
            .is_some_and(|view| view.waiting.show_action_form());
        if !shown {
            self.detail.set_tab(from);
            self.panel_focus = false;
            self.detail.view_mut(&id).waiting.end_exit_request();
            self.notify(
                Severity::Warning,
                "Choose the exit: the action is no longer available",
            );
        }
    }

    /// Ends the *Action* form asked for while an agent works, once the
    /// operator is not in its panel any more, by whatever route.
    pub(in crate::tui::task_app) fn drop_exit_requests(&mut self) {
        let selected = self.list.selected_id().map(str::to_string);
        let inside = self.panel_focus && matches!(self.view, crate::tui::task_app::View::Tasks);
        let ended: Vec<String> = self
            .detail
            .views
            .iter()
            .filter(|(id, view)| {
                view.waiting.exit_requested()
                    && !(inside && selected.as_deref() == Some(id.as_str()))
            })
            .map(|(id, _)| id.clone())
            .collect();
        if ended.is_empty() {
            return;
        }
        for id in ended {
            if let Some(view) = self.detail.views.get_mut(&id) {
                view.waiting.end_exit_request();
            }
        }
        self.sync_waiting();
    }

    /// `Tab` in the details: to the panel, unfolding it. Not on the
    /// *Conductor* tab, where the answer is given on *Progress*.
    pub(in crate::tui::task_app) fn focus_panel(&mut self) {
        let Some(id) = self.list.selected_id().map(str::to_string) else {
            return;
        };
        if self.detail.tab() == DetailTab::Conductor {
            return;
        }
        match self.detail.views.get_mut(&id) {
            Some(view) if view.waiting.is_present() => {
                view.waiting.expand();
                self.panel_focus = true;
            }
            _ => self.notify(Severity::Warning, "this task waits for nothing"),
        }
    }

    /// Brings every task's panel in line with what its row says it waits on,
    /// and the drafts with what the panels hold. Call it after a list was
    /// read, an event was applied, a key edited a draft.
    pub fn sync_waiting(&mut self) {
        let selected = self.list.selected_id().map(str::to_string);
        let mut lost = false;
        let mut released = false;
        let mut switched = false;
        let mut exit_lost = false;
        let mut drafts = Vec::new();
        for task in self.list.tasks() {
            let id = task.task_id.as_str();
            let present = self
                .detail
                .views
                .get(id)
                .is_some_and(|view| view.waiting.is_present());
            let offers_forms = task
                .panel
                .as_ref()
                .is_some_and(|panel| !panel.forms.is_empty());
            let requested = self
                .detail
                .views
                .get(id)
                .is_some_and(|view| view.waiting.exit_requested());
            if task.attention.is_empty() && !offers_forms && !present && !requested {
                continue;
            }
            let view = self.detail.view_mut(id);
            let positions = view.progress().positions().to_vec();
            let effect = view.waiting.sync(task, &positions);
            if selected.as_deref() == Some(id) {
                lost = effect.lost_current;
                released = effect.released;
                switched = effect.switched;
                exit_lost = effect.exit_lost;
            }
            drafts.push((id.to_string(), view.draft_text()));
        }
        for (id, text) in drafts {
            self.detail.set_draft(&id, text);
        }
        if exit_lost {
            self.notify(
                Severity::Warning,
                "Choose the exit: the action is no longer available",
            );
            self.panel_focus = false;
        }
        if switched {
            self.notify(
                Severity::Warning,
                "the agent waits for something new — the form changed, the draft stays",
            );
        }
        if lost && self.panel_focus {
            self.panel_focus = false;
            let text = if released {
                "the wait is gone — the draft stays in the panel to copy"
            } else {
                "the wait is gone (an answer from another client?)"
            };
            self.notify(Severity::Warning, text);
        }
    }

    /// A key while the panel has the keyboard.
    pub(in crate::tui::task_app) fn on_panel_key(&mut self, key: KeyEvent) -> Request {
        let Some(id) = self.list.selected_id().map(str::to_string) else {
            return Request::None;
        };
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) && !self.panel_confirming() {
            // Tab changes the outer panel focus. Chooser fields use arrows and
            // Enter, so leaving here never submits or discards a draft.
            if let Some(view) = self.detail.views.get_mut(&id) {
                view.waiting.leave();
            }
            self.panel_focus = false;
            return Request::None;
        }
        if !self.panel_typing() {
            match keymap::lookup(Context::Panel, &key) {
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
        let effect = self
            .detail
            .views
            .get_mut(&id)
            .map_or(PanelEffect::None, |view| view.waiting.on_key(key));
        let request = match effect {
            PanelEffect::None => Request::None,
            PanelEffect::Collapse => {
                if let Some(view) = self.detail.views.get_mut(&id) {
                    view.waiting.fold();
                }
                self.panel_focus = false;
                Request::None
            }
            PanelEffect::Cleared => {
                self.notify(Severity::Success, "draft cleared");
                Request::None
            }
            PanelEffect::Notice(text) => {
                self.notify(Severity::Warning, text);
                Request::None
            }
            PanelEffect::Submit(submission) => self.submit_answer(&id, &submission),
            PanelEffect::Confirm(submission) => self.ask_to_confirm(&id, &submission),
            PanelEffect::Comment(text) => self.submit_comment_text(&id, text),
            PanelEffect::OpenMenu(label) => self.open_menu_at(&label),
            PanelEffect::ExitChoice(label) => {
                let request = self.send_exit_choice(&label);
                if request != Request::None {
                    // The exit ends the step: the operator leaves the panel.
                    self.panel_focus = false;
                }
                request
            }
        };
        self.sync_draft(&id);
        request
    }

    /// A paste while the panel has the keyboard: into the field being typed
    /// in, and nowhere else.
    pub(in crate::tui::task_app) fn on_panel_paste(&mut self, pasted: &str) {
        let Some(id) = self.list.selected_id().map(str::to_string) else {
            return;
        };
        let used = self
            .detail
            .views
            .get_mut(&id)
            .is_some_and(|view| view.waiting.paste(pasted));
        if used {
            self.sync_draft(&id);
        }
    }

    /// An action that cannot be undone: the request is prepared as for any
    /// other, but waits in the confirmation window for `y`.
    fn ask_to_confirm(&mut self, id: &str, submission: &Submission) -> Request {
        let Request::Answer(request) = self.submit_answer(id, submission) else {
            return Request::None;
        };
        if let Some(view) = self.detail.views.get_mut(id) {
            view.waiting.unprepare(&request.waiting_id);
        }
        let (label, mut lines) = self
            .selected_panel()
            .and_then(|panel| {
                // The submission counts from after action 0, when there is one.
                panel.chooser().and_then(|chooser| {
                    chooser
                        .items()
                        .get(submission.index + panel.chooser_offset())
                })
            })
            .map_or_else(
                || (submission.label.clone(), Vec::new()),
                |item| (item.label.clone(), one_line_per_row(&item.description)),
            );
        lines.push("! This cannot be undone.".to_string());
        self.confirm_answer(request, format!("{} !", one_line(&label)), lines);
        Request::None
    }

    /// Turns a chosen action into a request, unless the connection or the
    /// action's own rules say no.
    fn submit_answer(&mut self, id: &str, submission: &Submission) -> Request {
        let clone = self
            .detail
            .views
            .get(id)
            .is_some_and(|view| view.waiting.chooses_clone(submission));
        if clone {
            if let Some(task) = self
                .list
                .tasks()
                .iter()
                .find(|task| task.task_id.as_str() == id)
            {
                return Request::OpenClone(crate::tui::task_app::new_task::CloneSource {
                    task_id: id.to_string(),
                    title: crate::tui::task_app::list::title_of(task),
                });
            }
            return Request::None;
        }
        self.submit_with(id, |waiting, task| waiting.prepare(task, submission))
    }

    /// Turns the text of action 0 into a request, unless the connection says no.
    fn submit_comment_text(&mut self, id: &str, text: String) -> Request {
        self.submit_with(id, |waiting, task| waiting.prepare_comment(task, text))
    }

    fn submit_with(
        &mut self,
        id: &str,
        prepare: impl FnOnce(&mut WaitingPanel, &TaskSummary) -> Result<AnswerRequest, String>,
    ) -> Request {
        let refusal = self.mutation_refusal().err();
        let Some(task) = self
            .list
            .tasks()
            .iter()
            .find(|task| task.task_id.as_str() == id)
        else {
            return Request::None;
        };
        let Some(view) = self.detail.views.get_mut(id) else {
            return Request::None;
        };
        if let Some(reason) = refusal {
            view.waiting.fail(reason);
            return Request::None;
        }
        match prepare(&mut view.waiting, task) {
            Ok(request) => Request::Answer(Box::new(request)),
            Err(message) => {
                view.waiting.fail(message);
                Request::None
            }
        }
    }

    /// Sends a chosen action. Success keeps the focus in the details on the timeline and says
    /// what happened; a refusal keeps the panel with the typed text, shows why
    /// and reads the tasks again.
    pub(in crate::tui::task_app) async fn answer(&mut self, request: AnswerRequest) {
        let AnswerRequest {
            task_id,
            waiting_id,
            title,
            generation,
            key,
            summary,
            submit,
        } = request;
        let had_slot = self.holds_slot(&task_id);
        let result = match submit {
            Submit::Input {
                pending_input_id,
                delivery,
            } => self
                .client
                .control_input(
                    &task_id,
                    &SubmitInputRequest {
                        pending_input_id,
                        idempotency_key: key,
                        delivery: *delivery,
                    },
                )
                .await
                .map(drop),
            Submit::Operator(command) => self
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
                .map(drop),
            Submit::Owner(command) => self
                .client
                .control_command(
                    &task_id,
                    &OwnerCommandRequest {
                        command,
                        idempotency_key: key,
                        expected_generation: Some(generation),
                        force: false,
                    },
                )
                .await
                .map(drop),
            Submit::RefreshEnvironment => self
                .client
                .control_refresh_environment(
                    &task_id,
                    &RefreshEnvironmentRequest {
                        expected_generation: Some(generation),
                    },
                )
                .await
                .map(drop),
            Submit::Comment(text) => self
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
                .map(drop),
        };
        match result {
            Ok(()) => {
                self.settle_answer(&task_id, &waiting_id, Ok(()));
                self.focus = crate::tui::task_app::Focus::Details;
                self.panel_focus = false;
                self.back_to_axis();
                // An answer to a task without a slot resumes it; the resume
                // waits when the backend is full.
                self.after_work_check(
                    &task_id,
                    had_slot,
                    Severity::Success,
                    format!("{title}: {summary}"),
                );
            }
            Err(error) => {
                let retryable = crate::tui::task_app::is_transport(&error);
                let reason = failure_reason(&error);
                self.note_transport(&error);
                self.settle_answer(&task_id, &waiting_id, Err((reason.clone(), retryable)));
                let text = format!("{title}: not sent — {reason}");
                if retryable {
                    self.notify(Severity::Error, text);
                } else {
                    // The read changes the list; the reason is the last word
                    // on the bar once it is in.
                    self.notify_after_refresh(Severity::Error, text);
                }
            }
        }
    }

    fn settle_answer(
        &mut self,
        task_id: &str,
        waiting_id: &str,
        outcome: Result<(), (String, bool)>,
    ) {
        if let Some(view) = self.detail.views.get_mut(task_id) {
            view.waiting.settle(waiting_id, outcome);
        }
        self.sync_draft(task_id);
    }

    /// Starts the read of the conductor's state when the answer panel is made
    /// of it, or the *Conductor* tab is shown, and the task has not got it for
    /// this revision. One read serves both. The tab's chat is read from the
    /// last entry held, a page at a time, up to [`conductor::MAX_PAGES`] pages.
    pub(in crate::tui::task_app) fn start_conductor_read(&mut self, id: &str, revision: u64) {
        let shown = self.detail.tab() == crate::tui::task_app::DetailTab::Conductor;
        let Some(view) = self.detail.views.get(id) else {
            return;
        };
        let panel = view.waiting.needs_conductor(revision);
        let tab = shown
            && view
                .conductor
                .needs_read(revision, std::time::Instant::now());
        if !panel && !tab {
            return;
        }
        let first = view.conductor.last_sequence();
        let thread = view.conductor.read_thread();
        let client = self.client.clone();
        let task_id = id.to_string();
        self.background.start(
            JobKey::Detail(task_id.clone(), DetailJob::Conductor),
            async move {
                let mut reads = Vec::new();
                let mut after = first;
                for _ in 0..conductor::MAX_PAGES {
                    let query = crate::controller_protocol::ConductorReadQuery {
                        after,
                        limit: None,
                        thread: thread.clone(),
                    };
                    let result = crate::tui::task_app::detail::bounded_read(
                        crate::tui::task_app::detail::RELAYED_READ_LIMIT,
                        client.control_conductor(&task_id, &query),
                    )
                    .await;
                    // The next page, when this one was read, the tab shows
                    // the chat and there is more of it.
                    let next = match &result {
                        Ok(ConductorReadResponse::Available { conductor, .. })
                            if shown && conductor.chat_has_more =>
                        {
                            conductor
                                .chat
                                .last()
                                .map(|entry| entry.sequence)
                                .filter(|last| *last > after)
                        }
                        _ => None,
                    };
                    reads.push(crate::tui::task_app::detail::DetailRead::Conductor(result));
                    match next {
                        Some(next) => after = next,
                        None => break,
                    }
                }
                Outcome::new(move |app: &mut TaskApp| {
                    // The tab moved to another chat while this one was read:
                    // the read is of no use, the next one reads the chat shown.
                    let moved = app
                        .detail
                        .views
                        .get(&task_id)
                        .is_some_and(|view| view.conductor.read_thread() != thread);
                    if moved {
                        return;
                    }
                    for read in reads {
                        app.on_detail_read(&task_id, revision, read);
                    }
                })
            },
        );
    }

    /// Takes a read of the conductor's state in: the panel and the tab both.
    pub(in crate::tui::task_app) fn apply_conductor_read(
        &mut self,
        task_id: &str,
        revision: u64,
        result: Result<ConductorReadResponse, ClientError>,
    ) {
        let result = self.settle(super::super::DetailTab::Conductor.title(), task_id, result);
        let Some(task) = self
            .list
            .tasks()
            .iter()
            .find(|task| task.task_id.as_str() == task_id)
        else {
            return;
        };
        let view = self.detail.view_mut(task_id);
        view.conductor
            .apply(revision, std::time::Instant::now(), result.clone());
        let positions = view.progress().positions().to_vec();
        view.waiting
            .apply_conductor(task, &positions, revision, result);
    }

    /// The steps were read: what a waiting says about them is built again.
    pub(in crate::tui::task_app) fn reread_waiting(&mut self, task_id: &str) {
        let Some(task) = self
            .list
            .tasks()
            .iter()
            .find(|task| task.task_id.as_str() == task_id)
        else {
            return;
        };
        let view = self.detail.view_mut(task_id);
        let positions = view.progress().positions().to_vec();
        view.waiting.reread(task, &positions);
    }
}
