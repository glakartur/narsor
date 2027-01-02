//! What the panel "Waiting for you" offers for a failed step and for a proposal
//! of the conductor.
//!
//! [`OperatorPanel`] is a choice. For a failed step it lists the server's
//! offer (`TaskSummary::actions`) first: the same actions, labels and
//! descriptions as the `.` menu, so the two never differ (#324). Start again
//! is the offer's `RestartStep`, naming the failure's key (KTD9: one the task
//! has moved on from is refused); *Change step* opens the `.` menu on its
//! submenu. Action 0, the message to the agent, stays before them: it is
//! not an entry of the `.` menu. Every proposal of the conductor's follows
//! as a pair of entries — confirm and reject, the reasoning in the
//! description. A server that sends no offer gets the panel's own restart
//! with a note as the last entry. When the conductor could not diagnose the
//! failure (R24), the panel shows the raw error and no analysis at all. There
//! is never a choice of a transition label here (R23).

use crate::conductor::{
    ConductorView, FailureOutcome, FailureReport, ProposalKind, ProposalState, ProposalView,
};
use crate::controller_protocol::TaskSummary;
use crate::domain::Confidence;
use crate::tui::chooser::{ChooserField, ChooserItem, Submission};
use crate::tui::input_form::ContextLine;
use crate::tui::task_app::actions::{offer_item, panel_offer_list};
use narsor_protocol::controller::{
    OperatorCommand, OwnerCommand, ResolvedActionSend, TaskActionId, TaskActionKind,
    TaskActionOffer,
};

/// The field a restart's note is typed into.
pub const NOTE_FIELD: &str = "Note for the next attempt";

/// The longest a proposal's one-line summary gets in the list.
const LIST_SUMMARY_WIDTH: usize = 40;

/// What an entry of the panel does.
#[derive(Debug, Clone, PartialEq)]
enum Command {
    Confirm(String),
    Reject(String),
    Restart,
    /// An action of the server's offer, sent as the `.` menu sends it.
    Offer(Box<TaskActionOffer>),
}

/// What choosing an entry of the panel asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum OperatorSend {
    /// A command for the runner.
    Operator(OperatorCommand),
    /// A runner state command of the owner: release the slot.
    Owner(OwnerCommand),
    /// The environment of the task, read again from the catalogue.
    RefreshEnvironment,
    /// The new-task form, filled from this task: nothing is sent.
    Clone,
    /// A submenu of the offer (*Change step*), chosen in the `.` menu: the
    /// action's label.
    Menu(String),
}

/// A failed step or a proposal of the conductor's as the panel offers it.
#[derive(Debug, Clone)]
pub struct OperatorPanel {
    failure_key: Option<String>,
    state_id: Option<String>,
    context: Vec<ContextLine>,
    items: Vec<ChooserItem>,
    commands: Vec<Command>,
    selected: usize,
}

impl OperatorPanel {
    /// The panel of a failed step of `task` with `failure_key` (the waiting
    /// id the runner reports), which failed in `state_id`. `view` is what
    /// the conductor says about it, once read; `raw_error` is what the
    /// timeline knows of the failure, for when the conductor has nothing to
    /// say.
    pub fn failed_step(
        task: &TaskSummary,
        failure_key: &str,
        state_id: Option<&str>,
        view: Option<&ConductorView>,
        raw_error: Option<&str>,
    ) -> Self {
        let mut panel = Self::empty(Some(failure_key), state_id);
        let report = view
            .and_then(|view| view.failure.as_ref())
            .filter(|report| report.key == failure_key);
        let step = state_id.map_or_else(String::new, |state| format!(" {state}"));
        panel
            .context
            .push(ContextLine::plain(format!("Step{step} failed.")));
        let proposals: Vec<&ProposalView> = view
            .map(|view| {
                view.proposals
                    .iter()
                    .filter(|proposal| proposal.state == ProposalState::Pending)
                    .filter(
                        |proposal| match (report, proposal.record.episode.as_deref()) {
                            (Some(report), Some(episode)) => {
                                episode == report.key || episode == report.episode
                            }
                            (None, Some(episode)) => episode == failure_key,
                            (_, None) => false,
                        },
                    )
                    .collect()
            })
            .unwrap_or_default();
        panel.explain_failure(report, view, raw_error, proposals.first().copied());
        let offers = panel_offer_list(task);
        let offered = offers.is_some();
        for offer in offers.into_iter().flatten() {
            if offer.id == TaskActionId::Restart {
                // Without a proposal the panel opens on the repair.
                panel.selected = panel.items.len();
            }
            panel.push(offer_item(&offer), Command::Offer(Box::new(offer)));
        }
        // The conductor's recommendation, when it has one, is where the
        // panel opens.
        if !proposals.is_empty() {
            panel.selected = panel.items.len();
        }
        for proposal in &proposals {
            panel.push_proposal(proposal);
        }
        if offered {
            return panel;
        }
        let restart = ChooserItem::new(
            "Restart the step with a note",
            "Runs the step again; the note goes to the next attempt of the agent.",
        )
        .resuming(state_id.unwrap_or_default())
        .with_field(ChooserField::multiline(NOTE_FIELD));
        panel.push(restart, Command::Restart);
        panel
    }

    /// The panel of a proposal of the conductor's with `proposal_id`.
    pub fn proposal(proposal_id: &str, view: Option<&ConductorView>) -> Self {
        let mut panel = Self::empty(None, None);
        let found = view.and_then(|view| {
            view.proposals
                .iter()
                .find(|proposal| proposal.proposal_id == proposal_id)
        });
        match found {
            Some(proposal) => {
                panel.state_id = proposal.record.state_id.clone();
                panel.push_proposal_context(proposal);
                panel.push_proposal(proposal);
            }
            None => {
                let text = match view {
                    None => "loading the conductor proposal…",
                    Some(_) => "the conductor proposal is stale",
                };
                panel.context.push(ContextLine::dim(text));
                panel.push(
                    ChooserItem::new("Confirm", "Runs the conductor proposal.").recommended(),
                    Command::Confirm(proposal_id.to_string()),
                );
                panel.push(
                    ChooserItem::new("Reject", "Rejects the conductor proposal."),
                    Command::Reject(proposal_id.to_string()),
                );
            }
        }
        panel
    }

    fn empty(failure_key: Option<&str>, state_id: Option<&str>) -> Self {
        Self {
            failure_key: failure_key.map(str::to_string),
            state_id: state_id.map(str::to_string),
            context: Vec::new(),
            items: Vec::new(),
            commands: Vec::new(),
            selected: 0,
        }
    }

    /// What the request is about.
    pub fn context(&self) -> &[ContextLine] {
        &self.context
    }

    /// The entries to choose from.
    pub fn items(&self) -> &[ChooserItem] {
        &self.items
    }

    /// The entry the panel opens on: the first confirmation, which is the
    /// conductor's recommendation, or Start again.
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// What choosing `submission` asks for; why not, when the offer's
    /// command cannot be read (a newer server) or the entry is gone.
    pub fn send(&self, submission: &Submission) -> Result<OperatorSend, String> {
        let Some(Command::Offer(offer)) = self.commands.get(submission.index) else {
            return self
                .command(submission)
                .map(OperatorSend::Operator)
                .ok_or_else(|| "This action does not exist.".to_string());
        };
        let label = offer.label.clone().unwrap_or_default();
        if offer.kind == TaskActionKind::Submenu {
            return Ok(OperatorSend::Menu(label));
        }
        let send = offer
            .send
            .as_ref()
            .ok_or_else(|| format!("{label}: this action sends nothing"))?;
        match send.resolve(&submission.values) {
            Ok(ResolvedActionSend::Operator(command)) => Ok(OperatorSend::Operator(command)),
            Ok(ResolvedActionSend::Owner(command)) => Ok(OperatorSend::Owner(command)),
            Ok(ResolvedActionSend::RefreshEnvironment) => Ok(OperatorSend::RefreshEnvironment),
            Ok(ResolvedActionSend::Clone) => Ok(OperatorSend::Clone),
            // A message to the agent is not an entry of the panel's list.
            Ok(ResolvedActionSend::Comment(_)) => Err(format!("{label}: write it in the chat")),
            Err(reason) => Err(format!("{label}: {reason}")),
        }
    }

    /// The operator command that choosing `submission` sends, for an entry
    /// of the panel's own (a proposal, the restart a server without an
    /// offer gets).
    pub fn command(&self, submission: &Submission) -> Option<OperatorCommand> {
        Some(match self.commands.get(submission.index)? {
            Command::Confirm(id) => OperatorCommand::ConfirmProposal {
                proposal_id: id.clone(),
            },
            Command::Reject(id) => OperatorCommand::RejectProposal {
                proposal_id: id.clone(),
            },
            Command::Restart => OperatorCommand::RestartStep {
                note: submission
                    .values
                    .iter()
                    .find(|(name, _)| name == NOTE_FIELD)
                    .map(|(_, note)| note.clone()),
                failure_key: self.failure_key.clone(),
            },
            Command::Offer(_) => return None,
        })
    }

    /// What the notification says after `submission` was sent, without the
    /// task's name.
    pub fn summary(&self, submission: &Submission) -> String {
        match self.commands.get(submission.index) {
            Some(Command::Confirm(_)) => "conductor proposal confirmed".to_string(),
            Some(Command::Reject(_)) => "conductor proposal rejected".to_string(),
            Some(Command::Offer(offer)) => offer.label.clone().unwrap_or_default().to_lowercase(),
            Some(Command::Restart) | None => match &self.state_id {
                Some(state) => format!("step {state} restarted"),
                None => "step restarted".to_string(),
            },
        }
    }

    fn push(&mut self, item: ChooserItem, command: Command) {
        self.items.push(item);
        self.commands.push(command);
    }

    /// The diagnosis, or why there is none.
    fn explain_failure(
        &mut self,
        report: Option<&FailureReport>,
        view: Option<&ConductorView>,
        raw_error: Option<&str>,
        reasoned: Option<&ProposalView>,
    ) {
        match report.map(|report| &report.outcome) {
            Some(FailureOutcome::Diagnosed { diagnosis, .. }) => {
                self.context
                    .push(ContextLine::conductor(format!("◆ diagnosis: {diagnosis}")));
                if let Some(proposal) = reasoned {
                    self.push_reasoning(
                        proposal.record.confidence,
                        proposal.record.rationale.as_deref(),
                    );
                }
                return;
            }
            Some(FailureOutcome::Unanswered { error }) => {
                self.context.push(ContextLine::problem(format!(
                    "the conductor did not diagnose the error: {error}"
                )));
            }
            Some(FailureOutcome::Retried { note }) => {
                self.context.push(ContextLine::dim(format!(
                    "the conductor retried the step with a note: {note}"
                )));
            }
            None => match view {
                None => self
                    .context
                    .push(ContextLine::dim("loading the conductor diagnosis…")),
                Some(view) if !view.available => {
                    let reason = view.unavailable_reason.as_deref().unwrap_or("no reason");
                    self.context
                        .push(ContextLine::dim(format!("conductor unavailable: {reason}")));
                }
                Some(_) => self.context.push(ContextLine::dim(
                    "the conductor has not diagnosed the error yet",
                )),
            },
        }
        if let Some(error) = raw_error {
            self.context.push(ContextLine::problem(error));
        }
    }

    fn push_reasoning(&mut self, confidence: Option<Confidence>, rationale: Option<&str>) {
        if let Some(confidence) = confidence {
            self.context.push(ContextLine::conductor(format!(
                "◆ confidence: {}",
                confidence_word(confidence)
            )));
        }
        if let Some(rationale) = rationale {
            self.context
                .push(ContextLine::conductor(format!("◆ rationale: {rationale}")));
        }
    }

    fn push_proposal_context(&mut self, proposal: &ProposalView) {
        self.context.push(ContextLine::conductor(format!(
            "◆ conductor proposes: {}",
            proposal_text(proposal)
        )));
        self.push_reasoning(
            proposal.record.confidence,
            proposal.record.rationale.as_deref(),
        );
    }

    /// Two entries for `proposal`: confirm (the conductor's recommendation)
    /// and reject.
    fn push_proposal(&mut self, proposal: &ProposalView) {
        let text = proposal_text(proposal);
        let mut description = text.clone();
        if let Some(rationale) = &proposal.record.rationale {
            description.push_str(&format!("\n\nUzasadnienie: {rationale}"));
        }
        if let Some(confidence) = proposal.record.confidence {
            description.push_str(&format!("\nConfidence: {}", confidence_word(confidence)));
        }
        let short: String = text.chars().take(LIST_SUMMARY_WIDTH).collect();
        let mut confirm = ChooserItem::new(format!("Confirm: {short}"), description).recommended();
        match proposal.record.proposal.kind {
            ProposalKind::Retry | ProposalKind::MessageAgent => {
                confirm = confirm.resuming(self.state_id.clone().unwrap_or_default());
            }
            ProposalKind::Abort => confirm = confirm.irreversible(),
            ProposalKind::AnswerInput | ProposalKind::Transition => {}
        }
        self.push(confirm, Command::Confirm(proposal.proposal_id.clone()));
        self.push(
            ChooserItem::new(
                format!("Reject: {short}"),
                format!("Rejects the proposal; nothing happens.\n\n{text}"),
            ),
            Command::Reject(proposal.proposal_id.clone()),
        );
    }
}

/// The one-line description of a proposal: its summary, or what the action
/// says of itself.
fn proposal_text(proposal: &ProposalView) -> String {
    proposal
        .record
        .proposal
        .summary
        .clone()
        .filter(|summary| !summary.trim().is_empty())
        .unwrap_or_else(|| proposal.record.proposal.describe())
}

/// `high` / `low`.
fn confidence_word(confidence: Confidence) -> &'static str {
    match confidence {
        Confidence::High => "high",
        Confidence::Low => "low",
    }
}
