//! Settling the exits a person or an automation ordered at a watched gate
//! and the runner has not taken: the owner's *Stop* cancels them, a new
//! choice of a person at a stopped task replaces them, and a pause keeps
//! them for the runner of the next start.
//!
//! | who asks                          | queued answer, held command | already with the runner            |
//! |-----------------------------------|-----------------------------|------------------------------------|
//! | *Stop*, the runner still there    | cancelled                   | left to the runner's verdict       |
//! | *Stop*, the runner gone           | cancelled                   | cancelled                          |
//! | new choice of a person, `Stopped` | cancelled                   | cancelled                          |
//! | pause                             | kept                        | kept                               |
//!
//! An answer the runner took (`Consumed`) or a command it carried out
//! (`Applied`) is never undone.

use super::control_plane::ControlPlane;
use super::model::{
    GateExitAuthor, InputStatus, OperatorCommandStatus, QueuedOperatorCommand, RunnerState,
    TaskRecord, WatchedGate,
};
use super::operator_commands::gate_exit_choice;
use super::runner_state::reopen_unused_exit;
use crate::domain::TaskId;
use chrono::{DateTime, Utc};

/// What a cancelled exit's item says of itself.
pub(super) const CANCELLED_BY_STOP: &str = "the owner's stop cancelled this exit of the gate";
/// What a replaced exit's item says of itself.
pub(super) const REPLACED: &str = "a new choice at the stopped task replaced this exit of the gate";

/// Which of the open exits are settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenExits {
    /// Those no runner can have: a queued answer, a held command.
    NotSent,
    /// All of them: no runner is left that could take one.
    All,
}

/// An exit that was settled without leaving its gate.
#[derive(Debug, Clone)]
pub(super) struct CancelledExit {
    gate: WatchedGate,
    /// The choices, for the history.
    exits: Vec<String>,
    detail: &'static str,
}

/// Whether `command` was ordered to leave the watched gate `record` waits
/// at.
pub(super) fn leaves_watched_gate(record: &TaskRecord, command: &QueuedOperatorCommand) -> bool {
    record.watched_gate.is_some() && gate_exit_choice(&command.command).is_some()
}

/// The choice by which `command` leaves its gate (`None` inside for a
/// restart of the step), while no runner settled it.
fn open_exit_choice(command: &QueuedOperatorCommand) -> Option<Option<&str>> {
    gate_exit_choice(&command.command).filter(|_| !command.status.is_settled())
}

/// Settles the open exits of the watched gate (`which` of them) with
/// `detail` and puts the gate back to where it stood before them, so every
/// exit script runs again for the next exit. `None` when none was open.
pub(super) fn cancel_open_exits(
    record: &mut TaskRecord,
    which: OpenExits,
    detail: &'static str,
    now: DateTime<Utc>,
) -> Option<CancelledExit> {
    let gate = record.watched_gate.clone()?;
    let held_command = record.held_command_id().map(str::to_owned);
    let mut exits = Vec::new();
    for input in record.inputs.iter_mut().filter(|input| {
        input.pending_input_id == gate.episode
            && match which {
                OpenExits::NotSent => input.status == InputStatus::Queued,
                OpenExits::All => !input.status.is_settled(),
            }
    }) {
        exits.push(
            input
                .delivery
                .as_ref()
                .and_then(|delivery| delivery.chosen_label.clone())
                .unwrap_or_else(|| "an answer".to_string()),
        );
        input.status = InputStatus::Obsolete;
        input.updated_at = now;
        input.detail = Some(detail.to_string());
        input.delivery = None;
    }
    for command in &mut record.operator_commands {
        let Some(choice) = open_exit_choice(command) else {
            continue;
        };
        if which == OpenExits::NotSent
            && held_command.as_deref() != Some(command.command_id.as_str())
        {
            continue;
        }
        exits.push(choice.map_or_else(|| "a restart of the step".to_string(), str::to_string));
        command.status = OperatorCommandStatus::Rejected;
        command.updated_at = now;
        command.detail = Some(detail.to_string());
        command.forget_text();
    }
    if exits.is_empty() {
        return None;
    }
    reopen_unused_exit(record);
    Some(CancelledExit {
        gate,
        exits,
        detail,
    })
}

/// The owner's *Stop* takes the task over: it holds the gate, ends whatever
/// pause a policy had asked for, and cancels the exits no runner has yet.
pub(super) fn hold_for_owner_stop(
    record: &mut TaskRecord,
    now: DateTime<Utc>,
) -> Option<CancelledExit> {
    record.owner_stop = true;
    record.limit_stop_accepted = false;
    record.usage_wait = None;
    cancel_open_exits(record, OpenExits::NotSent, CANCELLED_BY_STOP, now)
}

/// The task's runner is gone after a stop: what it did not take of the
/// watched gate's exits never happens. Nothing without a stop.
pub(super) fn settle_after_owner_stop(
    record: &mut TaskRecord,
    now: DateTime<Utc>,
) -> Option<CancelledExit> {
    if !record.owner_stop {
        return None;
    }
    cancel_open_exits(record, OpenExits::All, CANCELLED_BY_STOP, now)
}

/// A person chose another exit: at a `Stopped` task it replaces the exits
/// no runner took. An automation replaces nothing, and at a task with a
/// runner the first exit wins.
pub(super) fn replace_open_exits(
    record: &mut TaskRecord,
    author: GateExitAuthor,
    now: DateTime<Utc>,
) -> Option<CancelledExit> {
    if record.runner_state != RunnerState::Stopped || author == GateExitAuthor::Automation {
        return None;
    }
    cancel_open_exits(record, OpenExits::All, REPLACED, now)
}

/// Gives the exit commands of the watched gate, kept over a pause or a lost
/// runner, to the launch the task was just ordered to make.
pub(super) fn rebind_exit_commands(record: &mut TaskRecord) {
    if record.watched_gate.is_none() {
        return;
    }
    let launch = record.generation;
    for command in &mut record.operator_commands {
        if open_exit_choice(command).is_some() {
            command.launch_generation = launch;
        }
    }
}

/// Whether an exit command of the watched gate waits for the runner.
pub(super) fn exit_command_open(record: &TaskRecord) -> bool {
    record.watched_gate.is_some()
        && record
            .operator_commands
            .iter()
            .any(|command| open_exit_choice(command).is_some())
}

impl TaskRecord {
    /// Whether the task is paused and all its pending owner work is the
    /// kept exit of its watched gate. That exit waits for a person to
    /// continue the task, not for a runner.
    pub fn only_kept_exit_pending(&self) -> bool {
        let Some(gate) = self.watched_gate.as_ref() else {
            return false;
        };
        self.runner_state == RunnerState::Stopped
            && self.ordered_exit().is_some()
            && self
                .inputs
                .iter()
                .all(|input| input.status.is_settled() || input.pending_input_id == gate.episode)
            && self.operator_commands.iter().all(|command| {
                command.status != OperatorCommandStatus::Queued
                    || open_exit_choice(command).is_some()
            })
    }

    /// The exit of the watched gate that was ordered and that no runner took
    /// yet: its choice (`None` for a restart of the step) and its author.
    pub fn ordered_exit(&self) -> Option<(Option<String>, GateExitAuthor)> {
        let gate = self.watched_gate.as_ref().filter(|_| !self.has_ended())?;
        let answer = self
            .inputs
            .iter()
            .find(|input| input.pending_input_id == gate.episode && !input.status.is_settled());
        if let Some(input) = answer {
            let author = match input.observer {
                Some(_) => GateExitAuthor::Automation,
                None => GateExitAuthor::Person,
            };
            let choice = input.delivery.as_ref()?.chosen_label.clone();
            return Some((choice, author));
        }
        self.operator_commands
            .iter()
            .find_map(open_exit_choice)
            .map(|choice| (choice.map(str::to_owned), GateExitAuthor::Operator))
    }
}

impl ControlPlane {
    /// Writes the cancelled exit to the task's history. The change itself
    /// is saved already ([`Self::note_gate`]).
    pub(super) fn note_cancelled_exit(&self, task_id: &TaskId, cancelled: Option<&CancelledExit>) {
        let Some(cancelled) = cancelled else {
            return;
        };
        // After a replacement the new exit holds the gate already.
        let outlook = if cancelled.detail == CANCELLED_BY_STOP {
            "; the gate stays open, and its exit scripts, if any, run at the next exit"
        } else {
            ""
        };
        let reason = format!(
            "{} ({}){outlook}",
            cancelled.detail,
            cancelled.exits.join(", ")
        );
        self.note_gate(task_id, &cancelled.gate, &reason);
    }
}
