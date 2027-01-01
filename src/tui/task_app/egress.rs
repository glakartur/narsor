//! Egress in the view menu: the task egress allowlist of the instance, the
//! switch that turns the filter on and off, and the blocked attempts.
//!
//! ```text
//! ╭▸ Egress · filter on ─────────────────────────────────────────────────╮
//! │                                                                      │
//! │ Filter: on — o turns it off                                          │
//! │                                                                      │
//! │ Own entries (2)                                                      │
//! │ ▸ api.example-model.com                                              │
//! │   git.internal.example:22                                            │
//! │ Set entries (1, read only)                                           │
//! │   team: pypi.org                                                     │
//! │                                                                      │
//! │ Blocked attempts (1)                                                 │
//! │ TASK          TARGET                          PORT KIND  COUNT       │
//! │ t-1           other.example.com                443 tls       3       │
//! ╰──────────────────────────────────────────────────────────────────────╯
//! ```
//!
//! * The view takes the whole body, like Repositories, and waits in its slot
//!   while another view is shown. Every read is a keyed background job: the
//!   first one opens the view ([`super::background::OpeningKind::Egress`]),
//!   later ones ([`JobKey::Reload`]) come with each read of the task list and
//!   after a change, and never touch a window that is open over the view.
//! * `a` opens a one-line input. What is typed is read with
//!   [`parse_shorthand`], the same rules as `narsor-cli`; what it refuses is
//!   shown under the input, which stays open.
//! * `d` asks `y` / `n` before it removes the selected own entry. The window
//!   names the entry, not its place, so a read that arrives while it is open
//!   cannot make it remove another one. A set entry comes from a catalog set
//!   and changes only there: it is dimmed, shows the set prefix and `d` only
//!   says so.
//! * `o` turns the filter on or off. While the platform administrator
//!   requires it, the view says "required" and `o` changes nothing.
//! * Every change replaces the own settings in one write
//!   (`PUT /control/v1/task-egress`) based on the revision the view shows. A
//!   write runs as the job [`JobKey::EgressWrite`], one at a time; a write
//!   the server refuses because the settings changed elsewhere reads them
//!   again.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use narsor_model::domain::task_egress::parse_shorthand;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::api::ClientError;
use crate::controller_protocol::{
    EgressAppliesTo, EgressAttemptKind, EgressAttemptView, EgressAttemptsView, EgressEntryForm,
    SetTaskEgressRequest, TaskEgressView,
};

use super::super::keymap::{self, Action, Context};
use super::super::scroll::one_line;
use super::super::style::{Role, Styles};
use super::actions::{Confirmation, Confirmed, Overlay};
use super::background::{JobKey, OpeningKind, Outcome};
use super::detail::{cells, fit_cells};
use super::notify::Severity;
use super::{failure_reason, Focus, Request, TaskApp, View};

/// The key the text of the input is kept under in
/// [`DetailState::set_draft`](super::DetailState::set_draft); not a task id.
pub const DRAFT_KEY: &str = "·egress";

/// What a local controller is told: the filter exists only in task Pods.
pub const KUBERNETES_ONLY: &str = "The egress filter applies only to tasks on Kubernetes.";

/// The longest text the input takes: more than any valid entry.
const INPUT_LIMIT: usize = 512;

/// A change of the own settings, ready to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressWrite {
    /// The whole own settings after the change, with the revision they are
    /// based on.
    pub request: SetTaskEgressRequest,
    /// What the bar says once the server took it.
    pub done: String,
}

/// The one-line input `a` opens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct EntryInput {
    text: String,
    /// Why the last text was not taken.
    error: Option<String>,
}

/// What the view shows: the settings and the attempts as last read, the
/// selected entry and the input.
#[derive(Debug, Clone)]
pub struct Egress {
    settings: TaskEgressView,
    attempts: Result<Vec<EgressAttemptView>, String>,
    /// The selected entry: own entries first, then set entries.
    cursor: usize,
    input: Option<EntryInput>,
}

/// One selectable row.
enum Entry<'a> {
    Own(&'a EgressEntryForm),
    Set { set: &'a str },
}

impl Egress {
    /// The view over what was read.
    pub fn new(settings: TaskEgressView, attempts: Result<Vec<EgressAttemptView>, String>) -> Self {
        Self {
            settings,
            attempts,
            cursor: 0,
            input: None,
        }
    }

    /// The settings as last read.
    pub fn settings(&self) -> &TaskEgressView {
        &self.settings
    }

    /// Takes new settings in. The selected entry stays where it can.
    fn set_settings(&mut self, settings: TaskEgressView) {
        self.settings = settings;
        self.cursor = self.cursor.min(self.entry_count().saturating_sub(1));
    }

    fn entry_count(&self) -> usize {
        self.settings.own_entries.len() + self.settings.set_entries.len()
    }

    fn selected(&self) -> Option<Entry<'_>> {
        let own = &self.settings.own_entries;
        match own.get(self.cursor) {
            Some(entry) => Some(Entry::Own(entry)),
            None => self
                .settings
                .set_entries
                .get(self.cursor - own.len())
                .map(|entry| Entry::Set { set: &entry.set }),
        }
    }

    /// Whether the input is open.
    pub fn is_adding(&self) -> bool {
        self.input.is_some()
    }

    /// What was typed in the input and not sent.
    pub fn draft_text(&self) -> String {
        self.input
            .as_ref()
            .map(|input| input.text.clone())
            .unwrap_or_default()
    }

    /// The change that sends `own_entries` and `enabled` over the revision
    /// shown.
    fn write(&self, enabled: bool, own_entries: Vec<EgressEntryForm>, done: String) -> EgressWrite {
        EgressWrite {
            request: SetTaskEgressRequest {
                enabled,
                own_entries,
                revision: self.settings.revision,
            },
            done,
        }
    }
}

/// How an entry reads: the shorthand `narsor-cli` takes, on one line.
pub fn entry_text(entry: &EgressEntryForm) -> String {
    let target = entry
        .host
        .as_deref()
        .or(entry.cidr.as_deref())
        .unwrap_or("?");
    let ports = entry.ports.as_ref().map(|ports| {
        let ports: Vec<String> = ports.iter().map(u32::to_string).collect();
        format!(":{}", ports.join(","))
    });
    one_line(&format!("{target}{}", ports.unwrap_or_default()))
}

/// The name of the check that blocked an attempt.
pub fn kind_word(kind: EgressAttemptKind) -> &'static str {
    match kind {
        EgressAttemptKind::Dns => "dns",
        EgressAttemptKind::Tls => "tls",
        EgressAttemptKind::Http => "http",
        EgressAttemptKind::Tcp => "tcp",
    }
}

/// What the filter does now, and what `o` would do.
fn switch_text(settings: &TaskEgressView) -> (String, Role) {
    if settings.required {
        (
            "Filter: required by the platform administrator — it cannot be turned off".to_string(),
            Role::Attention,
        )
    } else if settings.enabled {
        ("Filter: on — o turns it off".to_string(), Role::Calm)
    } else {
        (
            "Filter: off — task Pods get no egress filter; o turns it on".to_string(),
            Role::Attention,
        )
    }
}

/// The lines of the view, each cut to `width` cells.
pub fn lines(egress: &Egress, styles: &Styles, width: usize) -> Vec<Line<'static>> {
    let settings = &egress.settings;
    let fit = |text: &str| fit_cells(text, width);
    let mut lines = Vec::new();
    let (switch, role) = switch_text(settings);
    lines.push(Line::styled(fit(&switch), styles.of(role)));
    if settings.applies_to == EgressAppliesTo::Local {
        lines.push(Line::styled(
            fit(KUBERNETES_ONLY),
            styles.of(Role::Attention),
        ));
    }
    if let Some(input) = &egress.input {
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            fit("New entry (host, host:22,2222 or 10.0.0.0/8:5432), Enter adds, Esc closes:"),
            styles.of(Role::Focus),
        ));
        // The end of the text stays in view, where the cursor is.
        let shown = format!("> {}█", one_line(&input.text));
        let skip = cells(&shown).saturating_sub(width);
        let shown: String = shown.chars().skip(skip).collect();
        lines.push(Line::styled(fit(&shown), styles.of(Role::Focus)));
        if let Some(error) = &input.error {
            lines.push(Line::styled(
                fit(&format!("✗ {}", one_line(error))),
                styles.of(Role::Problem),
            ));
        }
    }

    lines.push(Line::raw(""));
    lines.push(Line::styled(
        fit(&format!("Own entries ({})", settings.own_entries.len())),
        styles.of(Role::Focus),
    ));
    if settings.own_entries.is_empty() {
        lines.push(Line::styled(
            fit("  none — a adds one"),
            styles.of(Role::Done),
        ));
    }
    let marker = |index: usize| {
        if index == egress.cursor && egress.input.is_none() {
            "▸ "
        } else {
            "  "
        }
    };
    for (index, entry) in settings.own_entries.iter().enumerate() {
        let text = format!("{}{}", marker(index), entry_text(entry));
        lines.push(Line::styled(fit(&text), styles.of(Role::Calm)));
    }
    if !settings.set_entries.is_empty() {
        lines.push(Line::styled(
            fit(&format!(
                "Set entries ({}, read only: change them in the catalog set)",
                settings.set_entries.len()
            )),
            styles.of(Role::Focus),
        ));
    }
    let offset = settings.own_entries.len();
    for (index, entry) in settings.set_entries.iter().enumerate() {
        let text = format!(
            "{}{}: {}",
            marker(offset + index),
            one_line(&entry.set),
            entry_text(&entry.entry)
        );
        lines.push(Line::styled(fit(&text), styles.of(Role::Done)));
    }

    lines.push(Line::raw(""));
    match &egress.attempts {
        Err(reason) => lines.push(Line::styled(
            fit(&format!(
                "Blocked attempts: could not be read ({})",
                one_line(reason)
            )),
            styles.of(Role::Problem),
        )),
        Ok(records) => {
            lines.push(Line::styled(
                fit(&format!("Blocked attempts ({})", records.len())),
                styles.of(Role::Focus),
            ));
            if records.is_empty() {
                lines.push(Line::styled(fit("  none"), styles.of(Role::Done)));
            } else {
                lines.extend(attempt_rows(records, width).into_iter().enumerate().map(
                    |(index, row)| {
                        let role = if index == 0 { Role::Done } else { Role::Calm };
                        Line::styled(row, styles.of(role))
                    },
                ));
            }
        }
    }
    lines
}

/// The table of the attempts: a heading row, then one row per record, each
/// exactly `width` cells or less. The target takes what the fixed columns
/// leave.
fn attempt_rows(records: &[EgressAttemptView], width: usize) -> Vec<String> {
    const PORT: usize = 5;
    const KIND: usize = 4;
    const COUNT: usize = 6;
    let task_width = records
        .iter()
        .map(|record| cells(&one_line(record.task.as_str())))
        .max()
        .unwrap_or(0)
        .clamp(4, 24);
    let target_width = width
        .saturating_sub(task_width + PORT + KIND + COUNT + 4)
        .max(6);
    let row = |task: &str, target: &str, port: &str, kind: &str, count: &str| {
        let task = fit_cells(task, task_width);
        let target = fit_cells(target, target_width);
        let text = format!(
            "{task}{} {target}{} {port:>PORT$} {kind:<KIND$} {count:>COUNT$}",
            " ".repeat(task_width - cells(&task)),
            " ".repeat(target_width - cells(&target)),
        );
        fit_cells(text.trim_end(), width)
    };
    let mut rows = vec![row("TASK", "TARGET", "PORT", "KIND", "COUNT")];
    rows.extend(records.iter().map(|record| {
        row(
            &one_line(record.task.as_str()),
            &one_line(&record.target),
            &record.port.to_string(),
            kind_word(record.kind),
            &record.count.to_string(),
        )
    }));
    rows
}

// ---------------------------------------------------------------------
// The application's part
// ---------------------------------------------------------------------

impl TaskApp {
    /// The egress view, while it is open.
    pub fn egress(&self) -> Option<&Egress> {
        match &self.view {
            View::Egress(egress) => Some(egress),
            _ => None,
        }
    }

    fn egress_mut(&mut self) -> Option<&mut Egress> {
        match &mut self.view {
            View::Egress(egress) => Some(egress),
            _ => None,
        }
    }

    /// The read of Egress is back: opens the view over it. Without the
    /// settings there is nothing to show; the attempts can fail alone.
    pub(super) fn on_egress_read(
        &mut self,
        settings: Result<TaskEgressView, ClientError>,
        attempts: Result<EgressAttemptsView, ClientError>,
    ) {
        match settings {
            Ok(settings) => {
                let attempts = attempts
                    .map(|view| view.records)
                    .map_err(|error| failure_reason(&error));
                self.open_egress(settings, attempts);
            }
            Err(error) => {
                self.note_transport(&error);
                self.notify(
                    Severity::Error,
                    format!(
                        "egress: the settings could not be read ({})",
                        failure_reason(&error)
                    ),
                );
            }
        }
    }

    /// Opens the view over what was read, or brings the open one up to date.
    pub fn open_egress(
        &mut self,
        settings: TaskEgressView,
        attempts: Result<Vec<EgressAttemptView>, String>,
    ) {
        if let Some(egress) = self.egress_mut() {
            egress.set_settings(settings);
            egress.attempts = attempts;
            return;
        }
        self.enter_view(
            View::Egress(Box::new(Egress::new(settings, attempts))),
            Focus::Details,
        );
    }

    /// The context whose keys apply while the view is open: the form's while
    /// the input is open, so typed letters are text.
    pub(super) fn egress_context(&self) -> Option<Context> {
        let egress = self.egress()?;
        Some(if egress.is_adding() {
            Context::Form
        } else {
            Context::Egress
        })
    }

    /// A key while the view has the keys.
    pub(super) fn on_egress_key(&mut self, key: KeyEvent) -> Request {
        let request = if self.egress().is_some_and(Egress::is_adding) {
            self.on_egress_input_key(key)
        } else {
            self.on_egress_list_key(key)
        };
        self.sync_egress_draft();
        request
    }

    /// A paste goes into the open input, on one line; the list takes none.
    pub(super) fn on_egress_paste(&mut self, pasted: &str) {
        let Some(input) = self.egress_mut().and_then(|egress| egress.input.as_mut()) else {
            return;
        };
        let room = INPUT_LIMIT.saturating_sub(input.text.chars().count());
        input.text.extend(one_line(pasted).chars().take(room));
        self.sync_egress_draft();
    }

    fn on_egress_list_key(&mut self, key: KeyEvent) -> Request {
        let Some(action) = keymap::lookup(Context::Egress, &key) else {
            return Request::None;
        };
        let Some(egress) = self.egress_mut() else {
            return Request::None;
        };
        match action {
            Action::Help => self.help_open = true,
            Action::Quit => self.on_quit(),
            Action::Down => {
                egress.cursor = (egress.cursor + 1).min(egress.entry_count().saturating_sub(1));
            }
            Action::Up => egress.cursor = egress.cursor.saturating_sub(1),
            Action::AddEgressEntry => egress.input = Some(EntryInput::default()),
            Action::RemoveEgressEntry => self.ask_remove_egress_entry(),
            Action::ToggleEgress => return self.toggle_egress(),
            _ => {}
        }
        Request::None
    }

    fn on_egress_input_key(&mut self, key: KeyEvent) -> Request {
        let action = keymap::lookup(Context::Form, &key);
        let Some(egress) = self.egress_mut() else {
            return Request::None;
        };
        let Some(input) = egress.input.as_mut() else {
            return Request::None;
        };
        match (action, key.code) {
            (Some(Action::Cancel), _) => egress.input = None,
            (Some(Action::Submit), _) => return self.submit_egress_entry(),
            (_, KeyCode::Backspace) => {
                input.text.pop();
            }
            (_, KeyCode::Char(ch))
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && input.text.chars().count() < INPUT_LIMIT =>
            {
                input.text.push(ch);
            }
            _ => {}
        }
        Request::None
    }

    /// `Enter` in the input: the change that adds the entry, or why the text
    /// is not an entry, under the input.
    fn submit_egress_entry(&mut self) -> Request {
        let Some(egress) = self.egress_mut() else {
            return Request::None;
        };
        let Some(input) = egress.input.as_mut() else {
            return Request::None;
        };
        let entry = match parse_shorthand(&input.text) {
            Ok(entry) => entry,
            Err(reason) => {
                input.error = Some(reason);
                return Request::None;
            }
        };
        input.error = None;
        let shown = entry.to_string();
        let mut own = egress.settings.own_entries.clone();
        own.push(EgressEntryForm::from(entry));
        let write = egress.write(
            egress.settings.enabled,
            own,
            format!("egress: added {}", one_line(&shown)),
        );
        if !self.mutation_allowed() {
            return Request::None;
        }
        Request::SetEgress(Box::new(write))
    }

    /// `o`: the change that turns the filter the other way; nothing while
    /// it is required.
    fn toggle_egress(&mut self) -> Request {
        let Some(egress) = self.egress() else {
            return Request::None;
        };
        if egress.settings.required {
            self.notify(
                Severity::Warning,
                "egress: the platform administrator requires the filter; it cannot be turned off",
            );
            return Request::None;
        }
        let enabled = !egress.settings.enabled;
        let done = if enabled {
            "egress: the filter is on for task Pods created from now on"
        } else {
            "egress: the filter is off for task Pods created from now on"
        };
        let write = egress.write(
            enabled,
            egress.settings.own_entries.clone(),
            done.to_string(),
        );
        if !self.mutation_allowed() {
            return Request::None;
        }
        Request::SetEgress(Box::new(write))
    }

    /// `d`: asks before removing the selected own entry; a set entry only
    /// says where it can be changed.
    fn ask_remove_egress_entry(&mut self) {
        let Some(egress) = self.egress() else {
            return;
        };
        let (entry, set) = match egress.selected() {
            None => {
                self.notify(Severity::Warning, "delete: no entry selected");
                return;
            }
            Some(Entry::Set { set }) => (None, one_line(set)),
            Some(Entry::Own(entry)) => (Some(entry.clone()), String::new()),
        };
        let Some(entry) = entry else {
            self.notify(
                Severity::Warning,
                format!(
                    "delete: the entry comes from the catalog set {set}; change it in that set"
                ),
            );
            return;
        };
        let text = entry_text(&entry);
        self.overlay = Some(Overlay::Confirm(Confirmation::new(
            text.clone(),
            "Delete the egress entry !",
            vec![
                format!("Deletes {text} from your own egress entries."),
                "Running tasks lose access to it within 2 minutes.".to_string(),
            ],
            Confirmed::RemoveEgressEntry(entry),
        )));
    }

    /// `y` on the removal: the change that removes `entry` from the own
    /// entries as they are now.
    pub(super) fn egress_removal(&mut self, entry: &EgressEntryForm) -> Request {
        let Some(egress) = self.egress() else {
            return Request::None;
        };
        let own = &egress.settings.own_entries;
        let Some(at) = own.iter().position(|own| own == entry) else {
            self.notify(
                Severity::Warning,
                format!("egress: {} is no longer in the list", entry_text(entry)),
            );
            return Request::None;
        };
        let mut own = own.clone();
        own.remove(at);
        let write = egress.write(
            egress.settings.enabled,
            own,
            format!("egress: deleted {}", entry_text(entry)),
        );
        if !self.mutation_allowed() {
            return Request::None;
        }
        Request::SetEgress(Box::new(write))
    }

    /// Sends a change, in the background. One runs at a time.
    pub(super) fn start_egress_write(&mut self, write: EgressWrite) {
        let client = self.client.clone();
        let started = self.background.start(JobKey::EgressWrite, async move {
            let answer = client.control_set_task_egress(&write.request).await;
            Outcome::new(move |app: &mut TaskApp| app.on_egress_written(write.done, answer))
        });
        if !started {
            self.notify(
                Severity::Warning,
                "wait: the egress settings are being changed",
            );
        }
    }

    /// The server took the change, or not. A refusal of an added entry stays
    /// under the input; settings changed elsewhere are read again.
    fn on_egress_written(&mut self, done: String, answer: Result<TaskEgressView, ClientError>) {
        match answer {
            Ok(settings) => {
                if let Some(egress) = self.egress_mut() {
                    egress.input = None;
                    egress.set_settings(settings);
                } else if let Some(egress) = self.kept.egress.as_mut() {
                    egress.input = None;
                    egress.set_settings(settings);
                }
                self.sync_egress_draft();
                self.notify(Severity::Success, done);
            }
            Err(ClientError::Conflict) => {
                self.notify(
                    Severity::Warning,
                    "egress: the settings changed elsewhere; they are read again, try once more",
                );
                self.reload_egress();
            }
            Err(error) => {
                self.note_transport(&error);
                let reason = failure_reason(&error);
                let input = self.egress_mut().and_then(|egress| egress.input.as_mut());
                match input {
                    Some(input) => input.error = Some(reason),
                    None => self.notify(
                        Severity::Error,
                        format!("egress: the settings were not changed ({reason})"),
                    ),
                }
            }
        }
    }

    /// Starts the read that brings the open view up to date.
    pub(super) fn reload_egress(&mut self) {
        if self.egress().is_none() {
            return;
        }
        let client = self.client.clone();
        self.background
            .start(JobKey::Reload(OpeningKind::Egress), async move {
                let (settings, attempts) = tokio::join!(
                    client.control_task_egress(),
                    client.control_task_egress_attempts(None)
                );
                Outcome::new(move |app: &mut TaskApp| {
                    let Some(egress) = app.egress_mut() else {
                        return;
                    };
                    // A failed read keeps what is shown.
                    if let Ok(settings) = settings {
                        egress.set_settings(settings);
                    }
                    if let Ok(attempts) = attempts {
                        egress.attempts = Ok(attempts.records);
                    }
                })
            });
    }

    fn sync_egress_draft(&mut self) {
        let text = self.egress().map(Egress::draft_text).unwrap_or_default();
        self.detail.set_draft(DRAFT_KEY, text);
    }
}

// ---------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------

/// Draws the view into `area`: a padded frame titled with the state of the
/// filter, lit while `focused`, and the lines in it. What does not fit below
/// is cut; the selected entry stays in view.
pub fn render(frame: &mut Frame, area: Rect, egress: &mut Egress, styles: &Styles, focused: bool) {
    let state = if egress.settings.required {
        "filter required"
    } else if egress.settings.enabled {
        "filter on"
    } else {
        "filter off"
    };
    let block = styles.padded(styles.panel(format!(" Egress · {state} "), focused));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let lines = lines(egress, styles, usize::from(inner.width));
    // The row of the selected entry: keep it on the screen.
    let selected_row = lines
        .iter()
        .position(|line| line.spans.iter().any(|span| span.content.starts_with("▸ ")))
        .unwrap_or(0);
    let height = usize::from(inner.height).max(1);
    let top = (selected_row + 1).saturating_sub(height);
    let shown: Vec<Line> = lines.into_iter().skip(top).take(height).collect();
    frame.render_widget(Paragraph::new(shown), inner);
}

/// The text of `line`, for tests and for measuring.
#[cfg(test)]
fn text_of(line: &Line) -> String {
    line.spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::time::Instant;

    use chrono::{TimeZone, Utc};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::*;
    use crate::api::ApiClient;
    use crate::controller_protocol::SetEgressEntry;

    fn host(name: &str) -> EgressEntryForm {
        EgressEntryForm {
            host: Some(name.to_string()),
            ..EgressEntryForm::default()
        }
    }

    fn settings() -> TaskEgressView {
        TaskEgressView {
            enabled: true,
            required: false,
            effective_enabled: true,
            applies_to: EgressAppliesTo::Kubernetes,
            own_entries: vec![host("api.example-model.com")],
            set_entries: vec![SetEgressEntry {
                set: "team".to_string(),
                entry: host("pypi.org"),
            }],
            revision: 7,
        }
    }

    fn attempt(task: &str, target: &str, count: u32) -> EgressAttemptView {
        let at = Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
        EgressAttemptView {
            task: narsor_protocol::identifier::TaskId::parse(task).unwrap(),
            target: target.to_string(),
            port: 443,
            kind: EgressAttemptKind::Tls,
            count,
            first_at: at,
            last_at: at,
        }
    }

    /// An application with the view open over `settings`, connected, so a
    /// change may be sent.
    fn app_with(settings: TaskEgressView) -> TaskApp {
        let client = ApiClient::new(SocketAddr::from(([127, 0, 0, 1], 9)), "token");
        let mut app = TaskApp::new(client, "local", None);
        app.connection.on_data(Instant::now());
        app.open_egress(settings, Ok(vec![attempt("t-1", "other.example.com", 3)]));
        app
    }

    fn press(app: &mut TaskApp, code: KeyCode) -> Request {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn shown(app: &TaskApp, width: usize) -> Vec<String> {
        lines(app.egress().unwrap(), &Styles::new(true), width)
            .iter()
            .map(text_of)
            .collect()
    }

    #[test]
    fn a_set_entry_cannot_be_removed_and_shows_its_prefix() {
        let mut app = app_with(settings());
        press(&mut app, KeyCode::Down);

        assert_eq!(press(&mut app, KeyCode::Char('d')), Request::None);

        assert!(app.overlay().is_none(), "no confirmation for a set entry");
        let said = app.notifier().latest().unwrap().text.clone();
        assert!(said.contains("catalog set team"), "{said}");
        assert!(
            shown(&app, 76)
                .iter()
                .any(|line| line == "▸ team: pypi.org"),
            "{:?}",
            shown(&app, 76)
        );
    }

    #[test]
    fn an_own_entry_is_removed_after_the_confirmation_by_its_value() {
        let mut app = app_with(settings());
        press(&mut app, KeyCode::Char('d'));
        assert!(app.overlay().is_some());

        let request = press(&mut app, KeyCode::Char('y'));

        let Request::SetEgress(write) = request else {
            panic!("{request:?}");
        };
        assert_eq!(
            write.request,
            SetTaskEgressRequest {
                enabled: true,
                own_entries: vec![],
                revision: 7,
            }
        );
    }

    #[test]
    fn a_typed_entry_is_added_and_an_invalid_one_is_refused_under_the_input() {
        let mut app = app_with(settings());
        press(&mut app, KeyCode::Char('a'));
        for ch in "git.internal.example:x".chars() {
            press(&mut app, KeyCode::Char(ch));
        }

        assert_eq!(press(&mut app, KeyCode::Enter), Request::None);
        assert!(
            shown(&app, 76).iter().any(|line| line.starts_with("✗ ")),
            "{:?}",
            shown(&app, 76)
        );

        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Char('2'));
        let request = press(&mut app, KeyCode::Enter);
        let Request::SetEgress(write) = request else {
            panic!("{request:?}");
        };
        assert_eq!(
            write.request.own_entries,
            vec![
                host("api.example-model.com"),
                EgressEntryForm {
                    host: Some("git.internal.example".to_string()),
                    cidr: None,
                    ports: Some(vec![22]),
                },
            ]
        );
    }

    #[test]
    fn the_toggle_is_disabled_and_labelled_required_when_required() {
        let mut app = app_with(TaskEgressView {
            required: true,
            ..settings()
        });

        assert_eq!(press(&mut app, KeyCode::Char('o')), Request::None);

        assert!(
            shown(&app, 76)[0].contains("required"),
            "{:?}",
            shown(&app, 76)
        );
        let said = app.notifier().latest().unwrap().text.clone();
        assert!(said.contains("cannot be turned off"), "{said}");

        let mut free = app_with(settings());
        let Request::SetEgress(write) = press(&mut free, KeyCode::Char('o')) else {
            panic!("o turns a filter that is not required off");
        };
        assert!(!write.request.enabled);
    }

    #[test]
    fn a_local_controller_shows_the_kubernetes_only_notice() {
        for (applies_to, notice) in [
            (EgressAppliesTo::Local, true),
            (EgressAppliesTo::Kubernetes, false),
        ] {
            let app = app_with(TaskEgressView {
                applies_to,
                ..settings()
            });
            assert_eq!(
                shown(&app, 76).iter().any(|line| line == KUBERNETES_ONLY),
                notice,
                "{applies_to:?}"
            );
        }
    }

    #[test]
    fn the_view_fits_80_columns_and_lists_the_attempts() {
        let mut app = app_with(settings());
        let long = format!("{}.example.com", "a".repeat(200));
        app.open_egress(
            settings(),
            Ok(vec![
                attempt("t-1", &long, 3),
                attempt("t-2", "b.example", 1),
            ]),
        );
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        terminal
            .draw(|frame| {
                let area = frame.area();
                let View::Egress(egress) = &mut app.view else {
                    unreachable!()
                };
                render(frame, area, egress, &Styles::new(true), true);
            })
            .unwrap();

        let buffer = terminal.backend().buffer().clone();
        let rows: Vec<String> = (0..24)
            .map(|y| (0..80).map(|x| buffer[(x, y)].symbol()).collect())
            .collect();
        for row in &rows[1..23] {
            // The frame, then one blank column on each side of the content.
            assert!(row.starts_with("│ ") && row.ends_with(" │"), "{row:?}");
        }
        let attempts: Vec<&String> = rows.iter().filter(|row| row.contains("t-1")).collect();
        assert_eq!(attempts.len(), 1, "{rows:#?}");
        assert!(
            attempts[0].contains('…') && attempts[0].contains(" 443 tls "),
            "{rows:#?}"
        );
        for line in shown(&app, 76) {
            assert!(cells(&line) <= 76, "{line:?}");
        }
    }
}
