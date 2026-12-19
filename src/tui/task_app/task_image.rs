//! The task image of this computer (U9): a check at start, the proposal, the
//! build and its publication, and the refresh of the stopped tasks that
//! still run an older image.
//!
//! All the work goes through the shared flow of
//! [`narsor_api_client::task_image`]; this module only starts it as jobs and
//! shows what it says.
//!
//! ```text
//! start ── ImageCheck: publish a waiting build, then check (the interval decides)
//!            └─ proposal → notification; "Task image" in the view menu
//! dialog ── Build / Publish new version ── ImageBuild: build, publish, list stale tasks
//!        ── Skip these versions ────────── ImageSkip
//!        ── Later                          (closes; nothing changes)
//!        ── Check now ──────────────────── ImageCheck (manual: ignores the interval)
//!        ── Refresh environment ────────── one refresh per stopped task on an older image
//! ```
//!
//! | Overview | The dialog shows |
//! | --- | --- |
//! | target `none` | nothing: no check runs, no menu item |
//! | a proposal, Docker reachable | the changes, **Build** (or **Publish new version**), **Skip these versions**, **Later**, **Check now** |
//! | a proposal, no Docker | the changes and "Docker is not available"; no **Build** |
//! | only warnings | the warnings, **Later**, **Check now** |
//! | a build waits for publication | **Publish** |
//! | published, stopped tasks on an older image | the tasks and **Refresh environment** |
//!
//! Every text that comes from a script, the server or the state file is
//! made safe ([`without_unsafe_chars`]) before it is drawn.

use crossterm::event::KeyEvent;
use narsor_api_client::task_image::{
    published_reference, BuildOutcome, CheckOutcome, PublicationTarget, PublishOutcome,
    TaskImageError, TaskImageFlow, TaskImageOverview,
};
use narsor_protocol::controller::{PublishedTaskImage, TaskSummary};
use narsor_protocol::display::without_unsafe_chars;
use narsor_shared::task_image_state::{Finding, TaskImageState};

use super::super::chooser::{Chooser, ChooserAction, ChooserItem};
use super::actions::{ActionRequest, ActionSend, Overlay};
use super::background::{JobKey, Outcome};
use super::list::title_of;
use super::notify::Severity;
use super::{Request, TaskApp};
use crate::cli::commands::change_line;

/// What the TUI knows about the task image.
#[derive(Default)]
pub struct TaskImage {
    /// The flow; `None` when the TUI does not check (no controller next to
    /// it, or a test without one).
    flow: Option<TaskImageFlow>,
    /// The record, the target and the local state, as last read.
    overview: Option<TaskImageOverview>,
    /// The last failure of a check, a build or a publication, whole.
    error: Option<String>,
    /// The stopped tasks that run an older image than the one published.
    stale: Vec<TaskSummary>,
}

impl TaskImage {
    /// The overview as last read.
    pub fn overview(&self) -> Option<&TaskImageOverview> {
        self.overview.as_ref()
    }

    /// The stopped tasks offered a refresh of their environment.
    pub fn stale_tasks(&self) -> &[TaskSummary] {
        &self.stale
    }

    /// The last failure, with its causes.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Whether the TUI checks the task image at all: it has a flow and the
    /// controller of the instance runs images (or has not said yet).
    pub fn is_available(&self) -> bool {
        self.flow.is_some()
            && self
                .overview
                .as_ref()
                .is_none_or(|overview| overview.target != PublicationTarget::None)
    }

    /// Whether the user has something to decide or do.
    pub fn needs_attention(&self) -> bool {
        self.is_available()
            && (!self.stale.is_empty()
                || self
                    .overview
                    .as_ref()
                    .is_some_and(TaskImageOverview::needs_attention))
    }
}

/// One entry of the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageChoice {
    /// Refresh the environment of every stopped task on an older image.
    RefreshStale,
    /// Build the image and publish it.
    Build,
    /// The same for a ready image: publish its new digest.
    PublishNewVersion,
    /// Send the build that waits for publication.
    Publish,
    /// Hide the versions shown.
    Skip,
    /// Close the dialog; nothing changes.
    Later,
    /// Check again at once.
    CheckNow,
}

impl ImageChoice {
    /// The name in the list.
    pub fn label(self) -> &'static str {
        match self {
            Self::RefreshStale => "Refresh environment",
            Self::Build => "Build",
            Self::PublishNewVersion => "Publish new version",
            Self::Publish => "Publish",
            Self::Skip => "Skip these versions",
            Self::Later => "Later",
            Self::CheckNow => "Check now",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::RefreshStale => {
                "Refreshes the environment of each stopped task listed above, so it uses the \
                 new task image when it starts again."
            }
            Self::Build => {
                "Builds the task image on this computer with Docker and publishes it on the \
                 server. New tasks use it; running tasks keep their image."
            }
            Self::PublishNewVersion => {
                "Publishes the new digest of the ready image on the server. New tasks use it; \
                 running tasks keep their image."
            }
            Self::Publish => "Sends the build that waits for publication to the server.",
            Self::Skip => "Hides these versions. Any other version shows the proposal again.",
            Self::Later => "Closes this window. Nothing changes; the proposal stays.",
            Self::CheckNow => {
                "Checks again now, whatever the interval says. It also runs version scripts \
                 of catalog sets that changed, and accepts them."
            }
        }
    }
}

/// The "Task image" dialog: what can be done now.
#[derive(Debug, Clone)]
pub struct TaskImageDialog {
    choices: Vec<ImageChoice>,
    chooser: Chooser,
}

impl TaskImageDialog {
    fn new(choices: Vec<ImageChoice>, stale: usize, keep: Option<ImageChoice>) -> Self {
        let items = choices
            .iter()
            .map(|choice| {
                let label = match choice {
                    ImageChoice::RefreshStale => format!(
                        "  {} ({stale} {})",
                        choice.label(),
                        crate::tui::plural(stale, ["task", "tasks"])
                    ),
                    _ => format!("  {}", choice.label()),
                };
                ChooserItem::new(label, choice.description())
            })
            .collect();
        let at = keep
            .and_then(|keep| choices.iter().position(|choice| *choice == keep))
            .unwrap_or(0);
        Self {
            choices,
            chooser: Chooser::new(items).selecting(at),
        }
    }

    /// The entries, top to bottom.
    pub fn choices(&self) -> &[ImageChoice] {
        &self.choices
    }

    /// The list as shown.
    pub fn chooser(&self) -> &Chooser {
        &self.chooser
    }

    pub(super) fn chooser_mut(&mut self) -> &mut Chooser {
        &mut self.chooser
    }

    fn selected(&self) -> Option<ImageChoice> {
        self.choices.get(self.chooser.selected()).copied()
    }
}

/// A finding that "Skip these versions" can hide.
fn skippable(finding: &Finding) -> bool {
    matches!(
        finding,
        Finding::ComponentChanged { .. }
            | Finding::BaseNewDigest { .. }
            | Finding::PublishNewVersion { .. }
    )
}

/// The entries for `image`, top to bottom.
fn choices_of(image: &TaskImage) -> Vec<ImageChoice> {
    let mut choices = Vec::new();
    if !image.stale.is_empty() {
        choices.push(ImageChoice::RefreshStale);
    }
    if let Some(overview) = &image.overview {
        let state = &overview.state;
        let visible = state.visible_findings();
        if state.pending_publication.is_some() {
            choices.push(ImageChoice::Publish);
        } else if state.needs_proposal() && !state.docker_unavailable() {
            // Without Docker nothing can be built here: the dialog says so
            // in place of Build.
            let ready = visible
                .iter()
                .any(|finding| matches!(finding, Finding::PublishNewVersion { .. }));
            choices.push(if ready {
                ImageChoice::PublishNewVersion
            } else {
                ImageChoice::Build
            });
            if visible.iter().any(|finding| skippable(finding)) {
                choices.push(ImageChoice::Skip);
            }
        }
    }
    choices.push(ImageChoice::Later);
    choices.push(ImageChoice::CheckNow);
    choices
}

/// What a line of the dialog means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    /// A plain fact.
    Fact,
    /// A heading of a list.
    Heading,
    /// Something to look at.
    Warning,
    /// A failure.
    Error,
}

/// A warning line for `finding`; `None` for a finding that is not one.
fn warning_line(finding: &Finding) -> Option<String> {
    match finding {
        Finding::ComponentUnknown { component, warning } => Some(format!(
            "{}: version unknown ({})",
            without_unsafe_chars(component),
            without_unsafe_chars(warning)
        )),
        Finding::ScriptNotAccepted { component, .. } => Some(format!(
            "{}: its version script changed in a catalog set and did not run. Choose Check \
             now to run and accept it.",
            without_unsafe_chars(component)
        )),
        _ => None,
    }
}

fn record_line(record: Option<&PublishedTaskImage>) -> String {
    match record {
        None => "No task image is published yet.".to_string(),
        Some(published) => format!(
            "Published: {} (generation {})",
            published_reference(published)
                .map(without_unsafe_chars)
                .unwrap_or_else(|| "an image of a kind this client does not know".to_string()),
            published.generation
        ),
    }
}

/// The changes of `state`, one line each.
fn change_lines(state: &TaskImageState) -> Vec<String> {
    state
        .visible_findings()
        .into_iter()
        .filter_map(change_line)
        .collect()
}

/// A short summary of a proposal for the bar: the first change and how many
/// more there are.
fn proposal_summary(state: &TaskImageState) -> Option<String> {
    let changes = change_lines(state);
    let first = changes.first()?;
    Some(match changes.len() {
        1 => first.clone(),
        more => format!("{first} and {} more", more - 1),
    })
}

/// A failure with its causes, as the flow tells it.
fn failure_text(error: &TaskImageError) -> String {
    error.message.trim().to_string()
}

/// What the dialog says when another computer published first (KTD10).
pub const STALE_BUILD: &str = "Another task image was published after this build started, so \
     the build was dropped. Choose Check now to compare with the new one.";

/// What a finished build or publication brings.
pub(super) struct Publication {
    outcome: Result<PublishOutcome, TaskImageError>,
    stale: Option<Result<Vec<TaskSummary>, TaskImageError>>,
}

impl Publication {
    async fn of(flow: &TaskImageFlow, outcome: Result<PublishOutcome, TaskImageError>) -> Self {
        let stale = match &outcome {
            Ok(PublishOutcome::Published(published)) => Some(flow.stale_tasks(published).await),
            _ => None,
        };
        Self { outcome, stale }
    }
}

impl TaskApp {
    /// Lets the TUI check, build and publish the task image through `flow`.
    pub fn with_task_image(mut self, flow: TaskImageFlow) -> Self {
        self.task_image.flow = Some(flow);
        self
    }

    /// What the TUI knows about the task image.
    pub fn task_image(&self) -> &TaskImage {
        &self.task_image
    }

    /// The "Task image" dialog, while it is open.
    pub fn task_image_dialog(&self) -> Option<&TaskImageDialog> {
        match &self.overlay {
            Some(Overlay::TaskImage(dialog)) => Some(dialog),
            _ => None,
        }
    }

    /// At start: publishes a build that waits for publication, then checks
    /// the task image (the interval decides whether the check runs). One job;
    /// nothing runs without a flow.
    pub fn start_task_image_check(&mut self) {
        let Some(flow) = self.task_image.flow.clone() else {
            return;
        };
        self.background.start(JobKey::ImageCheck, async move {
            let publication = match flow.publish_pending_at_start().await {
                Some(outcome) => Some(Publication::of(&flow, outcome).await),
                None => None,
            };
            let checked = flow.check(false).await;
            Outcome::new(move |app: &mut TaskApp| {
                let told = publication.is_some_and(|publication| app.on_publication(publication));
                app.on_image_checked(checked, false, told);
            })
        });
    }

    /// "Check now": checks at once, whatever the interval says.
    fn start_manual_check(&mut self) {
        let Some(flow) = self.task_image.flow.clone() else {
            return;
        };
        let started = self.background.start(JobKey::ImageCheck, async move {
            let checked = flow.check(true).await;
            Outcome::new(move |app: &mut TaskApp| app.on_image_checked(checked, true, false))
        });
        if !started {
            self.notify(Severity::Warning, "task image: a check is already running");
        }
        self.rebuild_task_image_dialog();
    }

    /// **Build** / **Publish new version**: builds and publishes in the
    /// background. A second one while a build runs starts nothing.
    fn start_image_build(&mut self) {
        let Some(flow) = self.task_image.flow.clone() else {
            return;
        };
        let started = self.background.start(JobKey::ImageBuild, async move {
            let built = flow.build(None).await;
            let (report, publication) = match built {
                Ok(BuildOutcome {
                    report,
                    publication,
                }) => (Ok(report), Some(Publication::of(&flow, publication).await)),
                Err(error) => (Err(error), None),
            };
            let overview = flow.status().await;
            Outcome::new(move |app: &mut TaskApp| {
                app.on_image_built(report.map(|report| report.image), publication, overview)
            })
        });
        if !started {
            self.notify(Severity::Warning, "task image: a build is already running");
        }
        self.rebuild_task_image_dialog();
    }

    /// **Publish**: sends the build that waits for publication.
    fn start_image_publication(&mut self) {
        let Some(flow) = self.task_image.flow.clone() else {
            return;
        };
        let started = self.background.start(JobKey::ImageBuild, async move {
            let outcome = flow.publish_pending().await;
            let publication = Publication::of(&flow, outcome).await;
            let overview = flow.status().await;
            Outcome::new(move |app: &mut TaskApp| {
                app.on_publication(publication);
                app.take_overview(overview);
            })
        });
        if !started {
            self.notify(Severity::Warning, "task image: a build is already running");
        }
        self.rebuild_task_image_dialog();
    }

    /// **Skip these versions**.
    fn start_image_skip(&mut self) {
        let Some(flow) = self.task_image.flow.clone() else {
            return;
        };
        self.background.start(JobKey::ImageSkip, async move {
            let skipped = flow.skip().await;
            Outcome::new(move |app: &mut TaskApp| app.on_image_skipped(skipped))
        });
    }

    fn on_image_checked(
        &mut self,
        checked: Result<CheckOutcome, TaskImageError>,
        manual: bool,
        told: bool,
    ) {
        match checked {
            Ok(outcome) => {
                self.task_image.error = None;
                let state = &outcome.overview.state;
                let script_waits = state
                    .visible_findings()
                    .into_iter()
                    .any(|finding| matches!(finding, Finding::ScriptNotAccepted { .. }));
                let attention = outcome.overview.needs_attention();
                let target_none = outcome.overview.target == PublicationTarget::None;
                let text = if target_none {
                    None
                } else if state.pending_publication.is_some() {
                    Some((
                        Severity::Warning,
                        "task image: a build waits for publication — open Task image in the \
                         menu"
                            .to_string(),
                    ))
                } else if attention {
                    let summary = proposal_summary(state).unwrap_or_default();
                    Some((
                        Severity::Warning,
                        format!("task image: {summary} — open Task image in the menu"),
                    ))
                } else if script_waits {
                    Some((
                        Severity::Warning,
                        "task image: a version script changed — open Task image in the menu \
                         and choose Check now"
                            .to_string(),
                    ))
                } else if manual {
                    Some((Severity::Success, "task image: up to date".to_string()))
                } else {
                    None
                };
                self.task_image.overview = Some(outcome.overview);
                if let Some((severity, text)) = text.filter(|_| !told || manual) {
                    self.notify(severity, text);
                }
                if target_none {
                    // Process mode: no image, so no dialog either.
                    if matches!(self.overlay, Some(Overlay::TaskImage(_))) {
                        self.overlay = None;
                    }
                }
            }
            Err(error) => {
                let text = failure_text(&error);
                self.task_image.error = Some(format!("The check failed: {text}"));
                self.notify(
                    Severity::Error,
                    format!("task image: the check failed — {text}"),
                );
            }
        }
        self.rebuild_task_image_dialog();
    }

    /// Takes a publication in. Returns whether it told the bar something.
    fn on_publication(&mut self, publication: Publication) -> bool {
        let Publication { outcome, stale } = publication;
        let (severity, text) = match outcome {
            Ok(PublishOutcome::NothingWaiting) => return false,
            Ok(PublishOutcome::Published(published)) => {
                self.task_image.error = None;
                self.task_image.stale = match stale {
                    Some(Ok(stale)) => stale,
                    Some(Err(error)) => {
                        self.task_image.error = Some(format!(
                            "The stopped tasks could not be listed: {}",
                            failure_text(&error)
                        ));
                        Vec::new()
                    }
                    None => Vec::new(),
                };
                let mut text = format!(
                    "task image published (generation {}); new tasks use it",
                    published.generation
                );
                let count = self.task_image.stale.len();
                if count > 0 {
                    text.push_str(&format!(
                        " — {count} stopped {} an older image: open Task image to refresh",
                        crate::tui::plural(count, ["task runs", "tasks run"])
                    ));
                }
                if let Some(overview) = self.task_image.overview.as_mut() {
                    overview.record = Some(*published);
                }
                (Severity::Success, text)
            }
            Ok(PublishOutcome::Stale) => {
                self.task_image.error = Some(STALE_BUILD.to_string());
                (Severity::Warning, format!("task image: {STALE_BUILD}"))
            }
            Err(error) => {
                let text = failure_text(&error);
                self.task_image.error = Some(format!(
                    "The build waits for publication; sending it failed: {text}"
                ));
                (
                    Severity::Error,
                    format!("task image: not published — {text}"),
                )
            }
        };
        self.notify(severity, text);
        self.rebuild_task_image_dialog();
        true
    }

    fn on_image_built(
        &mut self,
        image: Result<String, TaskImageError>,
        publication: Option<Publication>,
        overview: Result<TaskImageOverview, TaskImageError>,
    ) {
        self.take_overview(overview);
        match image {
            Ok(_) => {
                if let Some(publication) = publication {
                    self.on_publication(publication);
                }
            }
            Err(error) => {
                let text = failure_text(&error);
                self.task_image.error = Some(format!("The build failed: {text}"));
                self.notify(
                    Severity::Error,
                    format!("task image: the build failed — {text}"),
                );
            }
        }
        self.rebuild_task_image_dialog();
    }

    fn take_overview(&mut self, overview: Result<TaskImageOverview, TaskImageError>) {
        // A failed read keeps what was known; the build's own outcome says
        // what matters.
        if let Ok(overview) = overview {
            self.task_image.overview = Some(overview);
        }
        self.rebuild_task_image_dialog();
    }

    fn on_image_skipped(&mut self, skipped: Result<TaskImageState, TaskImageError>) {
        match skipped {
            Ok(state) => {
                if let Some(overview) = self.task_image.overview.as_mut() {
                    overview.state = state;
                }
                self.notify(
                    Severity::Success,
                    "task image: these versions are skipped; any other version is proposed again",
                );
            }
            Err(error) => {
                let text = failure_text(&error);
                self.task_image.error = Some(format!("Skipping failed: {text}"));
                self.notify(
                    Severity::Error,
                    format!("task image: skipping failed — {text}"),
                );
            }
        }
        self.rebuild_task_image_dialog();
    }

    /// Task image of the view menu: opens the dialog.
    pub fn open_task_image(&mut self) {
        if !self.task_image.is_available() {
            return;
        }
        let dialog = TaskImageDialog::new(
            choices_of(&self.task_image),
            self.task_image.stale.len(),
            None,
        );
        self.overlay = Some(Overlay::TaskImage(dialog));
    }

    /// Builds the open dialog again over what is known now, keeping the
    /// entry under the cursor where it is still offered.
    fn rebuild_task_image_dialog(&mut self) {
        let Some(Overlay::TaskImage(dialog)) = &self.overlay else {
            return;
        };
        let keep = dialog.selected();
        let dialog = TaskImageDialog::new(
            choices_of(&self.task_image),
            self.task_image.stale.len(),
            keep,
        );
        self.overlay = Some(Overlay::TaskImage(dialog));
    }

    /// The lines over the entries of the dialog.
    pub fn task_image_lines(&self) -> Vec<(LineKind, String)> {
        let image = &self.task_image;
        let mut lines = Vec::new();
        if self.background.is_running(&JobKey::ImageBuild) {
            lines.push((
                LineKind::Warning,
                self.loading_label("Building and publishing…"),
            ));
        }
        if self.background.is_running(&JobKey::ImageCheck) {
            lines.push((LineKind::Warning, self.loading_label("Checking…")));
        }
        if let Some(error) = &image.error {
            for (index, line) in error.lines().enumerate() {
                let line = without_unsafe_chars(line);
                lines.push((
                    LineKind::Error,
                    if index == 0 {
                        line
                    } else {
                        format!("  {line}")
                    },
                ));
            }
        }
        let Some(overview) = &image.overview else {
            if lines.is_empty() {
                lines.push((LineKind::Fact, "Not checked yet.".to_string()));
            }
            return lines;
        };
        lines.push((LineKind::Fact, record_line(overview.record.as_ref())));
        let state = &overview.state;
        match &state.last_check {
            Some(check) => lines.push((
                LineKind::Fact,
                format!(
                    "Last check: {}",
                    check.checked_at.format("%Y-%m-%d %H:%M UTC")
                ),
            )),
            None => lines.push((LineKind::Fact, "No check has run yet.".to_string())),
        }
        if state
            .visible_findings()
            .iter()
            .any(|finding| matches!(finding, Finding::NotPublished))
        {
            lines.push((
                LineKind::Warning,
                "The task image is not built.".to_string(),
            ));
        }
        let changes = change_lines(state);
        if !changes.is_empty() {
            lines.push((LineKind::Heading, "Changes:".to_string()));
            lines.extend(
                changes
                    .into_iter()
                    .map(|line| (LineKind::Fact, format!("  {line}"))),
            );
        }
        let mut warnings: Vec<String> = state
            .visible_findings()
            .into_iter()
            .filter_map(warning_line)
            .collect();
        warnings.extend(
            state
                .last_check
                .iter()
                .flat_map(|check| &check.warnings)
                .map(|warning| without_unsafe_chars(warning)),
        );
        if !warnings.is_empty() {
            lines.push((LineKind::Heading, "Warnings:".to_string()));
            lines.extend(
                warnings
                    .into_iter()
                    .map(|line| (LineKind::Warning, format!("  {line}"))),
            );
        }
        if state.needs_proposal() && state.docker_unavailable() {
            lines.push((
                LineKind::Warning,
                "Docker is not available: nothing can be built on this computer. Start \
                 Docker, then choose Check now."
                    .to_string(),
            ));
        }
        if state.pending_publication.is_some() {
            lines.push((
                LineKind::Warning,
                "A build waits for publication.".to_string(),
            ));
        }
        if !state.needs_proposal()
            && state.pending_publication.is_none()
            && image.stale.is_empty()
            && state.last_check.is_some()
        {
            lines.push((LineKind::Fact, "Nothing to do.".to_string()));
        }
        if !image.stale.is_empty() {
            lines.push((
                LineKind::Heading,
                "These stopped tasks run an older image:".to_string(),
            ));
            lines.extend(
                image
                    .stale
                    .iter()
                    .map(|task| (LineKind::Fact, format!("  {}", title_of(task)))),
            );
        }
        lines
    }

    /// A key while the dialog is open.
    pub(super) fn on_task_image_key(&mut self, key: KeyEvent) -> Request {
        let Some(Overlay::TaskImage(dialog)) = &mut self.overlay else {
            return Request::None;
        };
        match dialog.chooser.on_key(key) {
            ChooserAction::None | ChooserAction::Cleared => Request::None,
            ChooserAction::Cancel => {
                self.overlay = None;
                Request::None
            }
            ChooserAction::Blocked(reason) => {
                self.notify(Severity::Warning, format!("task image: {reason}"));
                Request::None
            }
            ChooserAction::Submit(submission) => {
                let choice = dialog.choices.get(submission.index).copied();
                choice.map_or(Request::None, |choice| self.choose_task_image(choice))
            }
        }
    }

    /// Does what `choice` stands for.
    pub fn choose_task_image(&mut self, choice: ImageChoice) -> Request {
        match choice {
            ImageChoice::Build | ImageChoice::PublishNewVersion => self.start_image_build(),
            ImageChoice::Publish => self.start_image_publication(),
            ImageChoice::CheckNow => self.start_manual_check(),
            ImageChoice::Skip => {
                self.overlay = None;
                self.start_image_skip();
            }
            ImageChoice::Later => self.overlay = None,
            ImageChoice::RefreshStale => return self.refresh_stale_tasks(),
        }
        Request::None
    }

    /// **Refresh environment**: one refresh per stopped task on an older
    /// image. The list is offered once; each task answers for itself.
    fn refresh_stale_tasks(&mut self) -> Request {
        if self.task_image.stale.is_empty() || !self.mutation_allowed() {
            return Request::None;
        }
        let stale = std::mem::take(&mut self.task_image.stale);
        let requests: Vec<ActionRequest> = stale
            .iter()
            .map(|task| {
                self.action_request(
                    task,
                    task.generation,
                    "refresh environment",
                    "environment refresh requested".to_string(),
                    ActionSend::RefreshEnvironment,
                )
            })
            .collect();
        self.overlay = None;
        Request::RefreshEnvironments(requests)
    }

    /// Sends each refresh in turn; the bar says how each went.
    pub(super) async fn refresh_environments(&mut self, requests: Vec<ActionRequest>) {
        for request in requests {
            self.act(request).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use std::sync::Arc;

    use narsor_api_client::task_image::testing::{
        record, registry_image, task, FakeController, FakeDocker, FakeServer,
    };
    use narsor_api_client::task_image::TaskImageSettings;
    use narsor_protocol::controller::{ImageCapability, ImageUser};
    use narsor_shared::task_image_state::{PendingPublication, TaskImageStateStore};

    use super::*;
    use crate::api::ApiClient;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("narsor-tui-task-image-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const USER: ImageUser = ImageUser {
        uid: 1000,
        gid: 1000,
    };

    struct Fixture {
        dir: TempDir,
        server: Arc<FakeServer>,
        controller: Arc<FakeController>,
        app: TaskApp,
    }

    /// A TUI whose instance runs images from this computer's Docker
    /// (`docker: Some`) — or, with `docker: None`, from a daemon this
    /// computer cannot reach — and whose controller finds `findings`.
    fn fixture(findings: Vec<Finding>, docker: Option<&str>) -> Fixture {
        let dir = TempDir::new();
        let server = Arc::new(FakeServer::with_target(Some(ImageCapability::Docker {
            daemon_id: "daemon-a".into(),
            user: USER,
        })));
        let controller = Arc::new(FakeController::new(&dir.0));
        *controller.findings.lock().unwrap() = findings;
        let flow = TaskImageFlow::new(
            server.clone(),
            controller.clone(),
            Arc::new(FakeDocker(docker.map(str::to_string))),
            &dir.0,
            TaskImageSettings {
                check_interval: Some(86_400),
                registry: Some("registry.example/team".into()),
                runtime: None,
            },
        );
        let client = ApiClient::new(SocketAddr::from(([127, 0, 0, 1], 9)), "token");
        let app = TaskApp::new(client, "local", None).with_task_image(flow);
        Fixture {
            dir,
            server,
            controller,
            app,
        }
    }

    fn glab_change() -> Finding {
        Finding::ComponentChanged {
            component: "glab".into(),
            from: Some("1.52.0".into()),
            to: "1.53.0".into(),
        }
    }

    fn text(app: &TaskApp) -> String {
        app.task_image_lines()
            .into_iter()
            .map(|(_, line)| line + "\n")
            .collect()
    }

    async fn checked_and_open(fx: &mut Fixture) {
        fx.app.start_task_image_check();
        fx.app.drain_jobs().await;
        fx.app.open_task_image();
    }

    #[tokio::test]
    async fn a_version_change_offers_build_skip_and_later_and_builds_only_once() {
        let mut fx = fixture(vec![glab_change()], Some("daemon-a"));

        checked_and_open(&mut fx).await;

        let note = fx
            .app
            .notifier()
            .latest()
            .expect("a notification")
            .text
            .clone();
        assert!(note.contains("glab 1.52.0 → 1.53.0"), "{note}");
        let dialog = fx.app.task_image_dialog().expect("the dialog is open");
        assert_eq!(
            dialog.choices(),
            [
                ImageChoice::Build,
                ImageChoice::Skip,
                ImageChoice::Later,
                ImageChoice::CheckNow
            ]
        );
        assert!(text(&fx.app).contains("  glab 1.52.0 → 1.53.0\n"));

        fx.app.choose_task_image(ImageChoice::Build);
        fx.app.choose_task_image(ImageChoice::Build);
        fx.app.drain_jobs().await;

        assert_eq!(fx.controller.builds().len(), 1);
        assert!(fx.server.record().is_some(), "the build is published");
        assert!(!fx.app.task_image().needs_attention());
    }

    #[tokio::test]
    async fn without_docker_the_dialog_says_so_and_offers_no_build() {
        let mut fx = fixture(vec![glab_change(), Finding::BaseSkipped], None);

        checked_and_open(&mut fx).await;

        let choices = fx.app.task_image_dialog().unwrap().choices().to_vec();
        assert!(!choices.contains(&ImageChoice::Build), "{choices:?}");
        assert!(text(&fx.app).contains("Docker is not available"));
    }

    #[tokio::test]
    async fn later_keeps_the_proposal_and_skip_hides_it() {
        let mut fx = fixture(vec![glab_change()], Some("daemon-a"));
        checked_and_open(&mut fx).await;

        fx.app.choose_task_image(ImageChoice::Later);
        fx.app.drain_jobs().await;

        assert!(fx.app.task_image_dialog().is_none());
        assert!(fx.app.task_image().needs_attention());

        fx.app.open_task_image();
        fx.app.choose_task_image(ImageChoice::Skip);
        fx.app.drain_jobs().await;

        assert!(!fx.app.task_image().needs_attention());
        let stored = TaskImageStateStore::new(&fx.dir.0).read().unwrap();
        assert_eq!(
            stored.skipped.components.get("glab").map(String::as_str),
            Some("1.53.0")
        );
    }

    #[tokio::test]
    async fn after_a_publication_only_stopped_tasks_on_an_older_image_are_offered() {
        let mut fx = fixture(vec![Finding::NotPublished], Some("daemon-a"));
        let current = match registry_image('a') {
            narsor_protocol::controller::TaskImageReference::Registry { reference } => reference,
            _ => unreachable!(),
        };
        let old = "registry.example/team/narsor-task-image@sha256:old";
        *fx.server.tasks.lock().unwrap() = vec![
            task("stopped-old-1", Some(old), true),
            task("stopped-old-2", Some(old), true),
            task("running-old", Some(old), false),
            task("stopped-current", Some(&current), true),
        ];
        checked_and_open(&mut fx).await;

        fx.app.choose_task_image(ImageChoice::Build);
        fx.app.drain_jobs().await;

        let offered: Vec<String> = fx
            .app
            .task_image()
            .stale_tasks()
            .iter()
            .map(|task| task.task_id.to_string())
            .collect();
        assert_eq!(offered, ["stopped-old-1", "stopped-old-2"]);
        let dialog = fx.app.task_image_dialog().unwrap();
        assert_eq!(dialog.choices()[0], ImageChoice::RefreshStale);

        fx.app.connection.on_data(std::time::Instant::now());
        let Request::RefreshEnvironments(requests) =
            fx.app.choose_task_image(ImageChoice::RefreshStale)
        else {
            panic!("no refresh requested");
        };
        let refreshed: Vec<&str> = requests.iter().map(|r| r.task_id.as_str()).collect();
        assert_eq!(refreshed, ["stopped-old-1", "stopped-old-2"]);
        assert!(requests
            .iter()
            .all(|r| r.send == ActionSend::RefreshEnvironment));
    }

    #[tokio::test]
    async fn a_check_that_is_not_due_builds_nothing_and_a_waiting_build_is_published_at_start() {
        let mut fx = fixture(Vec::new(), Some("daemon-a"));
        TaskImageStateStore::new(&fx.dir.0)
            .update(|state| {
                state.pending_publication = Some(PendingPublication {
                    built_at: chrono::Utc::now(),
                    baseline_generation: None,
                    record: record(registry_image('a'), &[("glab", "1.53.0")]),
                })
            })
            .unwrap();

        fx.app.start_task_image_check();
        fx.app.drain_jobs().await;

        assert!(fx.controller.builds().is_empty());
        assert_eq!(fx.server.publications.lock().unwrap().len(), 1);
        assert!(fx.server.record().is_some());
        let overview = fx.app.task_image().overview().unwrap();
        assert_eq!(overview.state.pending_publication, None);
    }
}
