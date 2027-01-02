//! The text `narsor task …` prints about a task: badges, ages, the detail
//! block, the conversation summary and the outcome of an owner command.
//!
//! Pure functions of what the control plane returned; the commands in
//! [`super::remote`] decide what to print and these decide how it reads.
//! Everything the control plane only *observed* carries the age of the
//! observation and whether its source still vouches for it ([`Freshness`]): a
//! disconnected controller or an unreachable runner turns the line stale, it
//! does not turn the task into some other state (R14).

use chrono::{DateTime, Utc};

use serde::Serialize;

use crate::api::{ClientError, HarnessSelectionSnapshot};
use crate::controller_protocol::{
    ConversationResponse, ConversationUnavailableReason, ExecutionEventsSource, Freshness,
    OwnerCommandResponse, QueueView, TaskSummary, TimelineResponse, CONVERSATION_RECORD_UNREADABLE,
    CONVERSATION_RECORD_UNREADABLE_PREFIX,
};
use crate::domain::{without_unsafe_chars, without_unsafe_chars_json};
use crate::task_usage_text::{self, step_cells};
use crate::tui::task_app::list::{attention_of, Attention};
use narsor_protocol::api::{Position, PositionStatus};
use narsor_protocol::controller::{newer_of_contact, PendingInputRefView};
use narsor_protocol::controller::{
    AttentionItem, AttentionKind, ConversationAttemptSummary, EnvironmentDiff,
    EnvironmentRefreshResult, GateAutomationPhase, GateHookView, InputStatus, NamedChanges,
    OperatorCommand, OwnerCommand, PauseReason, QueueReason, RunnerState, SlotReleaseReason,
    TaskEvent, TaskEventKind, TaskState,
};
use narsor_protocol::controller::{
    ResourcePart, TaskOutcomeKind, TaskOutcomeView, TerminalStatusView,
};
use narsor_protocol::display::{
    exhaustion_loss, loss_state, loss_termination, task_provisioning_guidance, termination_summary,
    LossState, WorkspaceHeader,
};

/// Soft cap on the raw bytes of one relayed conversation page.
pub const PAGE_BYTE_BUDGET: u64 = 64 * 1024;

/// How a line should look; the views map it to colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Plain text.
    Normal,
    /// Secondary detail.
    Muted,
    /// Progressing as it should.
    Good,
    /// Needs a look, but nothing failed.
    Warning,
    /// Cannot proceed without the owner.
    Error,
}

/// One line of text with its tone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToneLine {
    /// What is shown.
    pub text: String,
    /// How it looks.
    pub tone: Tone,
}

impl ToneLine {
    /// Everything a line shows may come from a runner or an agent, so the
    /// characters a terminal would act on (escape sequences, bidi
    /// overrides, line breaks) never get into it.
    pub(super) fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: without_unsafe_chars(&text.into()),
            tone,
        }
    }
}

// ---------------------------------------------------------------------------
// Pure presentation
// ---------------------------------------------------------------------------

/// A runner state as people read it.
pub fn runner_state_name(runner_state: RunnerState) -> &'static str {
    match runner_state {
        RunnerState::Queued => "queued",
        RunnerState::Provisioning => "provisioning",
        RunnerState::Running => "running",
        RunnerState::PauseRequested => "pausing",
        RunnerState::Stopped => "paused",
        RunnerState::Interrupted => "interrupted",
        RunnerState::Unknown => "unknown",
        RunnerState::Archiving => "archiving",
        RunnerState::Archived => "archived",
    }
}

/// A [`TaskState`] as people read it: the one word every list, header and
/// detail uses for what the owner sees.
pub fn task_state_name(state: TaskState) -> &'static str {
    match state {
        TaskState::Queued => "queued",
        TaskState::Running => "running",
        TaskState::HumanNeeded => "awaiting input",
        TaskState::Paused => "paused",
        TaskState::Finished => "done",
        TaskState::Error => "failed",
        TaskState::Archived => "archived",
        TaskState::Unrecognized => "unknown",
    }
}

/// The tone of a [`TaskState`] on its own.
pub fn task_state_tone(state: TaskState) -> Tone {
    match state {
        TaskState::Running => Tone::Good,
        TaskState::Queued | TaskState::Paused | TaskState::Finished => Tone::Normal,
        TaskState::HumanNeeded => Tone::Warning,
        TaskState::Error => Tone::Error,
        TaskState::Archived | TaskState::Unrecognized => Tone::Muted,
    }
}

/// Whether the task is in a state that does not need a slot to be in and
/// holds none: the owner sees "no slot" next to it. A task that is pausing
/// still holds its slot, so it has no such note.
pub fn without_slot(task: &TaskSummary) -> bool {
    !task.holds_slot
        && matches!(
            task.state,
            TaskState::Finished | TaskState::HumanNeeded | TaskState::Error | TaskState::Paused
        )
}

/// The short badge of a queued task's scheduler verdict (U10).
pub fn queue_badge(queue: &QueueView) -> ToneLine {
    match &queue.reason {
        QueueReason::Admitted => ToneLine::new("starting…", Tone::Good),
        QueueReason::WaitingForCapacity { running, limit, .. } => ToneLine::new(
            format!("waiting for slot · {running}/{limit}"),
            Tone::Normal,
        ),
        QueueReason::ControllerOffline => ToneLine::new("controller offline", Tone::Warning),
        QueueReason::CatalogueMissing => ToneLine::new("no approved catalogue", Tone::Warning),
        QueueReason::TaskImageMissing => ToneLine::new("no task image", Tone::Warning),
        QueueReason::DockerNotAnswering => {
            ToneLine::new("Docker on the controller does not answer", Tone::Warning)
        }
        QueueReason::BackendUnknown { detail } => {
            ToneLine::new(format!("backend unknown: {detail}"), Tone::Error)
        }
        QueueReason::Unrecognized => ToneLine::new("waiting", Tone::Normal),
    }
}

/// `at` as an age relative to `now`: `12s`, `3m`, `2h`, `4d`.
pub fn age(now: DateTime<Utc>, at: DateTime<Utc>) -> String {
    short_age((now - at).num_seconds())
}

/// `45s`, `4m`, `3h`, `2d`: `seconds` in the largest whole unit (a negative
/// span reads as zero).
pub fn short_age(seconds: i64) -> String {
    let seconds = seconds.max(0);
    match seconds {
        0..=59 => format!("{seconds}s"),
        60..=3599 => format!("{}m", seconds / 60),
        3600..=86_399 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

/// Activity time for the task list: `<1m`, `12m`, `2h 10m` or `3d`.
pub fn activity_age(seconds: i64) -> String {
    let seconds = seconds.max(0);
    match seconds {
        0..=59 => "<1m".to_string(),
        60..=3_599 => format!("{}m", seconds / 60),
        3_600..=86_399 => {
            let hours = seconds / 3_600;
            let minutes = (seconds % 3_600) / 60;
            if minutes == 0 {
                format!("{hours}h")
            } else {
                format!("{hours}h {minutes}m")
            }
        }
        _ => format!("{}d", seconds / 86_400),
    }
}

/// How old a record is, in the coarse steps people read its age in: under
/// a minute it is "just now", then whole minutes, hours and days. The TUI
/// and the CLI word the same bucket in their own language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordAge {
    /// Less than a minute.
    JustNow,
    /// Whole minutes, under an hour.
    Minutes(i64),
    /// Whole hours, under a day.
    Hours(i64),
    /// Whole days.
    Days(i64),
}

impl RecordAge {
    /// The bucket of a record written `seconds` ago (a negative span — a
    /// clock behind the writer's — reads as just now).
    pub fn of_seconds(seconds: i64) -> Self {
        match seconds.max(0) {
            0..=59 => Self::JustNow,
            seconds @ 60..=3599 => Self::Minutes(seconds / 60),
            seconds @ 3600..=86_399 => Self::Hours(seconds / 3600),
            seconds => Self::Days(seconds / 86_400),
        }
    }

    /// The bucket of a record written `at`, seen `now`.
    pub fn between(now: DateTime<Utc>, at: DateTime<Utc>) -> Self {
        Self::of_seconds((now - at).num_seconds())
    }

    /// The age in English: `just now`, `5 min`, `3 h`, `2 d`.
    pub fn words(self) -> String {
        match self {
            Self::JustNow => "just now".to_string(),
            Self::Minutes(minutes) => format!("{minutes} min"),
            Self::Hours(hours) => format!("{hours} h"),
            Self::Days(days) => format!("{days} d"),
        }
    }
}

/// Where a conversation was read from, as the first words of its summary
/// or page: `Conversation live` from the runner, `Conversation from record,
/// 5 min old` from the task's storage (without the age when the record
/// holds no entry yet).
pub fn conversation_origin(
    now: DateTime<Utc>,
    source: ExecutionEventsSource,
    recorded_at: Option<DateTime<Utc>>,
) -> String {
    match (source, recorded_at.map(|at| RecordAge::between(now, at))) {
        (ExecutionEventsSource::Runner, _) => "Conversation live".to_string(),
        (ExecutionEventsSource::Storage, None) => "Conversation from record".to_string(),
        (ExecutionEventsSource::Storage, Some(RecordAge::JustNow)) => {
            "Conversation from record, written just now".to_string()
        }
        (ExecutionEventsSource::Storage, Some(age)) => {
            format!("Conversation from record, {} old", age.words())
        }
    }
}

/// What went wrong reading the task's own conversation record, when that is
/// why the control plane refused a page; `None` for any other failure.
pub fn record_unreadable_detail(error: &ClientError) -> Option<String> {
    match error {
        ClientError::Refused { code, message } if code == CONVERSATION_RECORD_UNREADABLE => {
            let detail = message
                .strip_prefix(CONVERSATION_RECORD_UNREADABLE_PREFIX)
                .unwrap_or(message);
            Some(without_unsafe_chars(detail))
        }
        _ => None,
    }
}

/// The one-line status of a task in the list: its state, then the most
/// useful detail — the queue verdict, a runner problem, a missing slot, or
/// staleness.
pub fn status_badge(task: &TaskSummary) -> ToneLine {
    let state = task_state_name(task.state);
    let tone = task_state_tone(task.state);
    if task.state == TaskState::Queued {
        if let Some(queue) = &task.queue {
            let badge = queue_badge(queue);
            return ToneLine::new(format!("{state} · {}", badge.text), badge.tone);
        }
    }
    if let Some(runner) = &task.runner {
        if let Some(problem) = &runner.problem {
            return ToneLine::new(format!("{state} · {}", problem.code), Tone::Error);
        }
        if runner.freshness == Freshness::Stale && is_live(task) {
            return ToneLine::new(
                format!(
                    "{state} · stale ({} ago)",
                    age(
                        task.as_of,
                        runner.last_contact_at.unwrap_or(runner.received_at)
                    )
                ),
                Tone::Warning,
            );
        }
    }
    if without_slot(task) {
        return ToneLine::new(format!("{state} · no slot"), tone);
    }
    ToneLine::new(state, tone)
}

/// One row of `narsor task list`: id, the attention mark (`?` asks,
/// `!` is wrong), the status and the title, or else the task id, and for an
/// archived task how it ended ([`outcome_label`]). The place in the queue is
/// not shown: the order of the rows, which the server sets, is the queue.
pub fn list_line(task: &TaskSummary) -> String {
    let title = display_title(task);
    let title = if title.is_empty() {
        String::new()
    } else {
        format!(" — {title}")
    };
    let outcome = task
        .archived_run
        .as_ref()
        .map(|run| format!(" · {}", outcome_label(run.outcome.as_ref())))
        .unwrap_or_default();
    without_unsafe_chars(&format!(
        "{:<28} {} {}{title}{outcome}",
        task.task_id,
        attention_of(task).glyph(),
        status_badge(task).text
    ))
}

/// How an archived task ended: the status of the terminal state it ended
/// in, `ended` for a terminal state without a declared status, `stopped`,
/// `error`, `in <state>` (`unfinished` without a state) for a task archived
/// before it ended, and `unknown` when the server recorded none or sent one
/// this client does not know. ` (forced)` follows for a forced archive.
pub fn outcome_label(outcome: Option<&TaskOutcomeView>) -> String {
    let Some(outcome) = outcome else {
        return "unknown".to_string();
    };
    let text = match (outcome.kind, outcome.status, outcome.state.as_deref()) {
        (TaskOutcomeKind::Terminal, Some(TerminalStatusView::Completed), _) => "completed".into(),
        (TaskOutcomeKind::Terminal, Some(TerminalStatusView::Failed), _) => "failed".into(),
        (TaskOutcomeKind::Terminal, Some(TerminalStatusView::Cancelled), _) => "cancelled".into(),
        (TaskOutcomeKind::Stopped, _, _) => "stopped".into(),
        (TaskOutcomeKind::Error, _, _) => "error".into(),
        (TaskOutcomeKind::Terminal, None, _) => "ended".into(),
        (TaskOutcomeKind::Unfinished, _, Some(state)) => format!("in {state}"),
        (TaskOutcomeKind::Unfinished, _, None) => "unfinished".into(),
        _ => "unknown".into(),
    };
    if outcome.forced {
        format!("{text} (forced)")
    } else {
        text
    }
}

/// The question `narsor task archive --force` asks before it sends: which
/// task, and what is lost for good.
pub fn force_archive_question(task: &TaskSummary) -> String {
    let title = safe_title(task)
        .map(|title| format!(" ({title})"))
        .unwrap_or_default();
    without_unsafe_chars(&format!(
        "Archive task {}{title} by force? Its workload and storage are deleted and cannot be \
         restored. The gate's out scripts will not run. [y/N] ",
        task.task_id
    ))
}

/// What `narsor task archive --force` reports when the controller has not
/// confirmed the deletion in time: the parts the controller says remain,
/// each with its removal command, its last report, whether a controller is
/// there at all, and how to wait again.
pub fn archiving_report_lines(task: &TaskSummary) -> Vec<String> {
    let id = &task.task_id;
    let mut lines = vec![format!(
        "Task {id} is still archiving: the controller has not confirmed that its workload and \
         storage are deleted."
    )];
    let summary = task
        .observation
        .as_ref()
        .map(|observation| &observation.summary);
    let remaining = summary
        .map(|summary| summary.remaining.as_slice())
        .unwrap_or_default();
    if remaining.is_empty() {
        lines.push("The controller has not reported what remains.".into());
    } else {
        lines.push("What remains:".into());
        for part in remaining {
            let kind = match part.part {
                ResourcePart::Workload => "workload",
                ResourcePart::Storage => "storage",
                ResourcePart::Reader => "reader",
                ResourcePart::Unrecognized => "other",
            };
            lines.push(format!("  {kind}: {}", part.name));
            if let Some(removal) = &part.removal {
                lines.push(format!("    remove by hand: {removal}"));
            }
        }
    }
    if let Some(detail) = summary.and_then(|summary| summary.detail.as_deref()) {
        lines.push(format!("Last controller report: {detail}"));
    }
    match &task.controller {
        Some(controller) if controller.freshness == Freshness::Live => {}
        Some(controller) => lines.push(format!(
            "The controller {} has not reported since {}: nothing deletes the task's resources \
             until it is back.",
            controller.controller_id,
            controller
                .last_heartbeat_at
                .map(|at| format!("{} ago", age(task.as_of, at)))
                .unwrap_or_else(|| "it started".into())
        )),
        None => lines.push(
            "No controller holds the lease: nothing deletes the task's resources until one does."
                .into(),
        ),
    }
    if !remaining.is_empty() {
        lines.push(
            "Run the commands where you have access to the backend (on a shared cluster, give \
             them to its administrator)."
                .into(),
        );
    }
    lines.push(format!(
        "The task holds its slot until the controller confirms. Run `narsor-cli task archive \
         {id} --force` again to wait for it."
    ));
    lines
        .into_iter()
        .map(|line| without_unsafe_chars(&line))
        .collect()
}

/// The task's own title made safe to print; `None` when it has none.
fn safe_title(task: &TaskSummary) -> Option<String> {
    let title = without_unsafe_chars(task.title.as_deref().unwrap_or_default().trim());
    (!title.is_empty()).then_some(title)
}

/// The task's own title made safe to print; the task id when it has none.
fn display_title(task: &TaskSummary) -> String {
    safe_title(task).unwrap_or_else(|| task.task_id.to_string())
}

/// What a kind of waiting is called.
pub fn attention_kind_name(kind: AttentionKind) -> &'static str {
    match kind {
        AttentionKind::Question => "question",
        AttentionKind::Approval => "approval",
        AttentionKind::Problem => "problem",
        AttentionKind::EntryLimit => "entry limit",
        AttentionKind::FailedStep => "failed step",
        AttentionKind::ConductorProposal => "conductor proposal",
        AttentionKind::ProvisioningFailed => "provisioning failed",
        AttentionKind::Unrecognized => "unsupported wait",
    }
}

/// The title of the task, when it has one, and a line for each workspace:
/// its repository, branch, changed lines and pull request.
pub fn header_lines(task: &TaskSummary) -> Vec<ToneLine> {
    let title =
        safe_title(task).map(|title| ToneLine::new(format!("Title      {title}"), Tone::Normal));
    // A runner reports its own workspaces: they are cleaned (and a URL that
    // is not `http(s)` dropped) before anything is printed.
    let workspaces = task
        .workspaces
        .iter()
        .map(|workspace| workspace_line(&workspace.clone().sanitized()));
    title.into_iter().chain(workspaces).collect()
}

/// `Workspace  code  orders-api  feat/x → main  +120 −34  PR #42 <url>`; the
/// parts the workspace does not have are left out.
fn workspace_line(workspace: &WorkspaceHeader) -> ToneLine {
    let mut parts = vec![workspace.name.clone(), workspace.repo.clone()];
    match (
        workspace.branch.as_deref(),
        workspace.base_branch.as_deref(),
    ) {
        (Some(branch), Some(base)) if branch != base => parts.push(format!("{branch} → {base}")),
        (Some(name), _) | (None, Some(name)) => parts.push(name.to_string()),
        (None, None) => {}
    }
    if workspace.added.is_some() || workspace.removed.is_some() {
        parts.push(format!(
            "+{} −{}",
            workspace.added.unwrap_or(0),
            workspace.removed.unwrap_or(0)
        ));
    }
    let label = workspace.pr_label();
    match (&label.number, &label.url) {
        (_, Some(url)) => parts.push(format!("{} <{url}>", label.text())),
        (Some(_), None) => parts.push(label.text()),
        (None, None) => {}
    }
    ToneLine::new(format!("Workspace  {}", parts.join("  ")), Tone::Normal)
}

/// What the task waits on its owner for, oldest first: the kind, the state
/// it concerns, since when, and the id an answer names (`--waiting-id`).
pub fn attention_lines(task: &TaskSummary) -> Vec<ToneLine> {
    task.attention
        .iter()
        .map(|item| {
            let tone = match attention_glyph(item.kind) {
                '?' => Tone::Warning,
                _ => Tone::Error,
            };
            let state = item
                .state_id
                .as_deref()
                .map(|state| format!(" in '{state}'"))
                .unwrap_or_default();
            ToneLine::new(
                format!(
                    "Waiting    {} {}{state} for {} (id {})",
                    attention_glyph(item.kind),
                    attention_kind_name(item.kind),
                    age(task.as_of, item.since),
                    item.waiting_id
                ),
                tone,
            )
        })
        .collect()
}

/// What a failed provisioning means and what to do next, from the cause
/// the backend named, with its own message as the detail (#308). Empty for
/// a task whose provisioning did not fail.
/// How the removed workload of an interrupted task ended: the exit code and
/// reason, then the last lines the runner wrote (#325).
pub fn termination_lines(task: &TaskSummary) -> Vec<ToneLine> {
    let Some(termination) = loss_termination(task.runner_state, &task.resume) else {
        return Vec::new();
    };
    let mut lines = vec![ToneLine::new(
        format!("Ended      {}", termination_summary(termination)),
        Tone::Error,
    )];
    let last = narsor_protocol::display::termination_lines(termination);
    if !last.is_empty() {
        lines.push(ToneLine::new("Last lines", Tone::Muted));
        lines.extend(
            last.into_iter()
                .map(|line| ToneLine::new(format!("  {line}"), Tone::Muted)),
        );
    }
    lines
}

pub fn provisioning_lines(task: &TaskSummary) -> Vec<ToneLine> {
    let failed = task
        .attention
        .iter()
        .any(|item| item.kind == AttentionKind::ProvisioningFailed);
    if !failed {
        return Vec::new();
    }
    let mut lines = Vec::new();
    if let Some(guidance) = task_provisioning_guidance(task) {
        lines.push(ToneLine::new(
            format!("Cause      {}", guidance.explanation),
            Tone::Error,
        ));
        lines.push(ToneLine::new(
            format!("Next step  {}", guidance.next_step),
            Tone::Warning,
        ));
    }
    if let Some(detail) = task
        .observation
        .as_ref()
        .and_then(|observed| observed.summary.detail.as_deref())
    {
        lines.push(ToneLine::new(
            format!("Detail     {}", without_unsafe_chars(detail)),
            Tone::Muted,
        ));
    }
    lines
}

fn attention_glyph(kind: AttentionKind) -> char {
    match kind {
        AttentionKind::Question | AttentionKind::Approval | AttentionKind::ConductorProposal => '?',
        AttentionKind::Problem | AttentionKind::FailedStep | AttentionKind::ProvisioningFailed => {
            '!'
        }
        AttentionKind::EntryLimit => '?',
        AttentionKind::Unrecognized => '?',
    }
}

/// The next task after `current` that waits on its owner, wrapping round
/// the list (the TUI's `Space`); `None` when no other task waits.
pub fn next_waiting<'a>(tasks: &'a [TaskSummary], current: &str) -> Option<&'a TaskSummary> {
    let start = tasks
        .iter()
        .position(|task| task.task_id.as_str() == current)
        .map_or(0, |index| index + 1);
    (0..tasks.len())
        .map(|offset| &tasks[(start + offset) % tasks.len()])
        .find(|task| task.task_id.as_str() != current && attention_of(task) != Attention::None)
}

/// The ids an owner answer can name: what the task waits on, as `kind id`.
pub fn waiting_summary(attention: &[AttentionItem]) -> String {
    if attention.is_empty() {
        return "nothing".to_string();
    }
    attention
        .iter()
        .map(|item| format!("{} {}", attention_kind_name(item.kind), item.waiting_id))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `value` as pretty JSON for a machine to read. Strings the runner or an
/// agent wrote are cleaned of what a terminal would act on (bidi marks,
/// zero-width characters); serde escapes the control characters.
pub fn safe_json<T: Serialize>(value: &T) -> Result<String, serde_json::Error> {
    let mut value = serde_json::to_value(value)?;
    without_unsafe_chars_json(&mut value);
    serde_json::to_string_pretty(&value)
}

/// `value` as the output of a `--json` command: [`safe_json`] with a final
/// newline, or the failure to print.
pub(crate) fn safe_json_output<T: Serialize>(value: &T) -> super::commands::Result<String> {
    safe_json(value)
        .map(|json| format!("{json}\n"))
        .map_err(|error| {
            super::commands::CliError::failure(format!("Could not write JSON: {error}"))
        })
}

/// Whether a runner that holds a slot is expected to report.
fn is_live(task: &TaskSummary) -> bool {
    task.holds_slot
        && task.runner_state != RunnerState::Stopped
        && matches!(task.state, TaskState::Running | TaskState::Paused)
}

/// Why the control plane paused the task, in words: `usage limit of claude-code
/// — resumes at 14:30`, in the local time of this machine. `None` for a pause
/// by the owner and for a reason this version does not know, which read as a
/// plain pause.
pub fn pause_reason_text(task: &TaskSummary) -> Option<String> {
    match task.pause_reason.as_ref()? {
        PauseReason::UsageLimit {
            harness,
            resumes_at,
        } => Some(format!(
            "usage limit of {} — resumes at {}",
            without_unsafe_chars(harness),
            local_clock(*resumes_at)
        )),
        PauseReason::Unrecognized => None,
    }
}

/// [`pause_reason_text`] short enough for a row of the narrow task list:
/// `usage limit · 14:30`.
pub fn pause_reason_label(task: &TaskSummary) -> Option<String> {
    match task.pause_reason.as_ref()? {
        PauseReason::UsageLimit { resumes_at, .. } => {
            Some(format!("usage limit · {}", local_clock(*resumes_at)))
        }
        PauseReason::Unrecognized => None,
    }
}

fn local_clock(at: DateTime<Utc>) -> String {
    at.with_timezone(&chrono::Local).format("%H:%M").to_string()
}

/// What the owner can do about the task now, in words.
pub fn state_hint(task: &TaskSummary) -> Option<ToneLine> {
    if let Some(hint) = gate_hint(task) {
        return Some(hint);
    }
    if task.state == TaskState::Paused {
        if let Some(reason) = pause_reason_text(task) {
            return Some(ToneLine::new(
                format!("{reason}; the task resumes by itself"),
                Tone::Normal,
            ));
        }
    }
    let hint = match task.state {
        TaskState::Queued => {
            let queue = task.queue.as_ref()?;
            let tone = queue_badge(queue).tone;
            return Some(ToneLine::new(queue.message.clone(), tone));
        }
        TaskState::Running => {
            // A lost workload that the policy still tries to resume looks
            // like work to the owner, and says what it waits for.
            if task.runner_state != RunnerState::Interrupted {
                return None;
            }
            interrupted_hint(task)
        }
        TaskState::HumanNeeded if task.holds_slot => ToneLine::new(
            "the task waits for your answer",
            Tone::Warning,
        ),
        TaskState::HumanNeeded => ToneLine::new(
            "the task waits for your answer and holds no slot; answering resumes it, and it \
             queues first when every slot is taken",
            Tone::Warning,
        ),
        // Lost while pausing: no attempt is planned, the owner decides.
        TaskState::Paused if task.runner_state == RunnerState::Interrupted => {
            interrupted_hint(task)
        }
        TaskState::Paused if task.runner_state == RunnerState::Stopped && task.holds_slot => {
            ToneLine::new(
                "stopped at a safe point; the slot is held until the wait ends — resume (u), \
                 release the slot or archive (a)",
                Tone::Normal,
            )
        }
        TaskState::Paused if task.holds_slot => ToneLine::new(
            "pausing: waiting for the runner to reach a safe point",
            Tone::Normal,
        ),
        TaskState::Paused => ToneLine::new(
            "paused at a safe point; storage is kept and no slot is held — resume (u) or archive (a)",
            Tone::Normal,
        ),
        TaskState::Finished if task.holds_slot => ToneLine::new(
            "the work ended; the slot is freed shortly — archive (a)",
            Tone::Normal,
        ),
        TaskState::Finished => ToneLine::new(
            "the work ended; no slot is held — resume (u) or archive (a)",
            Tone::Normal,
        ),
        TaskState::Error if loss_state(task.runner_state, &task.resume).is_some() => {
            interrupted_hint(task)
        }
        TaskState::Error => ToneLine::new(
            "the task ended with an error; start afresh (s), resume (u) or archive (a)",
            Tone::Error,
        ),
        TaskState::Archived => ToneLine::new(
            "archived: the workload and its storage were deleted",
            Tone::Muted,
        ),
        TaskState::Unrecognized => return None,
    };
    Some(hint)
}

/// What the gate's entry or exit scripts mean for the owner, while they
/// hold the gate of a task that still waits there (running, or waiting
/// for an answer, not interrupted): an entry script failed for good, or an
/// exit is held. A task that ended, paused or lost its workload gets the
/// hint of its state, unless an ordered exit waits for its resume.
fn gate_hint(task: &TaskSummary) -> Option<ToneLine> {
    if let Some(exit) = task
        .ordered_exit
        .as_ref()
        .filter(|exit| exit.waits_for_resume)
    {
        let exit = match exit.choice.as_deref() {
            Some(choice) => format!("the exit {}", without_unsafe_chars(choice)),
            None => "the restart of the step".to_string(),
        };
        return Some(ToneLine::new(
            format!(
                "stopped at the gate: {exit} waits — resume (u) carries it out, another exit \
                 replaces it"
            ),
            Tone::Normal,
        ));
    }
    let waits = matches!(task.state, TaskState::Running | TaskState::HumanNeeded)
        && task.runner_state != RunnerState::Interrupted;
    if !waits {
        return None;
    }
    match task.gate_automation.as_ref()?.phase {
        GateAutomationPhase::EntryFailed => Some(ToneLine::new(
            "the entry script failed: answer the gate or restart the step (narsor-cli task \
             restart-step)",
            Tone::Error,
        )),
        GateAutomationPhase::Exiting => Some(ToneLine::new(
            "the exit is held while the exit scripts run; it reaches the runner once they end",
            Tone::Normal,
        )),
        _ => None,
    }
}

/// What the gate views say while the owner's stop holds the task: no script
/// of the gate runs.
pub const OWNER_STOP_GATE: &str =
    "stopped by the owner — the scripts wait until a person continues the task";

/// Longest error excerpt a gate script line shows, in characters.
const GATE_ERROR_EXCERPT: usize = 120;

/// Where the entry (`in`) and exit (`out`) scripts of the task's watched
/// gate stand: the phase, one line per script (status, attempts, the last
/// error, the next attempt) and the held exit. Empty without them.
pub fn gate_lines(task: &TaskSummary) -> Vec<ToneLine> {
    let Some(gate) = &task.gate_automation else {
        return Vec::new();
    };
    let (phase, tone) = match gate.phase {
        GateAutomationPhase::Entering | GateAutomationPhase::Exiting
            if task.held_by_owner_stop() =>
        {
            (OWNER_STOP_GATE, Tone::Normal)
        }
        GateAutomationPhase::Entering => ("waiting for the entry scripts", Tone::Normal),
        GateAutomationPhase::Ready => ("ready", Tone::Good),
        GateAutomationPhase::EntryFailed => ("entry failed", Tone::Error),
        GateAutomationPhase::Exiting => ("exiting", Tone::Normal),
        GateAutomationPhase::Released => ("exit scripts ended", Tone::Good),
        GateAutomationPhase::Unrecognized => ("unknown", Tone::Muted),
    };
    let mut lines = vec![ToneLine::new(
        format!("Gate       scripts of queue {}: {phase}", gate.queue),
        tone,
    )];
    if let Some(problem) = &gate.problem {
        lines.push(ToneLine::new(
            format!(
                "  automation scripts waiting: {}",
                without_unsafe_chars(problem)
            ),
            Tone::Error,
        ));
    }
    for hook in &gate.hooks {
        lines.push(gate_hook_line(hook, task.as_of));
    }
    if let Some(exit) = &gate.exit {
        let choice = exit.choice.as_deref().unwrap_or("an exit");
        let held = if gate.phase == GateAutomationPhase::Exiting {
            "exit held"
        } else {
            "exit"
        };
        let waits = if exit.waits_for_resume {
            ", waits for the resume of the task"
        } else {
            ""
        };
        lines.push(ToneLine::new(
            format!("  {held}: {choice} by {}{waits}", exit.author),
            Tone::Normal,
        ));
    }
    lines
}

fn gate_hook_line(hook: &GateHookView, now: DateTime<Utc>) -> ToneLine {
    let mut text = format!(
        "  {:<3} {}: {}, attempt {} of {}",
        hook.hook, hook.automation, hook.status, hook.attempts, hook.max_attempts
    );
    if let Some(error) = &hook.last_error {
        let line = error.split_whitespace().collect::<Vec<_>>().join(" ");
        let excerpt: String = line.chars().take(GATE_ERROR_EXCERPT).collect();
        text.push_str(&format!(" · {excerpt}"));
    }
    let retry_at = (hook.status == "pending")
        .then(|| hook.log.last().and_then(|entry| entry.retry_at))
        .flatten();
    if let Some(retry_at) = retry_at {
        let seconds = (retry_at - now).num_seconds().max(0);
        text.push_str(&format!(" · next attempt in {}", short_age(seconds)));
    }
    if let Some(file) = &hook.waiting_for {
        text.push_str(&format!(
            " · waits for the catalogue file {file}: an operator fixes or removes it, or restart \
             the step"
        ));
    }
    let tone = match hook.status.as_str() {
        "failed" => Tone::Error,
        "pending" if hook.last_error.is_some() || hook.waiting_for.is_some() => Tone::Warning,
        _ => Tone::Normal,
    };
    ToneLine::new(text, tone)
}

/// What an interrupted task waits for — the automatic resume or its owner —
/// as the TUI tells it ([`loss_state`]).
fn interrupted_hint(task: &TaskSummary) -> ToneLine {
    const OWNER_CHOICES: &str =
        "it still holds its slot — resume (u), start afresh (s) or archive (a)";
    match loss_state(task.runner_state, &task.resume) {
        Some(LossState::AutoResume { attempt, limit }) => ToneLine::new(
            format!(
                "the workload was lost; it is resumed automatically (attempt {attempt}/{limit}) \
                 — or start afresh (s) or archive (a)"
            ),
            Tone::Warning,
        ),
        Some(LossState::Exhausted(reason)) => {
            ToneLine::new(format!("{reason}; {OWNER_CHOICES}"), Tone::Error)
        }
        Some(LossState::LostWhilePausing) => ToneLine::new(
            format!("the workload was lost while pausing and waits for you; {OWNER_CHOICES}"),
            Tone::Error,
        ),
        None => ToneLine::new(
            format!("the workload was lost; {OWNER_CHOICES}"),
            Tone::Error,
        ),
    }
}

/// The input request the runner waits on, unless the owner already
/// answered it (an answer queued, delivered or consumed for that request).
pub fn awaiting_input(task: &TaskSummary) -> Option<&PendingInputRefView> {
    if matches!(task.state, TaskState::Archived | TaskState::Finished) {
        return None;
    }
    let pending = task.runner.as_ref()?.pending_input.as_ref()?;
    let answered = task.inputs.iter().any(|input| {
        input.pending_input_id == pending.id
            && matches!(
                input.status,
                InputStatus::Queued | InputStatus::Delivered | InputStatus::Consumed
            )
    });
    (!answered).then_some(pending)
}

/// Every detail line of a task: identity, observations with their age,
/// inputs, timeline summary and conversation availability.
pub fn detail_lines(
    task: &TaskSummary,
    timeline: Option<&TimelineResponse>,
    conversation: Option<&ConversationResponse>,
) -> Vec<ToneLine> {
    let now = task.as_of;
    let mut lines = vec![
        ToneLine::new(format!("Task       {}", task.task_id), Tone::Normal),
        ToneLine::new(
            format!(
                "State      {}{} (generation {})",
                task_state_name(task.state),
                if without_slot(task) {
                    " · no slot"
                } else if task.holds_slot {
                    " · slot held"
                } else {
                    ""
                },
                task.generation
            ),
            task_state_tone(task.state),
        ),
        ToneLine::new(
            format!("Workflow   {} v{}", task.workflow_id, task.workflow_version),
            Tone::Normal,
        ),
    ];
    if let Some(run) = &task.archived_run {
        lines.push(ToneLine::new(
            format!("Outcome    {}", outcome_label(run.outcome.as_ref())),
            Tone::Normal,
        ));
    }
    lines.splice(1..1, header_lines(task));
    if let Some(hint) = state_hint(task) {
        lines.push(hint);
    }
    lines.extend(attention_lines(task));
    lines.extend(provisioning_lines(task));
    lines.extend(termination_lines(task));
    lines.extend(gate_lines(task));

    match &task.controller {
        Some(controller) if controller.freshness == Freshness::Live => lines.push(ToneLine::new(
            format!("Controller {} online", controller.controller_id),
            Tone::Good,
        )),
        Some(controller) => lines.push(ToneLine::new(
            format!(
                "Controller {} offline (last heartbeat {})",
                controller.controller_id,
                controller
                    .last_heartbeat_at
                    .map(|at| format!("{} ago", age(now, at)))
                    .unwrap_or_else(|| "never".into())
            ),
            Tone::Warning,
        )),
        None => lines.push(ToneLine::new(
            "Controller none holds the lease",
            Tone::Warning,
        )),
    }

    match &task.observation {
        Some(observation) => {
            let mut text = format!(
                "Observed   {:?}, workload {}, storage {} — {} ago",
                observation.observation,
                presence(observation.summary.workload_present),
                presence(observation.summary.storage_present),
                age(now, observation.observed_at)
            );
            if let Some(detail) = &observation.summary.detail {
                text.push_str(&format!(" ({detail})"));
            }
            let tone = match observation.freshness {
                Freshness::Live => Tone::Normal,
                Freshness::Stale => {
                    text.push_str(" · stale: last known state, not current");
                    Tone::Warning
                }
            };
            lines.push(ToneLine::new(text, tone));
        }
        None => lines.push(ToneLine::new("Observed   nothing yet", Tone::Muted)),
    }

    match &task.runner {
        Some(runner) => {
            let mut text = format!(
                "Runner     {} in {} — last contact {} ago",
                runner.execution_status.as_str(),
                runner
                    .execution_cursor
                    .current_state
                    .as_deref()
                    .unwrap_or("-"),
                age(now, runner.last_heard_at())
            );
            let tone = if runner.freshness == Freshness::Stale {
                text.push_str(" · stale");
                Tone::Warning
            } else {
                Tone::Normal
            };
            lines.push(ToneLine::new(text, tone));
            if let Some(problem) = &runner.problem {
                lines.push(ToneLine::new(
                    format!("Problem    {}: {}", problem.code, problem.message),
                    Tone::Error,
                ));
            }
            if let Some(unavailable) = &runner.default_harness_unavailable {
                lines.push(ToneLine::new(
                    format!(
                        "Harness    {} unavailable here, keeping {}: {}",
                        without_unsafe_chars(&unavailable.harness),
                        without_unsafe_chars(&unavailable.kept),
                        without_unsafe_chars(&unavailable.reason)
                    ),
                    Tone::Warning,
                ));
            }
            if let Some(pending) = awaiting_input(task) {
                lines.push(ToneLine::new(
                    format!(
                        "Awaiting   input {} — {} (press i to answer)",
                        pending.id,
                        pending
                            .form
                            .get("instruction")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("input details unavailable")
                    ),
                    Tone::Warning,
                ));
            }
        }
        None => lines.push(ToneLine::new(
            "Runner     has not reported yet",
            Tone::Muted,
        )),
    }

    for input in &task.inputs {
        let tone = match input.status {
            InputStatus::Rejected => Tone::Error,
            InputStatus::Obsolete => Tone::Muted,
            _ => Tone::Normal,
        };
        let mut text = format!(
            "Input      {} for {}: {:?}",
            input.input_id, input.pending_input_id, input.status
        );
        if let Some(detail) = &input.detail {
            text.push_str(&format!(" ({detail})"));
        }
        lines.push(ToneLine::new(text, tone));
    }

    let archived = task.state == TaskState::Archived;
    let last_contact = task
        .runner
        .as_ref()
        .and_then(|runner| runner.last_contact_at);
    if let Some(timeline) = timeline {
        match &timeline.timeline {
            Some(steps) if archived => {
                lines.push(ToneLine::new(
                    format!(
                        "Timeline   {} step(s), kept at archive",
                        steps.positions.len()
                    ),
                    Tone::Normal,
                ));
                if let Some(usage) = task_usage_text::sum(steps)
                    .and_then(|usage| task_usage_text::line(&usage, true))
                {
                    lines.push(ToneLine::new(format!("Usage      {usage}"), Tone::Normal));
                }
                lines.extend(steps.positions.iter().flat_map(step_lines));
            }
            Some(steps) => {
                let mut text = format!("Timeline   {} step(s)", steps.positions.len());
                if let Some(position) = &steps.default_position {
                    text.push_str(&format!(", at {position}"));
                }
                if let Some(at) = timeline.observed_at {
                    let at = newer_of_contact(at, last_contact);
                    text.push_str(&format!(" — reported {} ago", age(now, at)));
                }
                let tone = if timeline.freshness == Freshness::Stale {
                    text.push_str(" · stale");
                    Tone::Warning
                } else {
                    Tone::Normal
                };
                lines.push(ToneLine::new(text, tone));
            }
            None if archived => lines.push(ToneLine::new(
                "Timeline   storage deleted at archive, no steps were kept",
                Tone::Muted,
            )),
            None => lines.push(ToneLine::new("Timeline   not reported yet", Tone::Muted)),
        }
    }

    if let Some(conversation) = conversation {
        lines.extend(conversation_lines(now, conversation, last_contact));
    }
    lines
}

/// A step status as people read it.
pub fn position_status_name(status: PositionStatus) -> &'static str {
    match status {
        PositionStatus::Succeeded => "succeeded",
        PositionStatus::Failed => "failed",
        PositionStatus::Interrupted => "interrupted",
        PositionStatus::InProgress => "in_progress",
        PositionStatus::AwaitingDecision => "awaiting_decision",
    }
}

/// The lines of one step, as the TUI's *Przebieg* row shows it: the label,
/// the status, the action type and the times; under it, indented, the
/// harness, model, effort, tokens, subagents, cost and conductor cost; then
/// the error. A figure the harness did not report is left out (no `$0`), and
/// a step that reported none has no second line.
pub fn step_lines(position: &Position) -> Vec<ToneLine> {
    let tone = match position.status {
        PositionStatus::Failed => Tone::Error,
        PositionStatus::Interrupted => Tone::Warning,
        _ => Tone::Normal,
    };
    let mut lines = vec![ToneLine::new(
        format!(
            "  {}  {}  {}  {}",
            position.label,
            position_status_name(position.status),
            position.action_type.as_deref().unwrap_or("-"),
            step_times(position.started_at, position.ended_at)
        ),
        tone,
    )];
    let cells = step_cells(position.usage.as_ref());
    let tokens = [cells.input, cells.output].join(" ");
    let subagents = [
        cells.subagent_count,
        cells.subagent_input,
        cells.subagent_output,
        cells.subagent_total,
    ]
    .join(" ");
    let details: Vec<String> = [
        position.harness.clone(),
        position.model.clone(),
        position.effort.clone(),
        Some(tokens),
        Some(subagents),
        Some(cells.cost),
        Some(cells.conductor_cost),
    ]
    .into_iter()
    .flatten()
    .map(|part| part.split_whitespace().collect::<Vec<_>>().join(" "))
    .filter(|part| !part.is_empty())
    .collect();
    if !details.is_empty() {
        lines.push(ToneLine::new(
            format!("      {}", details.join(" · ")),
            Tone::Muted,
        ));
    }
    if let Some(error) = &position.error {
        lines.push(ToneLine::new(format!("      error: {error}"), Tone::Error));
    }
    lines
}

/// `2026-11-13 12:00:00 → 12:04:10`: the end shows its date only when it
/// differs from the start's; `-` for a time not reported.
fn step_times(started: Option<DateTime<Utc>>, ended: Option<DateTime<Utc>>) -> String {
    const FULL: &str = "%Y-%m-%d %H:%M:%S";
    let start = started.map_or_else(|| "-".to_string(), |at| at.format(FULL).to_string());
    let end = match (started, ended) {
        (_, None) => "-".to_string(),
        (Some(start), Some(end)) if start.date_naive() == end.date_naive() => {
            end.format("%H:%M:%S").to_string()
        }
        (_, Some(end)) => end.format(FULL).to_string(),
    };
    format!("{start} → {end}")
}

fn presence(present: bool) -> &'static str {
    if present {
        "present"
    } else {
        "absent"
    }
}

/// Why a conversation is unavailable, for people.
pub fn unavailable_reason(reason: ConversationUnavailableReason) -> &'static str {
    match reason {
        ConversationUnavailableReason::NotStarted => "the runner has not reported yet",
        ConversationUnavailableReason::Paused => "the task is paused; its compute is gone",
        ConversationUnavailableReason::Interrupted => "the workload was lost",
        ConversationUnavailableReason::Archived => "the task is archived",
        ConversationUnavailableReason::RunnerUnreachable => {
            "the runner has not been heard from lately"
        }
        ConversationUnavailableReason::RunnerReported => "the runner cannot serve it right now",
        ConversationUnavailableReason::StorageUnreadable => "its record could not be read",
        ConversationUnavailableReason::ReaderStarting => {
            "the task is stopped; its read-only runner is starting"
        }
        ConversationUnavailableReason::Unrecognized => {
            "the server gave a reason this version does not know"
        }
    }
}

/// The conversation summary: its attempts when the runner can serve them,
/// otherwise an explicit "unavailable" with the last safe summary (KTD4).
/// `last_contact` is the runner's last contact from the task summary: the
/// age of a report is counted from it when it is newer than the report.
pub fn conversation_lines(
    now: DateTime<Utc>,
    conversation: &ConversationResponse,
    last_contact: Option<DateTime<Utc>>,
) -> Vec<ToneLine> {
    let mut lines = Vec::new();
    match conversation {
        ConversationResponse::Available {
            attempts,
            observed_at,
            source: ExecutionEventsSource::Runner,
            ..
        } => {
            lines.push(ToneLine::new(
                format!(
                    "Conversation live — {} attempt(s), reported {} ago (c: read)",
                    attempts.len(),
                    age(now, newer_of_contact(*observed_at, last_contact))
                ),
                Tone::Good,
            ));
            lines.extend(attempts.iter().map(attempt_line));
        }
        ConversationResponse::Available {
            attempts,
            source: source @ ExecutionEventsSource::Storage,
            recorded_at,
            ..
        } => {
            let origin = conversation_origin(now, *source, *recorded_at);
            lines.push(if attempts.is_empty() {
                ToneLine::new(format!("{origin} — nothing was recorded"), Tone::Muted)
            } else {
                ToneLine::new(
                    format!("{origin} — {} attempt(s) (c: read)", attempts.len()),
                    Tone::Normal,
                )
            });
            lines.extend(attempts.iter().map(attempt_line));
        }
        ConversationResponse::Unavailable {
            reason,
            last_attempts,
            observed_at,
            message,
        } => {
            let since = observed_at
                .map(|at| {
                    let at = newer_of_contact(at, last_contact);
                    format!("; last safe summary from {} ago", age(now, at))
                })
                .unwrap_or_default();
            let detail = message
                .as_deref()
                .map(|message| {
                    let message = message
                        .strip_prefix(CONVERSATION_RECORD_UNREADABLE_PREFIX)
                        .unwrap_or(message);
                    format!(": {message}")
                })
                .unwrap_or_default();
            lines.push(ToneLine::new(
                format!(
                    "Conversation unavailable: {}{detail}{since}",
                    unavailable_reason(*reason)
                ),
                Tone::Warning,
            ));
            lines.extend(last_attempts.iter().map(attempt_line));
        }
    }
    lines
}

fn attempt_line(attempt: &ConversationAttemptSummary) -> ToneLine {
    ToneLine::new(
        format!(
            "  attempt {} ({}) — {} entries{}",
            attempt.attempt_id,
            attempt.state_id.as_deref().unwrap_or("-"),
            attempt.entries,
            if attempt.closed { ", closed" } else { "" }
        ),
        Tone::Muted,
    )
}

/// One line of `narsor task events`: sequence, time, task, runner state and
/// what happened.
pub fn event_line(event: &TaskEvent) -> String {
    let kind = match &event.kind {
        TaskEventKind::Created => "created".to_string(),
        TaskEventKind::CreatedByObserver { provenance } => format!(
            "created by observer {} (run {})",
            provenance.observer_name, provenance.run_id
        ),
        TaskEventKind::ExternalEventReceived {
            event_type,
            source,
            provenance,
            input_id,
            ..
        } => {
            let delivery = match input_id {
                Some(input_id) => format!("; {input_id} queued for the waiting step"),
                None => String::new(),
            };
            format!(
                "external event '{event_type}' from {source} (observer {}, run {}){delivery}",
                provenance.observer_name, provenance.run_id
            )
        }
        TaskEventKind::WatchRefused {
            step,
            observer,
            object,
            reason,
        } => format!(
            "warning: step {step} asked observer {observer} to watch {object}; no watch entry: {reason}"
        ),
        TaskEventKind::GateQueueWarning {
            step,
            queue,
            episode,
            reason,
        } => format!(
            "warning: step {step} waits on queue {queue} (episode {episode}): {reason}"
        ),
        TaskEventKind::GateHookAttempt {
            step,
            automation,
            hook,
            attempt,
            error,
            skipped,
            retry_at,
            gate_phase,
            ..
        } => {
            let result = match (error, skipped) {
                (Some(error), _) => format!("attempt {attempt} failed: {error}"),
                (None, Some(reason)) => format!("skipped: {reason}"),
                (None, None) => format!("attempt {attempt} succeeded"),
            };
            let next = match (retry_at, gate_phase) {
                (Some(at), _) => format!("; next attempt at {}", at.to_rfc3339()),
                (None, Some(phase)) => format!("; gate automations {}", phase.as_str()),
                (None, None) => String::new(),
            };
            format!("step {step}: {hook} script of automation {automation}, {result}{next}")
        }
        TaskEventKind::OwnerCommandAccepted { command, .. } => {
            format!("owner command {command:?}")
        }
        TaskEventKind::ControllerReported { observation, .. } => {
            format!("controller reported {observation:?}")
        }
        TaskEventKind::RunnerReported {
            execution_status,
            pending_input_id,
            ..
        } => match pending_input_id {
            Some(pending) => format!(
                "runner reported {} (awaiting input {pending})",
                execution_status.as_str()
            ),
            None => format!("runner reported {}", execution_status.as_str()),
        },
        TaskEventKind::InputQueued {
            input_id,
            observer: Some(observer),
            ..
        } => format!(
            "input {input_id} queued by observer {} (run {})",
            observer.observer_name, observer.run_id
        ),
        TaskEventKind::InputQueued { input_id, .. } => format!("input {input_id} queued"),
        TaskEventKind::ResumeMessageStored { .. } => "comment on the pause stored".to_string(),
        TaskEventKind::ResumeMessageTaken { .. } => "comment on the pause taken".to_string(),
        TaskEventKind::OperatorCommandQueued {
            command_id,
            command,
            requested_by,
        } => format!(
            "operator command {command_id} queued by {}: {}",
            requested_by.0,
            describe_operator_command(command)
        ),
        TaskEventKind::OperatorCommandResolved {
            command_id,
            status,
            detail,
        } => match detail {
            Some(detail) => format!("operator command {command_id} {status:?}: {detail}"),
            None => format!("operator command {command_id} {status:?}"),
        },
        TaskEventKind::PriorityChanged { priority } => format!("priority {priority} (obsolete)"),
        TaskEventKind::Moved { .. } => "moved in the queue".to_string(),
        TaskEventKind::QueueChanged { reason } => format!("queue: {}", reason.describe()),
        TaskEventKind::InputsUpdated { updates } => format!("{} input(s) updated", updates.len()),
        TaskEventKind::MaterialChanged {
            material_id,
            change,
            files,
            total_bytes,
        } => format!("material {material_id} {change:?} ({files} file(s), {total_bytes} bytes)"),
        TaskEventKind::AutoResumed {
            attempt: 0, limit, ..
        } => format!(
            "resumed automatically after a controller restart lost the runner \
             (not counted toward the {limit} attempts)"
        ),
        TaskEventKind::AutoResumed { attempt, limit, .. } => {
            format!("resumed automatically after runner loss (attempt {attempt}/{limit})")
        }
        TaskEventKind::AutoResumeExhausted { attempts, reason } => format!(
            "automatic resume gave up after {attempts} {}: {}",
            if *attempts == 1 {
                "attempt"
            } else {
                "attempts"
            },
            exhaustion_loss(reason)
        ),
        TaskEventKind::SlotReleaseScheduled { due_at } => format!(
            "the slot is freed at {} unless the task gets work before",
            due_at.format("%H:%M:%S")
        ),
        TaskEventKind::LimitStopWithdrawn => {
            "the stop for a lowered limit is withdrawn: the task goes on".to_string()
        }
        TaskEventKind::SlotReleased { reason } => match reason {
            SlotReleaseReason::LimitLowered => {
                "slot freed: the limit of concurrent tasks was lowered; the runner is asked to stop, and the task goes back to the queue"
                    .to_string()
            }
            SlotReleaseReason::Terminal => {
                "slot freed: the task's work ended; the runner is asked to stop".to_string()
            }
            SlotReleaseReason::GraceElapsed => {
                "slot freed: the task waited for its owner too long; the runner is asked to stop"
                    .to_string()
            }
            SlotReleaseReason::UsageLimit => {
                "slot freed: the task waits for the usage limit to reset; the runner is asked to stop"
                    .to_string()
            }
            SlotReleaseReason::Unrecognized => {
                "slot freed for a reason this version does not know".to_string()
            }
        },
        TaskEventKind::UsageWaitScheduled {
            harness,
            resume_at,
            ..
        } => format!(
            "the usage limit of {harness} is used up; the task resumes at {}",
            resume_at.format("%H:%M:%S")
        ),
        TaskEventKind::UsageWaitResumed => {
            "resumed automatically after the usage-limit wait".to_string()
        }
        TaskEventKind::ReaderLeased { until } => format!(
            "a read-only runner is wanted for the stopped task until {}",
            until.format("%H:%M:%S")
        ),
        TaskEventKind::ReaderLeaseEnded => {
            "the read-only runner ran idle and is no longer wanted".to_string()
        }
        TaskEventKind::EnvironmentRefreshed {
            requested_by,
            old_identity,
            new_identity,
            diff,
        } => {
            let mut line = format!(
                "environment refreshed by {}: {} change(s), {} → {}",
                requested_by.0,
                diff.change_count(),
                short_identity(old_identity),
                short_identity(new_identity)
            );
            let parts: Vec<String> = environment_diff_lines(diff)
                .iter()
                .map(|part| part.trim().to_string())
                .collect();
            if !parts.is_empty() {
                line.push_str(&format!(" ({})", parts.join("; ")));
            }
            line
        }
        TaskEventKind::EnvironmentAssembled { identity } => {
            format!("environment assembled: {}", short_identity(identity))
        }
        TaskEventKind::EnvironmentRefreshRequested { requested_by } => format!(
            "environment refresh requested by {}; it is assembled again at the next start",
            requested_by.0
        ),
        TaskEventKind::EnvironmentUnchanged {
            requested_by,
            identity,
        } => format!(
            "environment refresh requested by {}: unchanged, {}",
            requested_by.0,
            short_identity(identity)
        ),
        TaskEventKind::Unrecognized => "an event this version does not know".to_string(),
    };
    // Notes, reasons and details come from operators and runners: nothing a
    // terminal would act on gets through.
    let kind = without_unsafe_chars(&kind);
    format!(
        "{:>4}  {}  {:<24} {:<12} {kind}",
        event.sequence,
        event.at.to_rfc3339(),
        event.task_id,
        runner_state_name(event.runner_state)
    )
}

/// An operator command with its parameters, for the event log — an
/// override with the reason it was audited under.
fn describe_operator_command(command: &OperatorCommand) -> String {
    match command {
        OperatorCommand::Interrupt => "interrupt".to_string(),
        OperatorCommand::StopStep => "stop step".to_string(),
        OperatorCommand::SelectStep { target, .. } => format!("select step '{target}'"),
        OperatorCommand::Transition {
            target,
            forced: false,
            ..
        } => format!("transition to '{target}'"),
        OperatorCommand::Transition {
            target,
            forced: true,
            reason,
        } => format!(
            "override transition to '{target}' (reason: {})",
            reason.as_deref().unwrap_or("none")
        ),
        OperatorCommand::RestartStep { note, failure_key } => format!(
            "restart step{}{}",
            if note.is_some() { " with a note" } else { "" },
            failure_key
                .as_deref()
                .map(|key| format!(" (failure {key})"))
                .unwrap_or_default()
        ),
        // The chat text is the owner's own words and the event log is no
        // place for them twice: only the length is told.
        OperatorCommand::ConductorChat { text, .. } => {
            format!("conductor chat ({} characters)", text.chars().count())
        }
        OperatorCommand::ConfirmProposal { proposal_id } => {
            format!("confirm proposal {proposal_id}")
        }
        OperatorCommand::RejectProposal { proposal_id } => {
            format!("reject proposal {proposal_id}")
        }
        OperatorCommand::UndoDecision { decision_id } => format!("undo decision {decision_id}"),
        // Historical: no longer accepted, but still in old event logs.
        OperatorCommand::SetConductorHarness { harness } => {
            format!("conductor harness {harness}")
        }
    }
}

/// The outcome of an owner command, as the notice shows it.
///
/// `backend_at_capacity` on a resume or start is "the backend is full",
/// not a failure of the task: it keeps its state and the owner retries once
/// a slot frees up (U10, R11).
pub fn command_outcome(
    command: OwnerCommand,
    result: &Result<OwnerCommandResponse, ClientError>,
) -> ToneLine {
    let verb = command_name(command);
    match result {
        Ok(response) => {
            let replay = if response.replayed {
                " (already accepted earlier)"
            } else {
                ""
            };
            let queued = if response.queued_for_slot {
                " and waits first in the queue for a slot"
            } else {
                ""
            };
            ToneLine::new(
                format!(
                    "{verb} accepted{replay}: task {} is now {}{queued} (generation {})",
                    response.task.task_id,
                    task_state_name(response.task.state),
                    response.task.generation
                ),
                Tone::Good,
            )
        }
        Err(ClientError::Refused { code, message }) if code == "backend_at_capacity" => {
            ToneLine::new(
                format!(
                    "Backend full — {verb} not applied, the task keeps its state: {message}. \
                     Try again once a slot frees up."
                ),
                Tone::Warning,
            )
        }
        Err(ClientError::Refused { code, message }) => {
            ToneLine::new(format!("{verb} refused ({code}): {message}"), Tone::Error)
        }
        Err(error) => ToneLine::new(format!("{verb} failed: {error}"), Tone::Error),
    }
}

/// An environment identity short enough for one event line: the digest
/// without its algorithm prefix, cut to twelve characters.
fn short_identity(identity: &str) -> String {
    let digest = identity.strip_prefix("sha256:").unwrap_or(identity);
    digest.chars().take(12).collect()
}

/// What `task refresh-env` prints about the outcome of a refresh request:
/// the controller assembles the environment at the next start, and the
/// task's events then say what changed.
pub fn refresh_outcome_lines(task_id: &str, outcome: &EnvironmentRefreshResult) -> Vec<String> {
    let lines = match outcome {
        EnvironmentRefreshResult::Requested { generation } => vec![
            format!("Environment refresh of {task_id} requested, now generation {generation}."),
            format!(
                "The controller assembles the environment again at the next start or resume; \
                 `narsor-cli task events {task_id}` then shows whether it changed."
            ),
        ],
        EnvironmentRefreshResult::Unrecognized => vec![format!(
            "The control plane refreshed {task_id} with an outcome this version does not know; \
             it is newer than this client. See `narsor-cli task show {task_id}`."
        )],
    };
    lines
        .iter()
        .map(|line| without_unsafe_chars(line))
        .collect()
}

/// One indented line per part of the environment that changed.
fn environment_diff_lines(diff: &EnvironmentDiff) -> Vec<String> {
    let values = [
        ("task image base", &diff.task_image_base),
        ("base image", &diff.base_image),
        ("runtime bundle", &diff.runtime_bundle),
        ("profile", &diff.profile),
    ]
    .into_iter()
    .filter_map(|(part, change)| {
        let change = change.as_ref()?;
        let side = |value: &Option<String>| value.clone().unwrap_or_else(|| "(none)".into());
        Some(format!(
            "  {part}: {} → {}",
            side(&change.before),
            side(&change.after)
        ))
    });
    let names = [
        ("task image components", &diff.task_image_components),
        ("task image secrets", &diff.task_image_secrets),
        ("secrets", &diff.secrets),
        ("tools", &diff.tools),
    ]
    .into_iter()
    .filter(|(_, changes)| !changes.is_empty())
    .map(|(part, changes)| format!("  {part}: {}", named_changes(changes)));
    values.chain(names).collect()
}

/// `added a, b; removed c; changed d`, leaving out what is empty.
fn named_changes(changes: &NamedChanges) -> String {
    [
        ("added", &changes.added),
        ("removed", &changes.removed),
        ("changed", &changes.changed),
    ]
    .into_iter()
    .filter(|(_, names)| !names.is_empty())
    .map(|(verb, names)| format!("{verb} {}", names.join(", ")))
    .collect::<Vec<_>>()
    .join("; ")
}

/// An owner command as a word.
pub fn command_name(command: OwnerCommand) -> &'static str {
    match command {
        OwnerCommand::Start => "start",
        OwnerCommand::Pause => "pause",
        OwnerCommand::ReleaseSlot => "release-slot",
        OwnerCommand::Resume => "resume",
        OwnerCommand::Archive => "archive",
    }
}

/// The one-line state of the daemon's default agent harness: the effective
/// value and where it comes from.
pub fn default_harness_line(selection: &HarnessSelectionSnapshot) -> String {
    match &selection.override_harness {
        Some(harness) => format!(
            "default harness: {} (override; configured {})",
            without_unsafe_chars(harness),
            without_unsafe_chars(&selection.configured)
        ),
        None => format!(
            "default harness: {} (configured)",
            without_unsafe_chars(&selection.effective)
        ),
    }
}

/// The "Blocked egress" section of the task view: the attempts of the task
/// that its egress filter blocked. Empty when there are none.
pub fn blocked_egress_lines(
    attempts: &crate::controller_protocol::EgressAttemptsView,
    now: DateTime<Utc>,
) -> Vec<ToneLine> {
    if attempts.records.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![ToneLine::new("Blocked egress", Tone::Warning)];
    lines.extend(attempts.records.iter().map(|record| {
        ToneLine::new(
            format!(
                "  {}:{} {} · {} attempt{} · last {} ago",
                record.target,
                record.port,
                super::egress_text::attempt_kind_name(record.kind),
                record.count,
                if record.count == 1 { "" } else { "s" },
                age(now, record.last_at)
            ),
            Tone::Normal,
        )
    }));
    lines
}
