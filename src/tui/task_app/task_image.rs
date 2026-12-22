//! The images of the runtimes (U9): a check at start, the proposal, the
//! build and its publication, and the refresh of the stopped tasks that the
//! runner's new image makes outdated. Each runtime has its own state, menu
//! item and dialog ("Runner image", "Automation image").
//!
//! All the work goes through the shared flow of
//! [`narsor_api_client::task_image`]; this module only starts it as jobs and
//! shows what it says.
//!
//! ```text
//! start ── ImageCheck: publish a waiting build, then check (the interval decides)
//!            └─ proposal → notification; the image in the view menu
//! dialog ── Build / Publish new version ── ImageBuild: build, publish, list stale tasks
//!        ── Skip these versions ────────── ImageSkip
//!        ── Later                          (closes; nothing changes)
//!        ── Check now ──────────────────── ImageCheck (manual: ignores the interval)
//!        ── Refresh environment ────────── one refresh per outdated stopped task
//! ```
//!
//! | Overview | The dialog shows |
//! | --- | --- |
//! | target `none` | nothing: no check runs, no menu item |
//! | runtime not defined | nothing: no menu item |
//! | a proposal that can be built | the changes, **Build** (or **Publish new version**), **Skip these versions**, **Later**, **Check now** |
//! | a proposal, but [`BuildBlocker`] | the changes and what to do first; no **Build** |
//! | only warnings | the warnings, **Later**, **Check now** |
//! | a build waits for publication | **Publish** |
//! | published, outdated stopped tasks | the tasks and **Refresh environment** |
//!
//! Every text that comes from a script, the server or the state file is
//! made safe ([`narsor_api_client::task_image::text`]) before it is drawn.

use std::future::Future;

use crossterm::event::KeyEvent;
use narsor_api_client::task_image::text::{
    blocker_line, finding_lines, record_line, title, users_line, STALE_BUILD,
};
use narsor_api_client::task_image::{
    self, CheckOutcome, PublicationTarget, PublishOutcome, TaskImageError, TaskImageFlow,
    TaskImageOverview,
};
use narsor_protocol::controller::{RuntimeKind, TaskSummary};
use narsor_protocol::display::without_unsafe_chars_multiline;
use narsor_shared::task_image_state::{BuildBlocker, Finding, TaskImageState};

use super::super::chooser::{Chooser, ChooserAction, ChooserItem};
use super::actions::{ActionRequest, ActionSend, Overlay};
use super::background::{JobKey, Outcome};
use super::list::title_of;
use super::notify::Severity;
use super::{Request, TaskApp};

/// What the TUI knows about the image of each runtime.
#[derive(Default)]
pub(super) struct TaskImages {
    runner: TaskImage,
    automation: TaskImage,
}

impl TaskImages {
    fn of(&self, runtime: RuntimeKind) -> &TaskImage {
        match runtime {
            RuntimeKind::Runner => &self.runner,
            RuntimeKind::Automation => &self.automation,
        }
    }

    fn of_mut(&mut self, runtime: RuntimeKind) -> &mut TaskImage {
        match runtime {
            RuntimeKind::Runner => &mut self.runner,
            RuntimeKind::Automation => &mut self.automation,
        }
    }
}

/// What the TUI knows about the image of one runtime.
#[derive(Default)]
pub struct TaskImage {
    /// The flow; `None` when the TUI does not check (no controller next to
    /// it, or a test without one).
    flow: Option<TaskImageFlow>,
    /// The record, the target and the local state, as last read.
    overview: Option<TaskImageOverview>,
    /// The last failure of a check, a build or a publication, whole.
    error: Option<String>,
    /// The stopped tasks that the published image makes outdated.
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

    /// Whether the TUI shows the image at all: it has a flow, the
    /// controller of the instance runs images (or has not said yet), and the
    /// instance uses the runtime. Before the first answer only the runner's
    /// is shown: an instance need not have automations.
    pub fn is_available(&self) -> bool {
        self.flow.as_ref().is_some_and(|flow| match &self.overview {
            Some(overview) => {
                overview.target != PublicationTarget::None
                    && (overview.is_defined() || self.error.is_some())
            }
            None => flow.runtime() == RuntimeKind::Runner || self.error.is_some(),
        })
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
    /// Refresh the environment of every outdated stopped task.
    RefreshStale,
    /// Build the image and publish it.
    Build,
    /// The same when no image must be built: publish a record only.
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

    fn description(self, runtime: RuntimeKind) -> String {
        let published = |what: &str| match runtime {
            RuntimeKind::Runner => format!(
                "{what} {} Running tasks keep their image.",
                users_line(runtime)
            ),
            RuntimeKind::Automation => format!("{what} {}", users_line(runtime)),
        };
        match self {
            Self::RefreshStale => {
                "Refreshes the environment of each stopped task listed above, so it uses the \
                 new image, secrets and files when it starts again."
            }
            Self::Build => {
                return published(
                    "Builds the image on this computer with Docker and publishes it on the \
                     server.",
                )
            }
            Self::PublishNewVersion => {
                return published(
                    "Publishes the change on the server. No image is built on this computer.",
                )
            }
            Self::Publish => "Sends the build that waits for publication to the server.",
            Self::Skip => "Hides these versions. Any other version shows the proposal again.",
            Self::Later => "Closes this window. Nothing changes; the proposal stays.",
            Self::CheckNow => {
                "Checks again now, whatever the interval says. It also accepts what catalog \
                 sets changed: it runs their version scripts, and a build may use their new \
                 secrets."
            }
        }
        .to_string()
    }
}

/// The dialog of the image of one runtime: what can be done now.
#[derive(Debug, Clone)]
pub struct TaskImageDialog {
    runtime: RuntimeKind,
    choices: Vec<ImageChoice>,
    chooser: Chooser,
}

impl TaskImageDialog {
    fn new(runtime: RuntimeKind, image: &TaskImage, keep: Option<ImageChoice>) -> Self {
        let choices = choices_of(image);
        let stale = image.stale.len();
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
                ChooserItem::new(label, choice.description(runtime))
            })
            .collect();
        let at = keep
            .and_then(|keep| choices.iter().position(|choice| *choice == keep))
            .unwrap_or(0);
        Self {
            runtime,
            choices,
            chooser: Chooser::new(items).selecting(at),
        }
    }

    /// The runtime the dialog is about.
    pub fn runtime(&self) -> RuntimeKind {
        self.runtime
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

/// The entries for `image`, top to bottom.
fn choices_of(image: &TaskImage) -> Vec<ImageChoice> {
    let mut choices = Vec::new();
    if !image.stale.is_empty() {
        choices.push(ImageChoice::RefreshStale);
    }
    if let Some(overview) = &image.overview {
        let state = &overview.state;
        if state.pending_publication.is_some() {
            choices.push(ImageChoice::Publish);
        } else if state.needs_proposal() && state.build_blocker().is_none() {
            // Of a build that would be refused the dialog says why, in place
            // of Build.
            choices.push(if state.publishes_only() {
                ImageChoice::PublishNewVersion
            } else {
                ImageChoice::Build
            });
            if state.can_skip() {
                choices.push(ImageChoice::Skip);
            }
        }
    }
    choices.extend([ImageChoice::Later, ImageChoice::CheckNow]);
    if secrets_wait(image) {
        // The step that leads on comes first.
        choices.rotate_right(1);
    }
    choices
}

/// Whether "Check now" must show and accept the secrets of a catalog set
/// before a build can run.
fn secrets_wait(image: &TaskImage) -> bool {
    image.overview.as_ref().is_some_and(|overview| {
        overview.state.needs_proposal()
            && overview.state.build_blocker() == Some(BuildBlocker::SetSecretsNotAccepted)
    })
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

/// How the dialog names "Check now" in a warning.
const CHECK_NOW: &str = "choose Check now";

/// A short summary of a proposal for the bar: the first change and how many
/// more there are.
fn proposal_summary(state: &TaskImageState) -> Option<String> {
    let (changes, _) = finding_lines(state, CHECK_NOW);
    let first = changes.first()?;
    Some(match changes.len() {
        1 => first.clone(),
        more => format!("{first} and {} more", more - 1),
    })
}

impl TaskApp {
    /// Lets the TUI check, build and publish the image of the runtime of
    /// `flow` through it.
    pub fn with_task_image(mut self, flow: TaskImageFlow) -> Self {
        let runtime = flow.runtime();
        self.image_mut(runtime).flow = Some(flow);
        self
    }

    /// What the TUI knows about the image of `runtime`.
    pub fn task_image(&self, runtime: RuntimeKind) -> &TaskImage {
        self.task_images.of(runtime)
    }

    fn image_mut(&mut self, runtime: RuntimeKind) -> &mut TaskImage {
        self.task_images.of_mut(runtime)
    }

    /// Says `text` about the image of `runtime` on the bar.
    fn notify_image(
        &mut self,
        runtime: RuntimeKind,
        severity: Severity,
        text: impl std::fmt::Display,
    ) {
        self.notify(severity, format!("{}: {text}", title(runtime)));
    }

    /// The dialog of an image, while it is open.
    pub fn task_image_dialog(&self) -> Option<&TaskImageDialog> {
        match &self.overlay {
            Some(Overlay::TaskImage(dialog)) => Some(dialog),
            _ => None,
        }
    }

    /// Starts `job` over the flow of `runtime` as `key`, and says `busy` on the bar
    /// when one runs already. Nothing runs without a flow.
    fn start_image_job<Job>(
        &mut self,
        runtime: RuntimeKind,
        key: fn(RuntimeKind) -> JobKey,
        busy: Option<&str>,
        job: impl FnOnce(TaskImageFlow) -> Job,
    ) where
        Job: Future<Output = Outcome> + Send + 'static,
    {
        let Some(flow) = self.task_image(runtime).flow.clone() else {
            return;
        };
        if !self.background.start(key(runtime), job(flow)) {
            if let Some(busy) = busy {
                self.notify_image(runtime, Severity::Warning, busy);
            }
        }
        self.rebuild_task_image_dialog();
    }

    /// At start, for each runtime: publishes a build that waits for
    /// publication, then checks the image (the interval decides whether the
    /// check runs).
    pub fn start_task_image_checks(&mut self) {
        for runtime in RuntimeKind::ALL {
            self.start_image_job(runtime, JobKey::ImageCheck, None, |flow| async move {
                let publication = flow.publish_pending_at_start().await;
                let checked = flow.check(false).await;
                Outcome::new(move |app: &mut TaskApp| {
                    let told = publication
                        .is_some_and(|publication| app.on_publication(runtime, publication));
                    app.on_image_checked(runtime, checked, false, told);
                })
            });
        }
    }

    /// "Check now": checks at once, whatever the interval says.
    fn start_manual_check(&mut self, runtime: RuntimeKind) {
        let busy = Some("a check is already running");
        self.start_image_job(runtime, JobKey::ImageCheck, busy, |flow| async move {
            let checked = flow.check(true).await;
            Outcome::new(move |app: &mut TaskApp| {
                app.on_image_checked(runtime, checked, true, false)
            })
        });
    }

    /// **Build** / **Publish new version**: builds and publishes in the
    /// background. A second one while a build runs starts nothing.
    fn start_image_build(&mut self, runtime: RuntimeKind) {
        let busy = Some("a build is already running");
        self.start_image_job(runtime, JobKey::ImageBuild, busy, |flow| async move {
            let built = flow.build(None).await.map(|built| built.publication);
            let overview = flow.status().await;
            Outcome::new(move |app: &mut TaskApp| app.on_image_built(runtime, built, overview))
        });
    }

    /// **Publish**: sends the build that waits for publication.
    fn start_image_publication(&mut self, runtime: RuntimeKind) {
        let busy = Some("a build is already running");
        self.start_image_job(runtime, JobKey::ImageBuild, busy, |flow| async move {
            let publication = flow.publish_pending().await;
            let overview = flow.status().await;
            Outcome::new(move |app: &mut TaskApp| {
                app.on_publication(runtime, publication);
                app.take_overview(runtime, overview);
            })
        });
    }

    /// **Skip these versions**.
    fn start_image_skip(&mut self, runtime: RuntimeKind) {
        self.start_image_job(runtime, JobKey::ImageSkip, None, |flow| async move {
            let skipped = task_image::skip(flow.store(), runtime).await;
            Outcome::new(move |app: &mut TaskApp| app.on_image_skipped(runtime, skipped))
        });
    }

    /// Shows that `what` failed, in the dialog and on the bar.
    fn image_failed(&mut self, runtime: RuntimeKind, what: &str, error: &TaskImageError) {
        let text = error.message.trim();
        let (first, rest) = what.split_at(1);
        self.image_mut(runtime).error =
            Some(format!("{}{rest} failed: {text}", first.to_uppercase()));
        self.notify_image(runtime, Severity::Error, format!("{what} failed — {text}"));
    }

    fn on_image_checked(
        &mut self,
        runtime: RuntimeKind,
        checked: Result<CheckOutcome, TaskImageError>,
        manual: bool,
        told: bool,
    ) {
        match checked {
            Ok(outcome) => {
                self.image_mut(runtime).error = None;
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
                        format!(
                            "a build waits for publication — open {} in the menu",
                            title(runtime)
                        ),
                    ))
                } else if attention
                    && state.build_blocker() == Some(BuildBlocker::SetSecretsNotAccepted)
                {
                    Some((
                        Severity::Warning,
                        format!(
                            "a catalog set asks for new secrets — open {} in the menu and choose \
                             Check now",
                            title(runtime)
                        ),
                    ))
                } else if attention {
                    let summary = proposal_summary(state).unwrap_or_default();
                    Some((
                        Severity::Warning,
                        format!("{summary} — open {} in the menu", title(runtime)),
                    ))
                } else if script_waits {
                    Some((
                        Severity::Warning,
                        format!(
                            "a version script changed — open {} in the menu and choose Check now",
                            title(runtime)
                        ),
                    ))
                } else if manual {
                    let text = if outcome.overview.is_defined() {
                        "up to date"
                    } else {
                        "not defined"
                    };
                    Some((Severity::Success, text.to_string()))
                } else {
                    None
                };
                self.image_mut(runtime).overview = Some(outcome.overview);
                if let Some((severity, text)) = text.filter(|_| !told || manual) {
                    self.notify_image(runtime, severity, text);
                }
                if target_none {
                    // Process mode: no image, so no dialog either.
                    if self
                        .task_image_dialog()
                        .is_some_and(|dialog| dialog.runtime == runtime)
                    {
                        self.overlay = None;
                    }
                }
            }
            Err(error) => self.image_failed(runtime, "the check", &error),
        }
        self.rebuild_task_image_dialog();
    }

    /// Takes a publication in. Returns whether it told the bar something.
    fn on_publication(
        &mut self,
        runtime: RuntimeKind,
        publication: Result<PublishOutcome, TaskImageError>,
    ) -> bool {
        let (severity, text) = match publication {
            Ok(PublishOutcome::NothingWaiting) => return false,
            Ok(PublishOutcome::Published {
                record,
                stale_tasks,
            }) => {
                self.image_mut(runtime).error = None;
                let image = self.image_mut(runtime);
                image.stale = stale_tasks.unwrap_or_else(|error| {
                    image.error = Some(format!(
                        "The stopped tasks could not be listed: {}",
                        error.message.trim()
                    ));
                    Vec::new()
                });
                let mut text = format!(
                    "published (generation {}). {}",
                    record.generation,
                    users_line(runtime)
                );
                let count = image.stale.len();
                if count > 0 {
                    text.push_str(&format!(
                        " {count} stopped {} the older runtime: open {} to refresh",
                        crate::tui::plural(count, ["task still uses", "tasks still use"]),
                        title(runtime)
                    ));
                }
                if let Some(overview) = image.overview.as_mut() {
                    overview.record = Some(*record);
                }
                (Severity::Success, text)
            }
            Ok(PublishOutcome::Stale) => {
                let text = format!("{STALE_BUILD} Choose Check now to compare with the new one.");
                self.image_mut(runtime).error = Some(text.clone());
                (Severity::Warning, text)
            }
            Err(error) => {
                self.image_failed(runtime, "the publication", &error);
                return true;
            }
        };
        self.notify_image(runtime, severity, text);
        self.rebuild_task_image_dialog();
        true
    }

    /// Takes a finished build in: its publication, or why it failed.
    fn on_image_built(
        &mut self,
        runtime: RuntimeKind,
        built: Result<Result<PublishOutcome, TaskImageError>, TaskImageError>,
        overview: Result<TaskImageOverview, TaskImageError>,
    ) {
        self.take_overview(runtime, overview);
        match built {
            Ok(publication) => {
                self.on_publication(runtime, publication);
            }
            Err(error) => self.image_failed(runtime, "the build", &error),
        }
        self.rebuild_task_image_dialog();
    }

    fn take_overview(
        &mut self,
        runtime: RuntimeKind,
        overview: Result<TaskImageOverview, TaskImageError>,
    ) {
        // A failed read keeps what was known; the build's own outcome says
        // what matters.
        if let Ok(overview) = overview {
            self.image_mut(runtime).overview = Some(overview);
        }
        self.rebuild_task_image_dialog();
    }

    fn on_image_skipped(
        &mut self,
        runtime: RuntimeKind,
        skipped: Result<TaskImageState, TaskImageError>,
    ) {
        match skipped {
            Ok(state) => {
                if let Some(overview) = self.image_mut(runtime).overview.as_mut() {
                    overview.state = state;
                }
                self.notify_image(
                    runtime,
                    Severity::Success,
                    "these versions are skipped; any other version is proposed again",
                );
            }
            Err(error) => self.image_failed(runtime, "skipping", &error),
        }
        self.rebuild_task_image_dialog();
    }

    /// The image of `runtime` in the view menu: opens the dialog.
    pub fn open_task_image(&mut self, runtime: RuntimeKind) {
        let image = self.task_image(runtime);
        if !image.is_available() {
            return;
        }
        let dialog = TaskImageDialog::new(runtime, image, None);
        self.overlay = Some(Overlay::TaskImage(dialog));
    }

    /// Builds the open dialog again over what is known now, keeping the
    /// entry under the cursor where it is still offered.
    fn rebuild_task_image_dialog(&mut self) {
        let Some(dialog) = self.task_image_dialog() else {
            return;
        };
        let (runtime, keep) = (dialog.runtime, dialog.selected());
        let dialog = TaskImageDialog::new(runtime, self.task_image(runtime), keep);
        self.overlay = Some(Overlay::TaskImage(dialog));
    }

    /// The lines over the entries of the dialog of `runtime`.
    pub fn task_image_lines(&self, runtime: RuntimeKind) -> Vec<(LineKind, String)> {
        let image = self.task_image(runtime);
        let mut lines = Vec::new();
        if self.background.is_running(&JobKey::ImageBuild(runtime)) {
            lines.push((
                LineKind::Warning,
                self.loading_label("Building and publishing…"),
            ));
        }
        if self.background.is_running(&JobKey::ImageCheck(runtime)) {
            lines.push((LineKind::Warning, self.loading_label("Checking…")));
        }
        if let Some(error) = &image.error {
            let error = without_unsafe_chars_multiline(error);
            for (index, line) in error.lines().enumerate() {
                let indent = if index == 0 { "" } else { "  " };
                lines.push((LineKind::Error, format!("{indent}{line}")));
            }
        }
        let Some(overview) = &image.overview else {
            if lines.is_empty() {
                lines.push((LineKind::Fact, "Not checked yet.".to_string()));
            }
            return lines;
        };
        lines.push((
            LineKind::Fact,
            record_line(runtime, overview.record.as_ref()),
        ));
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
            lines.push((LineKind::Warning, "The image is not built.".to_string()));
        }
        let (changes, warnings) = finding_lines(state, CHECK_NOW);
        for (heading, kind, items) in [
            ("Changes:", LineKind::Fact, changes),
            ("Warnings:", LineKind::Warning, warnings),
        ] {
            if !items.is_empty() {
                lines.push((LineKind::Heading, heading.to_string()));
                lines.extend(items.into_iter().map(|line| (kind, format!("  {line}"))));
            }
        }
        if let Some(blocker) = state.build_blocker().filter(|_| state.needs_proposal()) {
            lines.push((LineKind::Warning, blocker_line(blocker, CHECK_NOW)));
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
                "These stopped tasks still use the older runtime:".to_string(),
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
        let runtime = dialog.runtime;
        match dialog.chooser.on_key(key) {
            ChooserAction::None | ChooserAction::Cleared => Request::None,
            ChooserAction::Cancel => {
                self.overlay = None;
                Request::None
            }
            ChooserAction::Blocked(reason) => {
                self.notify_image(runtime, Severity::Warning, reason);
                Request::None
            }
            ChooserAction::Submit(submission) => {
                let choice = dialog.choices.get(submission.index).copied();
                choice.map_or(Request::None, |choice| {
                    self.choose_task_image(runtime, choice)
                })
            }
        }
    }

    /// Does what `choice` stands for in the dialog of `runtime`.
    pub fn choose_task_image(&mut self, runtime: RuntimeKind, choice: ImageChoice) -> Request {
        match choice {
            ImageChoice::Build | ImageChoice::PublishNewVersion => self.start_image_build(runtime),
            ImageChoice::Publish => self.start_image_publication(runtime),
            ImageChoice::CheckNow => self.start_manual_check(runtime),
            ImageChoice::Skip => {
                self.overlay = None;
                self.start_image_skip(runtime);
            }
            ImageChoice::Later => self.overlay = None,
            ImageChoice::RefreshStale => return self.refresh_stale_tasks(runtime),
        }
        Request::None
    }

    /// **Refresh environment**: one refresh per outdated stopped
    /// task. The list is offered once; each task answers for itself.
    fn refresh_stale_tasks(&mut self, runtime: RuntimeKind) -> Request {
        if self.task_image(runtime).stale.is_empty() || !self.mutation_allowed() {
            return Request::None;
        }
        let stale = std::mem::take(&mut self.image_mut(runtime).stale);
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

    use narsor_api_client::task_image::testing::{
        component_changed, docker, record, registry_image, task, FlowHarness,
    };
    use narsor_api_client::task_image::TaskImageSettings;
    use narsor_protocol::controller::ImageUser;
    use narsor_shared::task_image_state::PendingPublication;

    use super::*;
    use crate::api::ApiClient;
    use crate::tui::task_app::view_menu::MenuItem;

    struct Fixture {
        harness: FlowHarness,
        app: TaskApp,
    }

    /// A TUI whose instance runs images from this computer's Docker
    /// (`docker: Some`) — or, with `docker: None`, from a daemon this
    /// computer cannot reach — and whose controller finds `findings`.
    fn fixture(findings: Vec<Finding>, local_daemon: Option<&str>) -> Fixture {
        let user = ImageUser {
            uid: 1000,
            gid: 1000,
        };
        let settings = TaskImageSettings {
            registry: Some("registry.example/team".into()),
            ..TaskImageSettings::default()
        };
        let harness = FlowHarness::new(Some(docker("daemon-a", user)), local_daemon, settings);
        harness.finds(findings);
        let client = ApiClient::new(SocketAddr::from(([127, 0, 0, 1], 9)), "token");
        let app = RuntimeKind::ALL
            .into_iter()
            .fold(TaskApp::new(client, "local", None), |app, runtime| {
                app.with_task_image(harness.flow.for_runtime(runtime))
            });
        Fixture { harness, app }
    }

    fn glab_change() -> Finding {
        component_changed("glab", "1.52.0", "1.53.0")
    }

    fn text(app: &TaskApp) -> String {
        app.task_image_lines(RuntimeKind::Runner)
            .into_iter()
            .map(|(_, line)| line + "\n")
            .collect()
    }

    async fn checked_and_open(fx: &mut Fixture) {
        fx.app.start_task_image_checks();
        fx.app.drain_jobs().await;
        fx.app.open_task_image(RuntimeKind::Runner);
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

        fx.app
            .choose_task_image(RuntimeKind::Runner, ImageChoice::Build);
        fx.app
            .choose_task_image(RuntimeKind::Runner, ImageChoice::Build);
        fx.app.drain_jobs().await;

        assert_eq!(fx.harness.controller.builds().len(), 1);
        assert!(
            fx.harness.server.record().is_some(),
            "the build is published"
        );
        assert!(!fx.app.task_image(RuntimeKind::Runner).needs_attention());
    }

    /// The dialog offers no build that would be refused, and says what to do
    /// first; without Docker a change that builds no image is still offered.
    #[tokio::test]
    async fn a_change_offers_the_step_that_works_now() {
        let new_secrets = Finding::SetSecretsNotAccepted {
            component: "team/glab".into(),
            secrets: Vec::new(),
        };
        for (finding, needs_no_image_build, first, said) in [
            (
                Finding::BaseSkipped,
                false,
                ImageChoice::Later,
                "Docker is not available",
            ),
            (
                Finding::BaseSkipped,
                true,
                ImageChoice::PublishNewVersion,
                "Changes:",
            ),
            (
                new_secrets,
                true,
                ImageChoice::CheckNow,
                "asks for secrets that you have not accepted",
            ),
        ] {
            let mut fx = fixture(vec![glab_change(), finding], None);
            fx.harness
                .controller
                .needs_no_image_build(needs_no_image_build);

            checked_and_open(&mut fx).await;

            let choices = fx.app.task_image_dialog().unwrap().choices().to_vec();
            assert_eq!(choices[0], first, "{choices:?}");
            assert!(!choices.contains(&ImageChoice::Build), "{choices:?}");
            assert!(text(&fx.app).contains(said), "{}", text(&fx.app));
        }
    }

    /// An instance without automations sees nothing about their image; one
    /// with them gets a build of that image only.
    #[tokio::test]
    async fn the_automation_image_is_offered_only_when_it_is_defined() {
        for defined in [false, true] {
            let mut fx = fixture(Vec::new(), Some("daemon-a"));
            if defined {
                fx.harness
                    .finds_for(RuntimeKind::Automation, vec![glab_change()]);
            }
            fx.app.start_task_image_checks();
            fx.app.drain_jobs().await;

            fx.app.open_view_menu(MenuItem::Help);
            let listed = |kind| {
                let items = fx.app.view_menu().items();
                items.contains(&MenuItem::TaskImage(kind))
            };
            assert!(listed(RuntimeKind::Runner));
            assert_eq!(listed(RuntimeKind::Automation), defined);
            let note = fx.app.notifier().latest().map(|note| note.text.clone());
            assert_eq!(
                note.is_some_and(|note| note.starts_with("Automation image: glab")),
                defined
            );
        }

        let mut fx = fixture(Vec::new(), Some("daemon-a"));
        fx.app
            .choose_task_image(RuntimeKind::Automation, ImageChoice::Build);
        fx.app.drain_jobs().await;
        let server = &fx.harness.server;
        assert!(server.record_of(RuntimeKind::Automation).is_some());
        assert_eq!(server.record(), None);
    }

    #[tokio::test]
    async fn later_keeps_the_proposal_and_skip_hides_it() {
        let mut fx = fixture(vec![glab_change()], Some("daemon-a"));
        checked_and_open(&mut fx).await;

        fx.app
            .choose_task_image(RuntimeKind::Runner, ImageChoice::Later);
        fx.app.drain_jobs().await;

        assert!(fx.app.task_image_dialog().is_none());
        assert!(fx.app.task_image(RuntimeKind::Runner).needs_attention());

        fx.app.open_task_image(RuntimeKind::Runner);
        fx.app
            .choose_task_image(RuntimeKind::Runner, ImageChoice::Skip);
        fx.app.drain_jobs().await;

        assert!(!fx.app.task_image(RuntimeKind::Runner).needs_attention());
        let stored = fx.harness.store().read().unwrap();
        assert_eq!(
            stored.skipped.components.get("glab").map(String::as_str),
            Some("1.53.0")
        );
    }

    #[tokio::test]
    async fn after_a_publication_only_stopped_tasks_on_an_older_image_are_offered() {
        let mut fx = fixture(vec![Finding::NotPublished], Some("daemon-a"));
        let current = registry_image('a').as_str().unwrap().to_string();
        let old = "registry.example/team/narsor-task-image@sha256:old";
        *fx.harness.server.tasks.lock().unwrap() = vec![
            task("stopped-old-1", Some(old), true),
            task("stopped-old-2", Some(old), true),
            task("running-old", Some(old), false),
            task("stopped-current", Some(&current), true),
        ];
        checked_and_open(&mut fx).await;

        fx.app
            .choose_task_image(RuntimeKind::Runner, ImageChoice::Build);
        fx.app.drain_jobs().await;

        let offered: Vec<String> = fx
            .app
            .task_image(RuntimeKind::Runner)
            .stale_tasks()
            .iter()
            .map(|task| task.task_id.to_string())
            .collect();
        assert_eq!(offered, ["stopped-old-1", "stopped-old-2"]);
        let dialog = fx.app.task_image_dialog().unwrap();
        assert_eq!(dialog.choices()[0], ImageChoice::RefreshStale);

        fx.app.connection.on_data(std::time::Instant::now());
        let Request::RefreshEnvironments(requests) = fx
            .app
            .choose_task_image(RuntimeKind::Runner, ImageChoice::RefreshStale)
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
        fx.harness
            .store()
            .update(|state| {
                state.pending_publication = Some(PendingPublication {
                    built_at: chrono::Utc::now(),
                    baseline_generation: None,
                    record: record(registry_image('a'), &[("glab", "1.53.0")]),
                })
            })
            .unwrap();

        fx.app.start_task_image_checks();
        fx.app.drain_jobs().await;

        assert!(fx.harness.controller.builds().is_empty());
        assert_eq!(fx.harness.server.publications.lock().unwrap().len(), 1);
        assert!(fx.harness.server.record().is_some());
        let overview = fx.app.task_image(RuntimeKind::Runner).overview().unwrap();
        assert_eq!(overview.state.pending_publication, None);
    }
}
