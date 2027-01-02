//! *Info*: what the control plane knows about the task — what it was sealed
//! with, the workflow, the workspace, the runner, the controller.
//!
//! Everything but one row is read from the task summary the list already
//! holds, so the tab never waits for it. The one row is whether the task's
//! environment still matches the catalogue: the tab reads the task once more
//! with that comparison when it opens and again when the task's generation
//! moves (an environment refresh is a new generation). While the read runs
//! the row is absent; a failed read says so. Ages are counted from the moment
//! the summary was made (`as_of`), not from the clock of this terminal.
//!
//! Under the facts, *Blocked egress* lists what the task's egress filter
//! blocked: one record per target, port and check, with its count. That list
//! is a keyed background read of its own ([`DetailJob::EgressAttempts`]),
//! made when the tab is shown and again at most every
//! [`ATTEMPTS_PERIOD`] while it stays shown; a failed read keeps the last
//! list and says why.

use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::api::ClientError;
use crate::controller_protocol::{EgressAttemptView, EgressAttemptsView, Freshness, TaskSummary};
use crate::tui::keymap::Action;
use crate::tui::style::{Role, Styles};
use narsor_protocol::controller::{QueueReason, TaskState};

use super::super::super::scroll::one_line;
use super::super::background::{DetailJob, JobKey, Outcome};
use super::super::detail::short_age;
use super::super::egress::kind_word;
use super::super::TaskApp;
use crate::cli::task_text::{pause_reason_text, task_state_name, without_slot};

/// How often the blocked attempts are read again while the tab is shown.
pub const ATTEMPTS_PERIOD: Duration = Duration::from_secs(30);

/// What the tab remembers per task: how far it is scrolled, and the blocked
/// egress attempts of the task as last read.
#[derive(Debug, Clone)]
pub struct Info {
    top: usize,
    height: usize,
    /// `None` before the first answer; a failure keeps the last list.
    attempts: Option<Vec<EgressAttemptView>>,
    attempts_failure: Option<String>,
    attempts_read_at: Option<Instant>,
}

impl Default for Info {
    fn default() -> Self {
        Self {
            top: 0,
            height: 10,
            attempts: None,
            attempts_failure: None,
            attempts_read_at: None,
        }
    }
}

impl Info {
    /// Takes an answer of the read of the blocked attempts in.
    pub fn set_attempts(&mut self, read: Result<Vec<EgressAttemptView>, String>) {
        self.attempts_read_at = Some(Instant::now());
        match read {
            Ok(records) => {
                self.attempts = Some(records);
                self.attempts_failure = None;
            }
            Err(reason) => self.attempts_failure = Some(reason),
        }
    }

    /// Whether the blocked attempts are due for a read at `now`.
    fn attempts_due(&self, now: Instant) -> bool {
        self.attempts_read_at
            .is_none_or(|at| now.saturating_duration_since(at) >= ATTEMPTS_PERIOD)
    }

    /// The *Blocked egress* part of the tab: a blank line, the heading and
    /// one row per record.
    pub fn attempt_lines(&self, styles: &Styles, stale: bool) -> Vec<Line<'static>> {
        let mut sheet = Sheet {
            styles,
            stale,
            lines: vec![Line::raw("")],
        };
        sheet.lines.push(Line::styled(
            "Blocked egress",
            styles.of(sheet.grey(Role::Focus)),
        ));
        if let Some(reason) = &self.attempts_failure {
            sheet.row("read", format!("failed: {reason}"), Role::Problem);
        }
        match &self.attempts {
            None if self.attempts_failure.is_none() => {
                sheet.row("attempts", "being read…", Role::Done)
            }
            None => {}
            Some(records) if records.is_empty() => sheet.row("attempts", "none", Role::Done),
            Some(records) => {
                for record in records {
                    sheet.row(
                        kind_word(record.kind),
                        format!(
                            "{}:{} · {}× · last {}",
                            record.target,
                            record.port,
                            record.count,
                            record.last_at.format("%Y-%m-%d %H:%M UTC")
                        ),
                        Role::Attention,
                    );
                }
            }
        }
        sheet.lines
    }

    /// The first line shown.
    pub fn top(&self) -> usize {
        self.top
    }

    /// What a key does.
    pub fn on_action(&mut self, action: Action) {
        let page = self.height.max(1);
        match action {
            Action::Down => self.top += 1,
            Action::Up => self.top = self.top.saturating_sub(1),
            Action::PageDown => self.top += page,
            Action::PageUp => self.top = self.top.saturating_sub(page),
            Action::Top => self.top = 0,
            Action::Bottom => self.top = usize::MAX,
            _ => {}
        }
    }
}

/// A heading, then `label  value` rows under it.
struct Sheet<'a> {
    styles: &'a Styles,
    /// Without a connection everything is grey.
    stale: bool,
    lines: Vec<Line<'static>>,
}

impl Sheet<'_> {
    fn grey(&self, role: Role) -> Role {
        if self.stale {
            Role::Done
        } else {
            role
        }
    }

    fn heading(&mut self, text: &str) {
        if !self.lines.is_empty() {
            self.lines.push(Line::raw(""));
        }
        self.lines.push(Line::styled(
            text.to_string(),
            self.styles.of(self.grey(Role::Focus)),
        ));
    }

    fn row(&mut self, label: &str, value: impl Into<String>, role: Role) {
        self.lines.push(Line::from(vec![
            Span::styled(
                format!("  {:<14}", one_line(label)),
                self.styles.of(Role::Done),
            ),
            Span::styled(one_line(&value.into()), self.styles.of(self.grey(role))),
        ]));
    }
}

fn ago(task: &TaskSummary, at: DateTime<Utc>) -> String {
    format!("{} ago", short_age((task.as_of - at).num_seconds()))
}

fn freshness_word(freshness: Freshness) -> &'static str {
    match freshness {
        Freshness::Live => "current",
        Freshness::Stale => "stale",
    }
}

fn presence(present: bool) -> &'static str {
    if present {
        "present"
    } else {
        "absent"
    }
}

/// The task's environment identity, or that it is not assembled yet.
pub fn environment_text(task: &TaskSummary) -> String {
    match &task.environment_identity {
        Some(identity) => identity.clone(),
        None => "not assembled yet — the controller assembles it at the first start".to_string(),
    }
}

/// The lines of the tab for `task`.
pub fn lines(task: &TaskSummary, styles: &Styles, stale: bool) -> Vec<Line<'static>> {
    let mut sheet = Sheet {
        styles,
        stale,
        lines: Vec::new(),
    };

    sheet.heading("Sealed inputs");
    sheet.row("task", task.task_id.to_string(), Role::Calm);
    sheet.row(
        "created",
        task.created_at.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        Role::Calm,
    );
    sheet.row("launch digest", task.launch_digest.clone(), Role::Calm);
    sheet.row("environment", environment_text(task), Role::Calm);
    if let Some(ticket) = task.ticket.as_deref().filter(|ticket| !ticket.is_empty()) {
        sheet.row("ticket", ticket, Role::Calm);
    }
    if let Some(title) = task.title.as_deref().filter(|title| !title.is_empty()) {
        sheet.row("title", title, Role::Calm);
    }
    for workspace in &task.workspaces {
        let label = workspace.pr_label();
        if let (Some(number), Some(url)) = (label.number, label.url) {
            sheet.row(&workspace.name, format!("PR {number} → {url}"), Role::Calm);
        }
    }
    if task.inputs.is_empty() {
        sheet.row("answers", "none", Role::Done);
    }
    for input in &task.inputs {
        let mut text = format!(
            "{} for {}: {:?}",
            input.input_id, input.pending_input_id, input.status
        );
        if let Some(detail) = &input.detail {
            text.push_str(&format!(" ({detail})"));
        }
        sheet.row("answer", text, Role::Calm);
    }

    sheet.heading("Workflow");
    sheet.row(
        "workflow",
        format!("{} v{}", task.workflow_id, task.workflow_version),
        Role::Calm,
    );
    sheet.row("state", task_state_name(task.state), Role::Calm);
    if task.state == TaskState::Paused {
        if let Some(reason) = pause_reason_text(task) {
            sheet.row("pause reason", reason, Role::Calm);
        }
    }
    sheet.row("slot", slot_text(task), Role::Calm);
    sheet.row(
        "position",
        format!(
            "#{} · generation {} · revision {}",
            task.rank, task.generation, task.revision
        ),
        Role::Calm,
    );
    if let Some(queue) = &task.queue {
        let text = match &queue.reason {
            QueueReason::WaitingForCapacity {
                position,
                running,
                limit,
            } => {
                format!("waits for a slot: place {position}, {running} of {limit} held")
            }
            QueueReason::ControllerOffline => "controller offline — nothing starts".to_string(),
            QueueReason::Admitted => "admitted, waits for the controller to start it".to_string(),
            QueueReason::CatalogueMissing => {
                "no catalogue is approved — nothing starts before that (narsor-cli catalog approve)"
                    .to_string()
            }
            QueueReason::TaskImageMissing => {
                "the catalogue has no task image — approve one with an image (narsor-cli catalog approve)"
                    .to_string()
            }
            QueueReason::DockerNotAnswering => {
                "Docker on the controller does not answer — nothing starts".to_string()
            }
            QueueReason::BackendUnknown { detail } => format!("backend unknown: {detail}"),
            QueueReason::Unrecognized => "waits for a reason this client does not know".to_string(),
        };
        sheet.row(
            "queue",
            format!("{text} · for {}", ago(task, queue.since)),
            Role::Calm,
        );
    }
    if let Some(archive) = &task.archive {
        let text = match archive.completed_at {
            Some(at) => format!("archived {}", ago(task, at)),
            None => format!("archiving ordered {}", ago(task, archive.requested_at)),
        };
        sheet.row("archive", text, Role::Done);
    }

    sheet.heading("Workspace");
    match &task.observation {
        Some(observation) => {
            sheet.row(
                "workload",
                presence(observation.summary.workload_present),
                Role::Calm,
            );
            sheet.row(
                "storage",
                presence(observation.summary.storage_present),
                Role::Calm,
            );
            sheet.row(
                "observation",
                format!(
                    "{}, {}",
                    ago(task, observation.observed_at),
                    freshness_word(observation.freshness)
                ),
                if observation.freshness == Freshness::Stale {
                    Role::Attention
                } else {
                    Role::Calm
                },
            );
            if let Some(detail) = &observation.summary.detail {
                sheet.row("detail", detail.clone(), Role::Done);
            }
        }
        None => sheet.row("observation", "nothing yet", Role::Done),
    }
    // How the removed working runner ended (#325).
    if let Some(termination) =
        narsor_protocol::display::loss_termination(task.runner_state, &task.resume)
    {
        sheet.row(
            "ended",
            narsor_protocol::display::termination_summary(termination),
            Role::Problem,
        );
        for (index, line) in narsor_protocol::display::termination_lines(termination)
            .into_iter()
            .enumerate()
        {
            let label = if index == 0 { "last lines" } else { "" };
            sheet.row(label, line, Role::Done);
        }
    }

    sheet.heading("Runner");
    match &task.runner {
        Some(runner) => {
            sheet.row("status", runner.execution_status.as_str(), Role::Calm);
            if let Some(state) = &runner.execution_cursor.current_state {
                sheet.row("step", state.clone(), Role::Calm);
            }
            sheet.row("incarnation", runner.incarnation.clone(), Role::Done);
            sheet.row(
                "last contact",
                format!(
                    "{}, {}",
                    ago(task, runner.last_heard_at()),
                    freshness_word(runner.freshness)
                ),
                if runner.freshness == Freshness::Stale {
                    Role::Attention
                } else {
                    Role::Calm
                },
            );
            if let Some(problem) = &runner.problem {
                sheet.row(
                    "problem",
                    format!("{}: {}", problem.code, problem.message),
                    Role::Problem,
                );
            }
            if runner.conductor_available {
                sheet.row("conductor", "available", Role::Conductor);
            } else if let Some(reason) = &runner.conductor_unavailable_reason {
                sheet.row("conductor", format!("unavailable: {reason}"), Role::Done);
            }
            if let Some(unavailable) = &runner.default_harness_unavailable {
                sheet.row(
                    "harness",
                    format!(
                        "{} unavailable: {}",
                        unavailable.harness, unavailable.reason
                    ),
                    Role::Attention,
                );
            }
        }
        None => sheet.row("status", "the runner has not reported yet", Role::Done),
    }

    sheet.heading("Controller");
    match &task.controller {
        Some(controller) => {
            let live = controller.freshness == Freshness::Live;
            sheet.row("controller", controller.controller_id.clone(), Role::Calm);
            sheet.row(
                "state",
                if live { "online" } else { "offline" },
                if live { Role::Calm } else { Role::Attention },
            );
            let heartbeat = controller
                .last_heartbeat_at
                .map_or_else(|| "never".to_string(), |at| ago(task, at));
            sheet.row("heartbeat", heartbeat, Role::Done);
            sheet.row(
                "lease epoch",
                controller.lease_epoch.to_string(),
                Role::Done,
            );
        }
        None => sheet.row("controller", "none holds the lease", Role::Attention),
    }
    sheet.lines
}

/// Draws the tab.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    styles: &Styles,
    info: &mut Info,
    task: &TaskSummary,
    stale: bool,
) {
    let mut lines = lines(task, styles, stale);
    lines.extend(info.attempt_lines(styles, stale));
    info.height = usize::from(area.height).max(1);
    info.top = info.top.min(lines.len().saturating_sub(info.height));
    let shown: Vec<Line> = lines.into_iter().skip(info.top).take(info.height).collect();
    frame.render_widget(Paragraph::new(shown), area);
}

impl TaskApp {
    /// Starts the read of the blocked egress attempts of `task_id` when they
    /// are due.
    pub(in crate::tui::task_app) fn start_egress_attempts_read(&mut self, task_id: &str) {
        if !self
            .detail
            .view_mut(task_id)
            .info
            .attempts_due(Instant::now())
        {
            return;
        }
        let Ok(task) = narsor_protocol::identifier::TaskId::parse(task_id) else {
            return;
        };
        let client = self.client.clone();
        let id = task_id.to_string();
        self.background.start(
            JobKey::Detail(id.clone(), DetailJob::EgressAttempts),
            async move {
                let read = client.control_task_egress_attempts(Some(&task)).await;
                Outcome::new(move |app: &mut TaskApp| app.on_egress_attempts_read(&id, read))
            },
        );
    }

    fn on_egress_attempts_read(
        &mut self,
        task_id: &str,
        read: Result<EgressAttemptsView, ClientError>,
    ) {
        if !self
            .list
            .tasks()
            .iter()
            .any(|task| task.task_id.as_str() == task_id)
        {
            return;
        }
        let read = self
            .settle("Info, blocked egress", task_id, read)
            .map(|view| view.records);
        self.detail.view_mut(task_id).info.set_attempts(read);
    }
}

/// Whether the task holds a slot, and what that means for the
/// state it is in.
fn slot_text(task: &TaskSummary) -> &'static str {
    if task.state == TaskState::Queued && task.runner.is_some() {
        "queued after the resume — gets a slot first"
    } else if without_slot(task) {
        "no slot — an answer or a resume brings the task back"
    } else if task.holds_slot {
        "held"
    } else {
        "none"
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use narsor_protocol::controller::{EgressAttemptKind, EgressAttemptView};
    use narsor_protocol::identifier::TaskId;

    use super::*;

    #[test]
    fn the_info_tab_lists_blocked_attempts_of_the_task_with_their_count() {
        let at = Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
        let mut info = Info::default();
        info.set_attempts(Ok(vec![EgressAttemptView {
            task: TaskId::parse("task-1").unwrap(),
            target: "other.example.com".to_string(),
            port: 443,
            kind: EgressAttemptKind::Tls,
            count: 3,
            first_at: at,
            last_at: at,
        }]));

        let text: Vec<String> = info
            .attempt_lines(&Styles::new(true), false)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect();

        assert_eq!(text[1], "Blocked egress", "{text:?}");
        assert!(
            text.iter().any(|line| line.contains("tls")
                && line.contains("other.example.com:443")
                && line.contains("3×")),
            "{text:?}"
        );
    }
}
