//! The panels of the owner's own waits: a failed provisioning and a problem of
//! the runner's.
//!
//! A failed provisioning lists the server's offer (`TaskSummary::actions`):
//! the same actions, labels and descriptions as the `.` menu, with what the
//! cause of the failure means above them (#308). A problem of the runner's
//! is temporary: it is not among the server's forms yet, so it keeps the
//! panel it had, answered with the owner command `start`. The panels of a
//! failed step and of a conductor's proposal are in
//! [`crate::tui::failure_form`] for the same reason.

use crate::controller_protocol::TaskSummary;
use narsor_protocol::controller::{
    OwnerCommand, ResolvedActionSend, TaskActionKind, TaskActionSurface,
};
use narsor_protocol::display::{provisioning_cause, provisioning_guidance};

use crate::tui::chooser::{ChooserItem, Submission};
use crate::tui::input_form::ContextLine;

/// What an entry of an owner panel sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OwnerSend {
    /// An owner command: `start`, `archive`.
    Command(OwnerCommand),
    /// The new-task form, filled from this task.
    Clone,
}

/// The owner's actions behind a failed provisioning or a problem of the
/// runner's.
#[derive(Debug, Clone)]
pub(super) struct OwnerPanel {
    pub(super) context: Vec<ContextLine>,
    pub(super) items: Vec<ChooserItem>,
    pub(super) sends: Vec<(OwnerSend, String)>,
    /// The entries are the server's offer: the panel has no action 0, since
    /// the offer says whether a message to the agent is possible.
    pub(super) offered: bool,
}

impl OwnerPanel {
    /// A failed provisioning: why, what to do next, the backend's own
    /// message, and the actions the server offers, as it describes them.
    pub(super) fn provisioning(task: &TaskSummary) -> Self {
        let mut context = vec![ContextLine::plain(
            "The backend did not prepare the workspace; the task did not start.",
        )];
        if let Some(guidance) = provisioning_cause(task).and_then(provisioning_guidance) {
            context.push(ContextLine::plain(guidance.explanation));
            context.push(ContextLine::plain(format!(
                "Next step: {}",
                guidance.next_step
            )));
        }
        if let Some(detail) = task
            .observation
            .as_ref()
            .and_then(|observed| observed.summary.detail.as_deref())
        {
            context.push(ContextLine::problem(format!("Detail: {detail}")));
        }
        let mut items = Vec::new();
        let mut sends = Vec::new();
        let offered = task.actions.iter().flatten().filter(|offer| {
            offer.surface == TaskActionSurface::Panel && offer.kind == TaskActionKind::Execute
        });
        for offer in offered {
            let send = match offer.send.as_ref().map(|send| send.resolve(&[])) {
                Some(Ok(ResolvedActionSend::Owner(command))) => OwnerSend::Command(command),
                Some(Ok(ResolvedActionSend::Clone)) => OwnerSend::Clone,
                // Nothing else is offered for this wait; an entry the panel
                // cannot send is left to the `.` menu.
                _ => continue,
            };
            let label = offer.label.clone().unwrap_or_default();
            let mut item =
                ChooserItem::new(label.clone(), offer.description.clone().unwrap_or_default());
            if offer.irreversible {
                item = item.irreversible();
            }
            items.push(item);
            sends.push((send, label));
        }
        Self {
            context,
            items,
            sends,
            offered: true,
        }
    }

    pub(super) fn runner_problem(task: &TaskSummary, code: &str) -> Self {
        let message = task
            .runner
            .as_ref()
            .and_then(|runner| runner.problem.as_ref())
            .filter(|problem| problem.code == code)
            .map_or(String::new(), |problem| format!(": {}", problem.message));
        Self {
            context: vec![
                ContextLine::plain("The runner cannot do work."),
                ContextLine::problem(format!("{code}{message}")),
            ],
            items: vec![ChooserItem::new(
                "Start again",
                "Starting the task is your decision to continue: the runner starts from the saved state.",
            )],
            sends: vec![(
                OwnerSend::Command(OwnerCommand::Start),
                "Start again".to_string(),
            )],
            offered: false,
        }
    }

    /// What `submission` sends.
    pub(super) fn send(&self, submission: &Submission) -> Option<OwnerSend> {
        self.sends.get(submission.index).map(|(send, _)| *send)
    }

    pub(super) fn summary(&self, submission: &Submission) -> String {
        match self.send(submission) {
            Some(OwnerSend::Command(OwnerCommand::Archive)) => "archived".to_string(),
            Some(OwnerSend::Command(OwnerCommand::Start)) => "started again".to_string(),
            _ => self
                .sends
                .get(submission.index)
                .map_or_else(String::new, |(_, label)| label.to_lowercase()),
        }
    }
}
