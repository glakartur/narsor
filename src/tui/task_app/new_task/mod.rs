//! The new-task form (U13, origin §3): `N` opens it over the details; the task
//! list is not touched.
//!
//! ```text
//! │ Tasks              │ New task → goes to the end of the queue             │
//! │ ● NAR-14  edit     │╭ Actions ───────────────╮ ╭ Description ───────────╮│
//! │?● NAR-12  approval ││ │ implement-feature    │ │ Full cycle: plan,      ││
//! │ ◷ NAR-16           ││   fix-bug              │ │ implementation, review.││
//! │                    ││   path…                │ │                        ││
//! │                    │╰────────────────────────╯ ╰────────────────────────╯│
//! │                    │ ticket_id (required) · ticket number                 │
//! │                    │ > NAR-18                                           │
//! ```
//!
//! The form is a [`Chooser`]: the workflows of the catalogue are its entries
//! and the inputs a workflow declares are the fields of its entry
//! ([`crate::tui::input_form::workflow_input_fields`]), so moving to another
//! workflow and back finds what was typed where it was left. The last entry,
//! `path…`, is a workflow file on the server's disk: greyed out, with the
//! server's reason, when its capabilities say it does not read files; otherwise
//! `Enter` validates the path (every violation, as `narsor validate` prints
//! them, goes in the description) and the inputs of the definition appear.
//!
//! # The repository and branch of a workspace
//!
//! Every workspace whose repository the workflow leaves to be chosen
//! (`globals.workspaces.<name>` without `repository` or `path`) gets a
//! repository field followed by the field of its branch, in the order of the
//! file, drawn on one row: `> ‹ repo ›   branch: [main        ]`. The branch is
//! a free line that starts from the workspace's `base_branch`, else the
//! repository's default branch; `→` at its end completes from the branches the
//! server lists for it ([`Request::ReadBranches`]), which are not drawn.
//! Choosing another repository puts the branch it starts from in the field
//! again and reads its list again; a list that cannot be read leaves a plain
//! line and says why. What is typed is never checked against the list, and the
//! branch on screen is the branch sent.
//!
//! # Sending
//!
//! The id of the task is made when `Enter` is pressed, before the first
//! attempt ([`Outgoing`]), and every attempt sends the same request under it,
//! so the control plane — which answers a repeat of an identical request with
//! the task it created — can never make two. The row of the task is
//! [`PendingRow`](super::list::PendingRow) at the end of the list, selected:
//!
//! ```text
//! attempt 1 ── answer ─────────────────────────────▶ ◷ title
//!      │ lost (the server may or may not have it)
//!      ▼
//! ↻ sending…    ── attempt 2 (same id) ── answer ──▶ ◷ title
//!                        │ lost again
//!                        ▼
//!                  ✗ not sent     ── `r` ── attempt (same id) ──▶ …
//! ```
//!
//! A refusal (a definition that does not load, an input the server does not
//! accept) is not a lost answer: the row goes away and the form comes back
//! with what was typed. Until the task is on the server what was typed counts
//! as an unsent draft ([`DetailState::set_draft`]), so `q` asks first.
//!
//! The loop's part: [`TaskApp::retry_outgoing_if_due`] sends again what is due,
//! [`TaskApp::next_outgoing_due`] says when to wake for it.
//!
//! # A workflow *path*
//!
//! Only the trusted local daemon reads files of its disk (`capabilities`),
//! and the local façade `POST /tasks` resolves and seals a file reference, so a
//! path is created through it ([`CreateHow::Path`]), always as an absolute
//! path ([`absolute_path`]); a catalogue workflow goes through
//! `POST /control/v1/tasks` ([`CreateHow::Catalogue`]).

mod layout;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;
use serde_json::{Map, Value};

use crate::api::{BranchSource, ClientError, StartTaskRequest};
use crate::controller_protocol::{
    CloneDraft, CreateTaskRequest, LaunchRequest, RepositoryListResponse, RepositoryView,
    TaskSummary, ValidateWorkflowResponse, WorkflowInputView, WorkflowListResponse, WorkflowSource,
    WorkflowView, WorkflowWorkspaceView, WorkspaceRequest,
};
use narsor_protocol::controller::WorkflowInputType;
use narsor_protocol::display::GENERATED_TITLE_MAX_CHARS;
use narsor_protocol::panel::value_as_text;

use super::super::chooser::{
    self, Chooser, ChooserAction, ChooserField, ChooserItem, FieldKind, ListMouse,
};
use super::super::input_form::{
    branch_field_name, repository_field_name, suggested_branch, workflow_input_fields,
    workflow_input_values, workspace_choices, workspace_fields,
};
use super::super::keymap::{self, Action, Context};
use super::super::scroll::one_line;
use super::super::scroll::sanitize;
use super::super::style::{Role, Styles};
use super::actions::chooser_context;
use super::background::{JobKey, Outcome};
use super::detail::fit_cells;
use super::list::{PendingRow, PendingState};
use super::notify::Severity;
use super::{failure_reason, is_transport, Focus, Request, TaskApp, View};

/// The key the unsent data of the form is kept under in
/// [`DetailState::set_draft`](super::DetailState::set_draft); not a task id.
pub const DRAFT_KEY: &str = "·new-task";

/// How long after a lost answer the same request is sent again.
pub const RETRY_AFTER: Duration = Duration::from_secs(1);

/// The label of the entry that takes a workflow file.
pub const PATH_LABEL: &str = "path…";

/// The field of that entry the path is typed into.
pub const PATH_FIELD: &str = "Path";

/// The form's own ticket field of every entry. Its name is what the operator
/// reads and the key its value comes back under; it stays apart from the
/// workflow's inputs, which are lower-case names.
pub const TICKET_FIELD: &str = "Ticket";

/// The form's own title field of every entry; see [`TICKET_FIELD`].
pub const TITLE_FIELD: &str = "Title";

/// Longest ticket the form takes, in characters. The server takes more.
const TICKET_MAX_CHARS: usize = 15;

/// The ticket and title fields: optional, one line, for every workflow. The
/// form only passes what was typed on; the server trims and checks it.
fn label_fields() -> [ChooserField; 2] {
    [
        ChooserField::text(TICKET_FIELD)
            .limited(TICKET_MAX_CHARS)
            .described("task number in Jira, optional"),
        ChooserField::text(TITLE_FIELD)
            .limited(GENERATED_TITLE_MAX_CHARS)
            .described("a short title; without it the conductor gives one, optional"),
    ]
}

/// What was typed into the field `name`, as typed, unless it is empty.
fn typed_label(values: &[(String, String)], name: &str) -> Option<String> {
    values
        .iter()
        .find(|(field, _)| field == name)
        .map(|(_, value)| value.clone())
        .filter(|value| !value.trim().is_empty())
}

/// What the entry says when the server does not read workflow files and gave
/// no reason of its own.
const PATHS_REFUSED: &str = "this server does not read workflow files from its disk";

// ---------------------------------------------------------------------
// The form
// ---------------------------------------------------------------------

/// What an entry of the form creates.
#[derive(Debug, Clone)]
enum Entry {
    /// A workflow of the catalogue.
    Workflow(Box<WorkflowView>),
    /// A workflow file, typed.
    Path,
}

/// What the server said of a workflow file.
#[derive(Debug, Clone, PartialEq)]
pub enum PathVerdict {
    /// It loads: its name, its version and the inputs it declares.
    Valid {
        /// The definition's name.
        name: String,
        /// Its version.
        version: u32,
        /// Its declared inputs.
        inputs: Vec<WorkflowInputView>,
        /// The workspaces to choose a repository for.
        workspaces: Vec<WorkflowWorkspaceView>,
    },
    /// It does not: every violation.
    Invalid(Vec<String>),
    /// It could not be checked, for this reason.
    Failed(String),
}

/// The last path checked, and the verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct PathCheck {
    /// The absolute path that was sent.
    pub path: String,
    /// What came back.
    pub verdict: PathVerdict,
}

/// The new-task form while it is open — or remembered for the next `N`.
#[derive(Debug, Clone)]
pub struct NewTaskForm {
    chooser: Chooser,
    entries: Vec<Entry>,
    repositories: Vec<RepositoryView>,
    /// `Err(reason)` when the server does not read workflow files.
    path_access: Result<(), String>,
    check: Option<PathCheck>,
    /// The id of the task last made from this form, so that its success can
    /// clear what was remembered.
    submitted: Option<String>,
    branch_lists: BTreeMap<String, Result<Vec<String>, String>>,
    branch_reads: BTreeSet<String>,
    /// What the form says above its fields: the version note and the notices
    /// of a clone draft it was opened from.
    notes: Vec<String>,
}

/// The task *Clone* was chosen on: its id, and what its row shows for the
/// notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneSource {
    /// The task the draft is read from.
    pub task_id: String,
    /// What its row shows.
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BranchSlot {
    entry: usize,
    repository: String,
    workspace: WorkflowWorkspaceView,
    branch_field: String,
}

impl NewTaskForm {
    /// A form over the catalogue. `path_access` is `Err(reason)` when the
    /// `path…` entry must be greyed out.
    pub fn new(
        workflows: &WorkflowListResponse,
        repositories: &[RepositoryView],
        path_access: Result<(), String>,
    ) -> Self {
        let mut form = Self {
            chooser: Chooser::new(Vec::new()),
            entries: Vec::new(),
            repositories: repositories.to_vec(),
            path_access,
            check: None,
            submitted: None,
            branch_lists: BTreeMap::new(),
            branch_reads: BTreeSet::new(),
            notes: Vec::new(),
        };
        form.entries = workflows
            .workflows
            .iter()
            .map(|workflow| Entry::Workflow(Box::new(workflow.clone())))
            .chain(std::iter::once(Entry::Path))
            .collect();
        let first = form.first_available();
        form.chooser = Chooser::new(form.items())
            .with_inputs_layout()
            .confirming_submit()
            .selecting(first);
        form
    }

    /// A form over the catalogue opened from a clone draft: the draft's
    /// workflow is highlighted with the ticket, the title, the inputs and the
    /// repository and branch of each workspace in its fields. The form says
    /// when the workflow version differs from the one the source task ran,
    /// and every notice of the draft.
    pub fn from_draft(
        workflows: &WorkflowListResponse,
        repositories: &[RepositoryView],
        path_access: Result<(), String>,
        draft: &CloneDraft,
    ) -> Self {
        let mut form = Self::new(workflows, repositories, path_access);
        let launch = &draft.launch;
        let mut notes = Vec::new();
        if let Some(old) = draft
            .source_workflow_version
            .filter(|old| *old != launch.workflow_version)
        {
            notes.push(format!(
                "The new task uses {} v{}; the source task ran v{old}.",
                one_line(&launch.workflow_id),
                launch.workflow_version
            ));
        }
        notes.extend(draft.notices.iter().map(|notice| one_line(notice)));
        let entry = form.entries.iter().position(
            |entry| matches!(entry, Entry::Workflow(workflow) if workflow.name == launch.workflow_id),
        );
        match entry {
            Some(index) => {
                let mut items = form.items();
                fill_from_launch(&mut items[index], launch, &mut notes);
                form.chooser = Chooser::new(items)
                    .with_inputs_layout()
                    .confirming_submit()
                    .selecting(index);
            }
            None => notes.push(format!(
                "The workflow {} is not in the catalogue; choose another one.",
                one_line(&launch.workflow_id)
            )),
        }
        form.notes = notes;
        form
    }

    /// What the form says above its fields.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    /// The same form over a newer catalogue: what was typed stays where the
    /// entry and the field still exist.
    pub fn refreshed(
        mut self,
        workflows: &WorkflowListResponse,
        repositories: &[RepositoryView],
        path_access: Result<(), String>,
    ) -> Self {
        self.entries = workflows
            .workflows
            .iter()
            .map(|workflow| Entry::Workflow(Box::new(workflow.clone())))
            .chain(std::iter::once(Entry::Path))
            .collect();
        self.repositories = repositories.to_vec();
        self.path_access = path_access;
        self.branch_lists.clear();
        self.branch_reads.clear();
        let items = self.items();
        self.chooser = self.chooser.rebuilt(items);
        self
    }

    /// The list, the description and the fields.
    pub fn chooser(&self) -> &Chooser {
        &self.chooser
    }

    /// What was typed and not sent, line by line.
    pub fn draft_text(&self) -> String {
        self.chooser.draft_text()
    }

    /// The path checked last, and what the server said.
    pub fn path_check(&self) -> Option<&PathCheck> {
        self.check.as_ref()
    }

    /// The repositories the `repository` fields offer.
    pub fn repositories(&self) -> &[RepositoryView] {
        &self.repositories
    }

    /// The workspaces entry `entry` asks a repository for: a workflow's, or
    /// those of the workflow file once it was accepted.
    fn workspaces_of(&self, entry: usize) -> &[WorkflowWorkspaceView] {
        match self.entries.get(entry) {
            Some(Entry::Workflow(workflow)) => &workflow.workspaces,
            Some(Entry::Path) => match &self.check {
                Some(PathCheck {
                    verdict: PathVerdict::Valid { workspaces, .. },
                    ..
                }) => workspaces,
                _ => &[],
            },
            None => &[],
        }
    }

    fn branch_slots(&self) -> Vec<BranchSlot> {
        let mut slots = Vec::new();
        for entry in 0..self.entries.len() {
            let fields = self.chooser.fields_of(entry);
            for workspace in self.workspaces_of(entry) {
                let repository_field = repository_field_name(&workspace.name);
                let branch_field = branch_field_name(&workspace.name);
                let repository = fields
                    .iter()
                    .find(|field| field.name == repository_field)
                    .filter(|field| matches!(field.kind, FieldKind::Select(_)))
                    .map(|field| field.value().to_string());
                let has_branch = fields.iter().any(|field| field.name == branch_field);
                if let (Some(repository), true) = (repository, has_branch) {
                    slots.push(BranchSlot {
                        entry,
                        repository,
                        workspace: workspace.clone(),
                        branch_field,
                    });
                }
            }
        }
        slots
    }

    fn selected_branch_slots(&self) -> Vec<BranchSlot> {
        let selected = self.chooser.selected();
        let mut slots = self.branch_slots();
        slots.retain(|slot| slot.entry == selected);
        slots
    }

    /// After a key: a repository that changed gives its branch field the
    /// branch it starts from again and is read again; then every branch
    /// field shows what is known of its repository's branches. Returns the
    /// repositories of the highlighted entry that were never asked for, now
    /// marked as asked.
    fn after_key(&mut self, before: &[BranchSlot]) -> Vec<String> {
        let selected = self.chooser.selected();
        let slots = self.branch_slots();
        for slot in slots.iter().filter(|slot| slot.entry == selected) {
            let changed = before.iter().any(|earlier| {
                earlier.entry == slot.entry
                    && earlier.workspace.name == slot.workspace.name
                    && earlier.repository != slot.repository
            });
            if changed {
                let branch =
                    suggested_branch(&slot.workspace, &self.repositories, &slot.repository);
                self.chooser
                    .reset_field(slot.entry, &slot.branch_field, &branch);
                self.branch_lists.remove(&slot.repository);
                self.branch_reads.remove(&slot.repository);
            }
        }
        self.show_branch_lists(&slots);
        self.unasked_repositories(slots.iter().filter(|slot| slot.entry == selected))
    }

    fn unasked_repositories<'a>(
        &mut self,
        selected_slots: impl Iterator<Item = &'a BranchSlot>,
    ) -> Vec<String> {
        let mut unasked = Vec::new();
        for slot in selected_slots {
            let known = self.branch_lists.contains_key(&slot.repository)
                || self.branch_reads.contains(&slot.repository);
            if !known {
                self.branch_reads.insert(slot.repository.clone());
                unasked.push(slot.repository.clone());
            }
        }
        unasked
    }

    fn show_branch_lists(&mut self, slots: &[BranchSlot]) {
        for slot in slots {
            let suggestions = match self.branch_lists.get(&slot.repository) {
                Some(Ok(branches)) => branches.as_slice(),
                _ => &[],
            };
            self.chooser
                .set_field_suggestions(slot.entry, &slot.branch_field, suggestions);
        }
    }

    fn take_branch_list(&mut self, repository: &str, list: Result<Vec<String>, String>) {
        self.branch_reads.remove(repository);
        self.branch_lists.insert(repository.to_string(), list);
        let slots = self.branch_slots();
        self.show_branch_lists(&slots);
    }

    fn first_available(&self) -> usize {
        self.entries
            .iter()
            .position(|entry| match entry {
                Entry::Workflow(workflow) => workflow.valid,
                Entry::Path => self.path_access.is_ok(),
            })
            .unwrap_or(0)
    }

    /// The entries of the chooser: the workflows, then the path.
    fn items(&self) -> Vec<ChooserItem> {
        self.entries
            .iter()
            .map(|entry| match entry {
                Entry::Workflow(workflow) => workflow_item(workflow, &self.repositories),
                Entry::Path => {
                    path_item(&self.path_access, self.check.as_ref(), &self.repositories)
                }
            })
            .collect()
    }

    /// Puts the items together again, as when a path was checked.
    fn rebuild(&mut self) {
        let items = self.items();
        let chooser = std::mem::replace(&mut self.chooser, Chooser::new(Vec::new()));
        self.chooser = chooser.rebuilt(items);
    }

    /// The index of the path entry.
    fn path_index(&self) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| matches!(entry, Entry::Path))
    }
}

/// Puts the values of `launch` into the fields of `item`, the entry of its
/// workflow. A choice that is no longer offered is left as the form starts
/// it, and `notes` says so.
fn fill_from_launch(item: &mut ChooserItem, launch: &LaunchRequest, notes: &mut Vec<String>) {
    let mut values: Vec<(String, String)> = Vec::new();
    values.extend(
        launch
            .ticket
            .clone()
            .map(|ticket| (TICKET_FIELD.to_string(), ticket)),
    );
    values.extend(
        launch
            .title
            .clone()
            .map(|title| (TITLE_FIELD.to_string(), title)),
    );
    if let Value::Object(inputs) = &launch.inputs {
        values.extend(
            inputs
                .iter()
                .map(|(name, value)| (name.clone(), value_as_text(value))),
        );
    }
    for (workspace, choice) in &launch.workspaces {
        values.extend(
            choice
                .repository
                .clone()
                .map(|repository| (repository_field_name(workspace), repository)),
        );
        values.extend(
            choice
                .branch
                .clone()
                .map(|branch| (branch_field_name(workspace), branch)),
        );
    }
    for (name, value) in values {
        let Some(field) = item.fields.iter_mut().find(|field| field.name == name) else {
            continue;
        };
        *field = match &field.kind {
            FieldKind::Select(options) if !options.contains(&value) => {
                notes.push(format!(
                    "{}: '{}' is not a choice any more; choose again.",
                    one_line(field.label()),
                    one_line(&value)
                ));
                continue;
            }
            FieldKind::Suggest(_) => field.clone().starting_from(value),
            _ => field.clone().with_value(value),
        };
    }
}

/// How a workflow of the catalogue reads in the list and the description.
fn workflow_item(workflow: &WorkflowView, repositories: &[RepositoryView]) -> ChooserItem {
    let source = match workflow.source {
        WorkflowSource::BuiltIn => "built-in",
        WorkflowSource::Catalog => "from the catalogue",
        WorkflowSource::User => "user",
    };
    let mut lines = Vec::new();
    if let Some(description) = workflow
        .description
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        lines.push(description.trim().to_string());
    }
    let mut facts = vec![source.to_string()];
    if let Some(version) = workflow.version {
        facts.push(format!("version {version}"));
    }
    if workflow.overrides {
        facts.push("overrides another copy with this name".to_string());
    }
    lines.push(facts.join(" · "));
    if !workflow.workspaces.is_empty() {
        lines.push(format!(
            "Repositories: {}",
            workspaces_summary(&workflow.workspaces)
        ));
    }
    if !workflow.inputs.is_empty() {
        lines.push(format!("Inputs: {}", inputs_summary(&workflow.inputs)));
    }
    if !workflow.violations.is_empty() {
        lines.push(violations_text(&workflow.violations));
    }
    let item = ChooserItem::new(one_line(&workflow.name), lines.join("\n"));
    if !workflow.valid {
        let first = workflow
            .violations
            .first()
            .map(|violation| one_line(violation))
            .unwrap_or_else(|| "the definition is not valid".to_string());
        return item.unavailable(format!("the definition is invalid: {first}"));
    }
    if workflow.version.is_none() {
        return item.unavailable("the definition does not load");
    }
    form_fields(&workflow.inputs, &workflow.workspaces, repositories)
        .into_iter()
        .fold(item, ChooserItem::with_field)
}

/// The fields of a workflow's form, in the order they stand on the screen:
/// ticket, title, the workspaces each as a repository followed by its branch,
/// the inputs and last the main text field, which takes the rest of the room.
fn form_fields(
    inputs: &[WorkflowInputView],
    workspaces: &[WorkflowWorkspaceView],
    repositories: &[RepositoryView],
) -> Vec<ChooserField> {
    let mut fields = workflow_input_fields(inputs);
    let main = chooser::main_field_of(&fields).map(|index| fields.remove(index));
    label_fields()
        .into_iter()
        .chain(workspace_fields(workspaces, repositories))
        .chain(fields)
        .chain(main)
        .collect()
}

/// `code, docs`: the workspaces to choose a repository for.
fn workspaces_summary(workspaces: &[WorkflowWorkspaceView]) -> String {
    workspaces
        .iter()
        .map(|workspace| one_line(&workspace.name))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `ticket_id*, repository, dry_run`: the inputs, required ones starred.
fn inputs_summary(inputs: &[WorkflowInputView]) -> String {
    inputs
        .iter()
        .map(|input| {
            let star = if input.required && input.default.is_none() {
                "*"
            } else {
                ""
            };
            format!("{}{star}", one_line(&input.name))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Every violation, numbered: the verdict of `narsor validate`.
fn violations_text(violations: &[String]) -> String {
    let mut text = format!(
        "✗ the definition is invalid — violations: {}",
        violations.len()
    );
    for (index, violation) in violations.iter().enumerate() {
        text.push_str(&format!("\n{}. {}", index + 1, sanitize(violation)));
    }
    text
}

/// The entry that takes a workflow file.
fn path_item(
    access: &Result<(), String>,
    check: Option<&PathCheck>,
    repositories: &[RepositoryView],
) -> ChooserItem {
    let mut item = ChooserItem::new(PATH_LABEL, path_description(check)).with_field(
        ChooserField::text(PATH_FIELD)
            .required()
            .described("absolute path of a .yaml file on the server disk"),
    );
    if let Err(reason) = access {
        let reason = match reason.trim() {
            "" => PATHS_REFUSED.to_string(),
            reason => one_line(reason),
        };
        return item.unavailable(reason);
    }
    if let Some(PathCheck {
        verdict: PathVerdict::Valid {
            inputs, workspaces, ..
        },
        ..
    }) = check
    {
        // Only once the file is accepted: until then `Enter` on the path asks
        // the server to check it, as the path is the last field.
        item = form_fields(inputs, workspaces, repositories)
            .into_iter()
            .fold(item, ChooserItem::with_field);
    }
    item
}

fn path_description(check: Option<&PathCheck>) -> String {
    match check.map(|check| &check.verdict) {
        None => {
            "A workflow from a file on the server disk. Type an absolute path and press Enter: \
                 the file is checked the way `narsor validate` checks it, and when it is valid, \
                 its inputs appear."
                .to_string()
        }
        Some(PathVerdict::Valid {
            name,
            version,
            inputs,
            workspaces,
        }) => {
            let mut text = format!("✓ {} v{version} — the definition is valid.", one_line(name));
            if !workspaces.is_empty() {
                text.push_str(&format!(
                    "\nRepositories: {}",
                    workspaces_summary(workspaces)
                ));
            }
            if !inputs.is_empty() {
                text.push_str(&format!("\nInputs: {}", inputs_summary(inputs)));
            }
            text.push_str("\nFill in the inputs and press Enter to create the task.");
            text
        }
        Some(PathVerdict::Invalid(violations)) => violations_text(violations),
        Some(PathVerdict::Failed(reason)) => {
            format!("✗ could not check the file: {}", sanitize(reason))
        }
    }
}

/// `path` as an absolute path: `~/` is the home directory, a relative one is
/// taken from the directory the interface runs in. The server reads files from
/// its own disk and has its own idea of "here"; what is sent is never relative.
pub fn absolute_path(path: &str) -> String {
    let path = path.trim();
    let expanded = match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => std::path::PathBuf::from(home).join(rest),
        _ => std::path::PathBuf::from(path),
    };
    std::path::absolute(&expanded)
        .map(|absolute| absolute.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string())
}

// ---------------------------------------------------------------------
// What is sent
// ---------------------------------------------------------------------

/// How a task is created.
#[derive(Debug, Clone, PartialEq)]
pub enum CreateHow {
    /// A workflow of the catalogue: `POST /control/v1/tasks`.
    Catalogue(Box<CreateTaskRequest>),
    /// A workflow file: the local façade, `POST /tasks`, which resolves and
    /// seals the file.
    Path {
        /// The absolute path of the definition.
        workflow: String,
        /// The inputs.
        inputs: Map<String, Value>,
        /// What was chosen for the workspaces, by workspace name.
        workspaces: BTreeMap<String, WorkspaceRequest>,
        /// The ticket as typed, if any.
        ticket: Option<String>,
        /// The title as typed, if any.
        title: Option<String>,
    },
}

/// A task being created: the id it will have, made before the first attempt,
/// and what every attempt sends.
#[derive(Debug, Clone, PartialEq)]
pub struct Outgoing {
    /// The id of the task, the same in every attempt.
    pub task_id: String,
    /// What the row shows.
    pub title: String,
    /// The workflow it runs, for the details of the row.
    pub workflow: String,
    /// The inputs it is created with, for the details of the row.
    pub inputs: Map<String, Value>,
    /// What is sent.
    pub send: CreateHow,
    attempts: u8,
    retry_at: Option<Instant>,
}

impl Outgoing {
    /// How many times it was sent.
    pub fn attempts(&self) -> u8 {
        self.attempts
    }
}

/// The title a task being sent has until the server gives it one: its first
/// text input as declared — the ticket, usually — else the workflow's name.
fn title_for(workflow: &str, inputs: &[WorkflowInputView], values: &Map<String, Value>) -> String {
    let first_given = |kinds: &[WorkflowInputType]| {
        inputs
            .iter()
            .filter(|input| kinds.contains(&input.input_type))
            .find_map(|input| values.get(&input.name).and_then(Value::as_str))
            .filter(|text| !text.trim().is_empty())
    };
    first_given(&[WorkflowInputType::String])
        .or_else(|| first_given(&[WorkflowInputType::Text]))
        .and_then(|text| text.trim().lines().next())
        .map_or_else(|| workflow.to_string(), |line| line.trim().to_string())
}

fn new_task_id() -> String {
    format!("task-{}", uuid::Uuid::new_v4().simple())
}

// ---------------------------------------------------------------------
// The application's part
// ---------------------------------------------------------------------

impl TaskApp {
    /// The open new-task form.
    pub fn new_task_form(&self) -> Option<&NewTaskForm> {
        match &self.view {
            View::NewTask(form) => Some(form),
            _ => None,
        }
    }

    /// What was typed in the form and left with `Esc`, kept for the next `N`.
    pub fn remembered_new_task(&self) -> Option<&NewTaskForm> {
        self.new_task_memory.as_ref()
    }

    /// Reads the branches from `source` in place of the client: what a test
    /// of the reads sets.
    #[must_use]
    pub fn with_branch_source(mut self, source: Arc<dyn BranchSource>) -> Self {
        self.branch_source = source;
        self
    }

    pub(super) fn start_branch_reads(&mut self, repositories: &[String]) {
        for repository in repositories {
            let source = Arc::clone(&self.branch_source);
            let id = repository.clone();
            self.background
                .start(JobKey::Branches(repository.clone()), async move {
                    let read = source.read_branches(&id).await;
                    Outcome::new(move |app: &mut TaskApp| app.on_branches_read(&id, read))
                });
        }
    }

    fn on_branches_read(&mut self, repository: &str, read: Result<Vec<String>, ClientError>) {
        // A remote that cannot be listed is not a server that cannot be
        // reached: only a lost connection counts against the connection.
        if let Err(error @ ClientError::Unavailable(_)) = &read {
            self.note_transport(error);
        }
        let (list, failure) = match read {
            Ok(branches) => (Ok(branches), None),
            Err(error) => {
                let reason = failure_reason(&error);
                (Err(reason.clone()), Some(reason))
            }
        };
        let form = match &mut self.view {
            View::NewTask(form) => Some(&mut **form),
            _ => self.new_task_memory.as_mut(),
        };
        let Some(form) = form else {
            return;
        };
        form.take_branch_list(repository, list);
        if let Some(reason) = failure {
            if matches!(self.view, View::NewTask(_)) {
                self.notify(
                    Severity::Warning,
                    format!(
                        "could not load the branches of the repository {} ({}) — the branch field becomes text",
                        one_line(repository),
                        reason
                    ),
                );
            }
        }
    }

    /// The tasks being created that the server has not confirmed.
    pub fn outgoing(&self) -> &[Outgoing] {
        &self.outbox
    }

    /// What a pending row will send, for its details.
    pub(super) fn send_data(&self, task_id: &str) -> Option<&Outgoing> {
        self.outbox
            .iter()
            .find(|outgoing| outgoing.task_id == task_id)
    }

    /// Why a workflow path cannot be offered, or `Ok` when it can.
    fn path_access(&self) -> Result<(), String> {
        match &self.capabilities {
            Some(capabilities) if capabilities.workflow_paths => Ok(()),
            Some(capabilities) => Err(capabilities
                .workflow_paths_reason
                .clone()
                .unwrap_or_else(|| PATHS_REFUSED.to_string())),
            None => Err("the server has not given its capabilities yet".to_string()),
        }
    }

    /// `N`, after the catalogue and the repositories were read: opens the form
    /// over the details. What was typed the last time is still in it. Returns
    /// the read of the branches of the repositories the form starts on.
    pub fn open_new_task(
        &mut self,
        workflows: WorkflowListResponse,
        repositories: RepositoryListResponse,
    ) -> Request {
        let access = self.path_access();
        let mut form = match self.new_task_memory.take() {
            Some(remembered) => {
                remembered.refreshed(&workflows, &repositories.repositories, access)
            }
            None => NewTaskForm::new(&workflows, &repositories.repositories, access),
        };
        let unasked = form.unasked_repositories(form.selected_branch_slots().iter());
        self.show_new_task(form);
        Self::reading(unasked)
    }

    /// *Clone*, after the catalogue, the repositories and the clone draft
    /// were read: opens the form filled from the draft. Opening from a draft
    /// replaces the remembered new-task form — the owner chose to clone, so
    /// what was typed for `N` before is given up. A draft the server refused
    /// opens no form; the bar says why. Returns the read of the branches of
    /// the repositories the form starts on.
    pub fn open_clone(
        &mut self,
        source: &CloneSource,
        workflows: WorkflowListResponse,
        repositories: RepositoryListResponse,
        draft: Result<CloneDraft, ClientError>,
    ) -> Request {
        let draft = match draft {
            Ok(draft) => draft,
            Err(error) => {
                self.note_transport(&error);
                let (severity, text) =
                    super::actions::refusal_notice(&one_line(&source.title), "clone", &error);
                self.notify(severity, text);
                return Request::None;
            }
        };
        let access = self.path_access();
        let mut form =
            NewTaskForm::from_draft(&workflows, &repositories.repositories, access, &draft);
        self.new_task_memory = None;
        let unasked = form.unasked_repositories(form.selected_branch_slots().iter());
        self.show_new_task(form);
        self.sync_new_task_draft();
        Self::reading(unasked)
    }

    /// The read *Clone* started is back: opens the form filled from the
    /// draft, or the bar says why not.
    pub(super) fn on_clone_read(
        &mut self,
        source: &CloneSource,
        workflows: Result<WorkflowListResponse, ClientError>,
        repositories: Result<RepositoryListResponse, ClientError>,
        draft: Result<CloneDraft, ClientError>,
    ) {
        let workflows = match workflows {
            Ok(workflows) => workflows,
            Err(error) => {
                self.note_transport(&error);
                self.notify(
                    Severity::Error,
                    format!(
                        "{}: clone — could not load the workflow catalogue ({})",
                        one_line(&source.title),
                        failure_reason(&error)
                    ),
                );
                return;
            }
        };
        let repositories = repositories.unwrap_or_else(|error| {
            self.notify(
                Severity::Warning,
                format!(
                    "could not load the repositories ({}) — the repository field becomes text",
                    failure_reason(&error)
                ),
            );
            RepositoryListResponse {
                repositories: Vec::new(),
                unreadable: Vec::new(),
            }
        });
        if let Request::ReadBranches(unasked) =
            self.open_clone(source, workflows, repositories, draft)
        {
            self.start_branch_reads(&unasked);
        }
    }

    /// The request that reads the branches of `repositories`, or none.
    fn reading(repositories: Vec<String>) -> Request {
        if repositories.is_empty() {
            Request::None
        } else {
            Request::ReadBranches(repositories)
        }
    }

    pub(super) fn show_new_task(&mut self, form: NewTaskForm) {
        self.enter_view(View::NewTask(Box::new(form)), Focus::Details);
    }

    /// The read `N` started is back: opens the form over it. Without an
    /// answer the form of the last time opens as it was, or the bar says why
    /// not.
    pub(super) fn on_new_task_read(
        &mut self,
        workflows: Result<WorkflowListResponse, ClientError>,
        repositories: Result<RepositoryListResponse, ClientError>,
    ) {
        match workflows {
            Ok(workflows) => {
                let repositories = repositories.unwrap_or_else(|error| {
                    self.notify(
                        Severity::Warning,
                        format!(
                            "could not load the repositories ({}) — the repository field becomes text",
                            failure_reason(&error)
                        ),
                    );
                    RepositoryListResponse {
                        repositories: Vec::new(),
                        unreadable: Vec::new(),
                    }
                });
                if let Request::ReadBranches(unasked) = self.open_new_task(workflows, repositories)
                {
                    self.start_branch_reads(&unasked);
                }
            }
            Err(error) => {
                self.note_transport(&error);
                match self.new_task_memory.take() {
                    Some(remembered) => {
                        self.show_new_task(remembered);
                        self.notify(
                            Severity::Warning,
                            format!(
                                "the workflow catalogue from a moment ago: could not load it ({})",
                                failure_reason(&error)
                            ),
                        );
                    }
                    None => self.notify(
                        Severity::Error,
                        format!(
                            "new task: could not load the workflow catalogue ({})",
                            failure_reason(&error)
                        ),
                    ),
                }
            }
        }
    }

    /// `Esc`: closes the form, remembering what was typed, and gives the
    /// details back to the task that was selected.
    fn close_new_task(&mut self) {
        let View::NewTask(form) = self.leave_view() else {
            return;
        };
        self.new_task_memory = Some(*form);
        self.sync_new_task_draft();
    }

    /// Keeps the unsent data of the form true to what the form holds, so that
    /// leaving asks first.
    fn sync_new_task_draft(&mut self) {
        let text = match &self.view {
            View::NewTask(form) => form.draft_text(),
            _ => self
                .new_task_memory
                .as_ref()
                .map(NewTaskForm::draft_text)
                .unwrap_or_default(),
        };
        self.detail.set_draft(DRAFT_KEY, text);
    }

    /// A key while the form is open: the chooser's own, then what it chose.
    pub(super) fn on_new_task_key(&mut self, key: KeyEvent) -> Request {
        let confirming = matches!(&self.view, View::NewTask(form) if form.chooser.is_confirming());
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) && !confirming {
            self.focus = Focus::List;
            return Request::None;
        }
        let View::NewTask(form) = &mut self.view else {
            return Request::None;
        };
        if !form.chooser.is_typing() {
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
        let slots_before = form.selected_branch_slots();
        let action = form.chooser.on_key(key);
        let unasked = form.after_key(&slots_before);
        let request = match action {
            ChooserAction::None | ChooserAction::Cleared => Self::reading(unasked),
            ChooserAction::Cancel => {
                self.close_new_task();
                Request::None
            }
            ChooserAction::Blocked(reason) => {
                self.notify(Severity::Warning, one_line(&reason));
                Request::None
            }
            ChooserAction::Submit(submission) => self.submit_new_task(&submission),
        };
        self.sync_new_task_draft();
        request
    }

    /// A notch or a click on the form's list of workflows: the highlight
    /// moves to the entry, and what a key that moves it sets off follows —
    /// the branches of its repositories are read. Nothing is sent.
    pub(super) fn on_new_task_mouse(&mut self, mouse: ListMouse, column: u16, row: u16) -> Request {
        let View::NewTask(form) = &mut self.view else {
            return Request::None;
        };
        let slots_before = form.selected_branch_slots();
        if !form.chooser.on_mouse(mouse, column, row) {
            return Request::None;
        }
        let unasked = form.after_key(&slots_before);
        self.sync_new_task_draft();
        Self::reading(unasked)
    }

    /// A paste while the form has the keys: into the field being typed in,
    /// kept as the draft, never sent.
    pub(super) fn on_new_task_paste(&mut self, pasted: &str) {
        let View::NewTask(form) = &mut self.view else {
            return;
        };
        if form.chooser.paste(pasted) {
            self.sync_new_task_draft();
        }
    }

    /// The context whose keys apply while the form is open.
    pub(super) fn new_task_context(&self) -> Option<Context> {
        match &self.view {
            View::NewTask(form) => Some(chooser_context(&form.chooser)),
            _ => None,
        }
    }

    /// `Enter` on an entry that passed the chooser's own checks. A path that
    /// was not checked yet is checked first; anything else is sent.
    fn submit_new_task(&mut self, submission: &chooser::Submission) -> Request {
        let View::NewTask(form) = &mut self.view else {
            return Request::None;
        };
        let Some(entry) = form.entries.get(submission.index).cloned() else {
            return Request::None;
        };
        let workspaces =
            workspace_choices(form.workspaces_of(submission.index), &submission.values);
        let (workflow, declared, how_for) = match entry {
            Entry::Workflow(workflow) => {
                let Some(version) = workflow.version else {
                    return Request::None;
                };
                let name = workflow.name.clone();
                let declared = workflow.inputs.clone();
                (name.clone(), declared, Sending::Catalogue { name, version })
            }
            Entry::Path => {
                let typed = submission
                    .values
                    .iter()
                    .find(|(name, _)| name == PATH_FIELD)
                    .map(|(_, value)| absolute_path(value))
                    .unwrap_or_default();
                match &form.check {
                    Some(PathCheck {
                        path,
                        verdict: PathVerdict::Valid { name, inputs, .. },
                    }) if *path == typed => {
                        (name.clone(), inputs.clone(), Sending::Path { path: typed })
                    }
                    _ => return Request::ValidatePath(typed),
                }
            }
        };
        let inputs = match workflow_input_values(&declared, &submission.values) {
            Ok(inputs) => inputs,
            Err(problem) => {
                form.chooser
                    .set_field_error(submission.index, &problem.field, problem.message);
                return Request::None;
            }
        };
        if !self.mutation_allowed() {
            return Request::None;
        }
        let title = title_for(&workflow, &declared, &inputs);
        let ticket_typed = typed_label(&submission.values, TICKET_FIELD);
        let title_typed = typed_label(&submission.values, TITLE_FIELD);
        let task_id = new_task_id();
        let send = match how_for {
            Sending::Catalogue { name, version } => {
                CreateHow::Catalogue(Box::new(CreateTaskRequest {
                    task_id: Some(task_id.clone()),
                    backend_id: None,
                    launch: LaunchRequest {
                        workflow_id: name,
                        workflow_version: version,
                        inputs: Value::Object(inputs.clone()),
                        workspaces,
                        profile: None,
                        harness: None,
                        resources: None,
                        ticket: ticket_typed,
                        title: title_typed,
                    },
                }))
            }
            Sending::Path { path } => CreateHow::Path {
                workflow: path,
                inputs: inputs.clone(),
                workspaces,
                ticket: ticket_typed,
                title: title_typed,
            },
        };
        self.begin_sending(Outgoing {
            task_id,
            title,
            workflow,
            inputs,
            send,
            attempts: 0,
            retry_at: None,
        })
    }

    /// The form leaves for the task list with its row at the end, selected;
    /// what was typed is kept until the server has the task.
    fn begin_sending(&mut self, outgoing: Outgoing) -> Request {
        let id = outgoing.task_id.clone();
        if let View::NewTask(mut form) = self.leave_view() {
            form.submitted = Some(id.clone());
            self.new_task_memory = Some(*form);
        }
        let row = PendingRow {
            task_id: id.clone(),
            title: outgoing.title.clone(),
            state: PendingState::Sending,
            reason: None,
        };
        self.change_list(|list| list.push_pending(row));
        self.detail
            .set_draft(&id, format!("sending: {}", outgoing.title));
        self.outbox.push(outgoing);
        self.sync_new_task_draft();
        Request::SendTask(id)
    }

    /// One attempt to create the task `id`, with the id and the request it was
    /// made with.
    pub(super) async fn send_task(&mut self, id: &str) {
        let Some(outgoing) = self
            .outbox
            .iter()
            .find(|outgoing| outgoing.task_id == id)
            .cloned()
        else {
            return;
        };
        let result = match &outgoing.send {
            CreateHow::Catalogue(request) => self.client.create_control_task(request).await,
            CreateHow::Path {
                workflow,
                inputs,
                workspaces,
                ticket,
                title,
            } => self
                .client
                .start_task_request(&StartTaskRequest {
                    task_id: outgoing.task_id.clone(),
                    workflow: workflow.clone(),
                    inputs: inputs.clone(),
                    workspaces: workspaces.clone(),
                    ticket: ticket.clone(),
                    title: title.clone(),
                })
                .await
                .map(|started| started.task),
        };
        match result {
            Ok(task) => self.task_sent(&outgoing, task),
            Err(error) if is_transport(&error) => self.task_lost(id, &error),
            Err(error) => self.task_refused(&outgoing, &error),
        }
    }

    /// The server has the task: its row is the server's, at the end of the
    /// list, selected, and what was kept for the form is not needed.
    fn task_sent(&mut self, outgoing: &Outgoing, task: TaskSummary) {
        self.outbox
            .retain(|known| known.task_id != outgoing.task_id);
        self.detail.set_draft(&outgoing.task_id, "");
        self.change_list(|list| list.append(task));
        if self
            .new_task_memory
            .as_ref()
            .is_some_and(|form| form.submitted.as_deref() == Some(outgoing.task_id.as_str()))
        {
            self.new_task_memory = None;
            self.sync_new_task_draft();
        }
        self.notify(
            Severity::Success,
            format!("{}: task created", one_line(&outgoing.title)),
        );
    }

    /// Forgets what a read of the list proved the server has: a task whose
    /// answer was lost is on the list, so there is nothing to send again and
    /// nothing unsent to protect.
    pub(super) fn settle_outbox(&mut self) {
        let settled: Vec<String> = self
            .outbox
            .iter()
            .filter(|outgoing| {
                self.list
                    .tasks()
                    .iter()
                    .any(|task| task.task_id.as_str() == outgoing.task_id)
            })
            .map(|outgoing| outgoing.task_id.clone())
            .collect();
        for id in settled {
            self.outbox.retain(|outgoing| outgoing.task_id != id);
            self.detail.set_draft(&id, "");
            if self
                .new_task_memory
                .as_ref()
                .is_some_and(|form| form.submitted.as_deref() == Some(id.as_str()))
            {
                self.new_task_memory = None;
            }
        }
        self.sync_new_task_draft();
    }

    /// The answer did not come: the server may have the task or not. The first
    /// time the same request is sent again soon; the second time it stays
    /// unsent, with its data, for the operator to send again.
    fn task_lost(&mut self, id: &str, error: &ClientError) {
        self.note_transport(error);
        let now = Instant::now();
        let reason = failure_reason(error);
        let Some(outgoing) = self
            .outbox
            .iter_mut()
            .find(|outgoing| outgoing.task_id == id)
        else {
            return;
        };
        outgoing.attempts = outgoing.attempts.saturating_add(1);
        let title = one_line(&outgoing.title);
        if outgoing.attempts < 2 {
            outgoing.retry_at = Some(now + RETRY_AFTER);
            self.list.set_pending(id, PendingState::Sending, None);
            self.notify(
                Severity::Warning,
                format!("{title}: no answer ({reason}) — sending again with the same id"),
            );
        } else {
            outgoing.retry_at = None;
            self.list
                .set_pending(id, PendingState::NotSent, Some(reason.clone()));
            let key = keymap::key_of(Context::Details, Action::RetrySend).unwrap_or_default();
            self.notify(
                Severity::Error,
                format!(
                "{title}: not sent ({reason}) — open the task and press {key} to send again with the same id"
                ),
            );
        }
    }

    /// The server said no — not a lost answer: the row goes, the form comes
    /// back as it was.
    fn task_refused(&mut self, outgoing: &Outgoing, error: &ClientError) {
        self.outbox
            .retain(|known| known.task_id != outgoing.task_id);
        self.change_list(|list| list.remove_pending(&outgoing.task_id));
        self.detail.set_draft(&outgoing.task_id, "");
        if let Some(form) = self.new_task_memory.take() {
            self.show_new_task(form);
            self.sync_new_task_draft();
        }
        self.notify(
            Severity::Error,
            format!(
                "{}: the server rejected the task — {}",
                one_line(&outgoing.title),
                super::actions::refusal_reason(error)
            ),
        );
    }

    /// Sends again what a lost answer left waiting, once its moment came.
    /// Returns whether anything was sent.
    pub async fn retry_outgoing_if_due(&mut self, now: Instant) -> bool {
        let due: Vec<String> = self
            .outbox
            .iter()
            .filter(|outgoing| outgoing.retry_at.is_some_and(|at| at <= now))
            .map(|outgoing| outgoing.task_id.clone())
            .collect();
        for id in &due {
            if let Some(outgoing) = self
                .outbox
                .iter_mut()
                .find(|outgoing| outgoing.task_id == *id)
            {
                outgoing.retry_at = None;
            }
            super::problems::labeled(format!("resend new task {id}"), self.send_task(id)).await;
        }
        !due.is_empty()
    }

    /// When the next automatic attempt is due.
    pub fn next_outgoing_due(&self) -> Option<Instant> {
        self.outbox
            .iter()
            .filter_map(|outgoing| outgoing.retry_at)
            .min()
    }

    /// `r`: sends the selected task again, with its id, when it did not get
    /// through.
    pub(super) fn retry_selected(&mut self) -> Request {
        let Some(row) = self.list.selected_pending().cloned() else {
            self.notify(
                Severity::Warning,
                "send again: the selected task is on the server — there is nothing to send again",
            );
            return Request::None;
        };
        if row.state == PendingState::Sending {
            self.notify(
                Severity::Warning,
                format!("{}: sending in progress", one_line(&row.title)),
            );
            return Request::None;
        }
        if !self.mutation_allowed() {
            return Request::None;
        }
        if let Some(outgoing) = self
            .outbox
            .iter_mut()
            .find(|outgoing| outgoing.task_id == row.task_id)
        {
            // One attempt by hand: if it is lost, the row stays unsent.
            outgoing.attempts = 1;
            outgoing.retry_at = None;
        }
        self.list
            .set_pending(&row.task_id, PendingState::Sending, None);
        Request::SendTask(row.task_id)
    }

    /// Asks the server for the verdict on a workflow file and shows it.
    pub(super) async fn validate_path(&mut self, path: &str) {
        let result = self.client.control_validate_workflow(path).await;
        self.on_path_checked(path, result);
    }

    /// Takes the verdict on `path` in: the full list of violations goes to the
    /// description of the entry, a definition that loads brings its inputs.
    pub fn on_path_checked(
        &mut self,
        path: &str,
        result: Result<ValidateWorkflowResponse, ClientError>,
    ) {
        if let Err(error) = &result {
            self.note_transport(error);
        }
        let View::NewTask(form) = &mut self.view else {
            return;
        };
        let verdict = match result {
            Ok(ValidateWorkflowResponse {
                valid: true,
                name,
                version,
                inputs,
                workspaces,
                ..
            }) => match (name, version) {
                (Some(name), Some(version)) => PathVerdict::Valid {
                    name,
                    version,
                    inputs,
                    workspaces,
                },
                _ => PathVerdict::Failed(
                    "the server gave neither the name nor the version of the definition"
                        .to_string(),
                ),
            },
            Ok(response) => PathVerdict::Invalid(response.violations),
            Err(error) => PathVerdict::Failed(failure_reason(&error)),
        };
        let complaint = match &verdict {
            PathVerdict::Valid { .. } => None,
            PathVerdict::Invalid(violations) => Some(format!(
                "the definition is invalid — violations: {} (the full list is in the description)",
                violations.len()
            )),
            PathVerdict::Failed(reason) => Some(one_line(reason)),
        };
        form.check = Some(PathCheck {
            path: path.to_string(),
            verdict,
        });
        form.rebuild();
        if let (Some(complaint), Some(index)) = (complaint, form.path_index()) {
            form.chooser.set_field_error(index, PATH_FIELD, complaint);
            // The full list of violations is in the description, which the
            // layout of the inputs folds away: show the list again.
            form.chooser.leave_fields();
        }
        self.sync_new_task_draft();
    }
}

/// How a task is created, before its id exists.
enum Sending {
    Catalogue { name: String, version: u32 },
    Path { path: String },
}

// ---------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------

/// Draws the form into `area`: a frame titled `New task`, lit while
/// `focused`, and in it where the task will land, then the chooser.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    form: &mut NewTaskForm,
    styles: &Styles,
    focused: bool,
) {
    let inner = styles.render_panel(frame, area, " New task ", focused);
    let width = usize::from(inner.width).max(1);
    let note_rows: usize = form
        .notes
        .iter()
        .map(|note| note.chars().count().div_ceil(width).max(1))
        .sum();
    let note_rows = u16::try_from(note_rows).unwrap_or(u16::MAX);
    let [header, notes, body] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(note_rows),
        Constraint::Min(3),
    ])
    .areas(inner);
    let line = Line::styled("→ goes to the end of the queue", styles.of(Role::Done));
    frame.render_widget(Paragraph::new(line), header);
    let lines: Vec<Line> = form
        .notes
        .iter()
        .map(|note| Line::styled(note.clone(), styles.of(Role::Attention)))
        .collect();
    frame.render_widget(
        Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: false }),
        notes,
    );
    render_chooser(frame, body, &mut form.chooser, styles, focused);
}

/// The chooser of the form: with the keys in the fields the form lays them
/// out itself; on the list the chooser draws the list and the description of
/// the entry.
pub fn render_chooser(
    frame: &mut Frame,
    area: Rect,
    chooser: &mut Chooser,
    styles: &Styles,
    focused: bool,
) {
    if chooser.fields_focused() {
        // The list folds into a strip that takes no click.
        chooser.forget_drawn();
        layout::render(frame, area, chooser, styles, focused);
    } else {
        chooser::render(frame, area, chooser, styles, focused);
    }
}

/// The details of a task that is being sent or was not: where it stands, what
/// is kept and how to send it again.
pub fn render_pending(
    frame: &mut Frame,
    area: Rect,
    row: &PendingRow,
    outgoing: Option<&Outgoing>,
    styles: &Styles,
) {
    let text = row.text();
    let role = text.icon.role();
    let mut lines = vec![
        Line::styled(
            fit_cells(&one_line(&row.title), usize::from(area.width)),
            styles.strong(Role::Calm),
        ),
        Line::from(vec![
            Span::styled(
                format!("{} {}", text.icon.glyph(), text.label),
                styles.of(role),
            ),
            Span::styled(format!(" · {}", row.task_id), styles.of(Role::Done)),
        ]),
        Line::raw(""),
    ];
    match row.state {
        PendingState::Sending => lines.push(Line::raw(
            "The server has not confirmed the task yet. Sending it again with the same id, so \
             a second one is not created.",
        )),
        PendingState::NotSent => {
            let reason = row
                .reason
                .as_deref()
                .map(one_line)
                .unwrap_or_else(|| "no answer".to_string());
            lines.push(Line::styled(
                format!("Not sent: {reason}"),
                styles.of(Role::Problem),
            ));
            let key = keymap::key_of(Context::Details, Action::RetrySend).unwrap_or_default();
            lines.push(Line::raw(format!(
                "The data was kept. Open the task and press {key} to send it once more with \
                 the same id — if the server already has it, a second one is not created."
            )));
        }
    }
    if let Some(outgoing) = outgoing {
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled("workflow  ", styles.of(Role::Done)),
            Span::raw(one_line(&outgoing.workflow)),
        ]));
        lines.push(Line::styled("inputs", styles.of(Role::Done)));
        if outgoing.inputs.is_empty() {
            lines.push(Line::styled("  none", styles.of(Role::Done)));
        }
        for (name, value) in &outgoing.inputs {
            let value = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            lines.push(Line::raw(format!(
                "  {} = {}",
                one_line(name),
                one_line(&value)
            )));
        }
    }
    frame.render_widget(
        Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: false }),
        area,
    );
}
