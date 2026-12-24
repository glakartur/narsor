//! The repositories (origin §3): Repositories in the view menu shows those of
//! the approved catalogue, in the layout of a list and a description — the same
//! chooser as the answer panel and the action menu.
//!
//! ```text
//! │ Repositories (2)                                                         │
//! │╭ Actions ─────────╮ ╭ Description ────────────────╮                      │
//! ││ │ 1 narsor       │ │ narsor                      │                      │
//! ││   2 docs         │ │ github · branch main         │                      │
//! │╰──────────────────╯ │ git@github.com:acme/narsor  │                      │
//! ```
//!
//! The view takes the whole body, with no task list beside it (R20), and is
//! kept as it was while another view is shown.
//!
//! * The server only shows them. `a` and `d` change the owner's folder on this
//!   computer ([`OwnerFolder`]), as `narsor-cli repo` does, and the change
//!   needs an approval ([`super::catalogue`]). Without the folder the two keys
//!   are not there ([`Context::RepositoryEdits`]).
//! * `a` opens a form (a chooser with one entry and its fields). What the
//!   folder refuses is shown next to the field it is about.
//! * `d` asks `y` / `n` in the window every action `!` uses, then removes.
//! * What the server has is passed through [`one_line`] / the chooser's
//!   sanitising before it is drawn.

use crossterm::event::KeyEvent;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::api::ClientError;
use crate::controller_protocol::{RepositoryListResponse, RepositoryView};
use narsor_catalog_client::{Error, NewRepository, OwnerFolder, RepositoryChange};

use super::super::chooser::{
    self, Chooser, ChooserAction, ChooserField, ChooserItem, ListMouse, Submission,
};
use super::super::keymap::{self, Action, Context};
use super::super::scroll::one_line;
use super::super::style::{Role, Styles};
use super::actions::{chooser_context, Confirmation, Confirmed, Overlay};
use super::background::{JobKey, OpeningKind, Outcome};
use super::catalogue::{blocking_edit, CatalogueJob};
use super::notify::Severity;
use super::{failure_reason, Focus, Request, TaskApp, View};

/// The key the unsent data of the form is kept under in
/// [`DetailState::set_draft`](super::DetailState::set_draft); not a task id.
pub const DRAFT_KEY: &str = "·repository";

/// The label of the one entry of the form.
const ADD_LABEL: &str = "add a repository";

const ID: &str = "id";
const REMOTE: &str = "remote";
const NAME: &str = "name";
const PROVIDER: &str = "provider";
const BRANCH: &str = "branch";
const DESCRIPTION: &str = "description";

/// What is registered, and the form that adds to it.
#[derive(Debug)]
pub struct Repositories {
    chooser: Chooser,
    repositories: Vec<RepositoryView>,
    unreadable: Vec<String>,
    adding: Option<Chooser>,
    /// Whether the server accepts a path on its own disk, not only a URL.
    local_paths: bool,
}

impl Repositories {
    /// The repositories of `listing`.
    pub fn new(listing: RepositoryListResponse, local_paths: bool) -> Self {
        let mut repositories = Self {
            chooser: Chooser::new(Vec::new()),
            repositories: Vec::new(),
            unreadable: Vec::new(),
            adding: None,
            local_paths,
        };
        repositories.set_listing(listing);
        repositories
    }

    /// Takes a new listing in. The highlighted repository stays.
    fn set_listing(&mut self, listing: RepositoryListResponse) {
        let kept = self
            .selected_repository()
            .map(|repository| repository.id.clone());
        self.repositories = listing.repositories;
        self.unreadable = listing.unreadable;
        // A repository that is gone gives its place to the nearest one.
        let index = kept
            .and_then(|id| {
                self.repositories
                    .iter()
                    .position(|repository| repository.id == id)
            })
            .unwrap_or(self.chooser.selected())
            .min(self.repositories.len().saturating_sub(1));
        self.chooser =
            Chooser::new(self.repositories.iter().map(item_of).collect()).selecting(index);
    }

    /// The registered repositories, ordered by id.
    pub fn repositories(&self) -> &[RepositoryView] {
        &self.repositories
    }

    /// The highlighted repository.
    pub fn selected_repository(&self) -> Option<&RepositoryView> {
        self.repositories.get(self.chooser.selected())
    }

    /// The list.
    pub fn chooser(&self) -> &Chooser {
        &self.chooser
    }

    /// The form that adds one, while it is open.
    pub fn form(&self) -> Option<&Chooser> {
        self.adding.as_ref()
    }

    /// Registry files the server could not read.
    pub fn unreadable(&self) -> &[String] {
        &self.unreadable
    }

    /// What was typed in the form and not sent.
    pub fn draft_text(&self) -> String {
        self.adding
            .as_ref()
            .map(Chooser::draft_text)
            .unwrap_or_default()
    }

    fn open_form(&mut self) {
        self.adding = Some(add_form(self.local_paths));
    }
}

/// How a repository reads: its id in the list, the rest in the description.
fn item_of(repository: &RepositoryView) -> ChooserItem {
    let mut lines = Vec::new();
    if repository.name != repository.id && !repository.name.trim().is_empty() {
        lines.push(repository.name.trim().to_string());
    }
    let mut facts = vec![repository.provider.clone()];
    if let Some(branch) = repository
        .default_branch
        .as_deref()
        .filter(|branch| !branch.trim().is_empty())
    {
        facts.push(format!("branch {branch}"));
    }
    lines.push(facts.join(" · "));
    lines.push(format!("remote: {}", repository.remote));
    if let Some(description) = repository
        .description
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        lines.push(String::new());
        lines.push(description.trim().to_string());
    }
    ChooserItem::new(repository.id.clone(), lines.join("\n"))
}

/// The form: an id and a remote are required, the rest has defaults.
fn add_form(local_paths: bool) -> Chooser {
    let remote = if local_paths {
        "a URL that `git clone` accepts, or a path on the server disk"
    } else {
        "a remote git URL only: https://…, ssh://… or user@host:path"
    };
    let form = Chooser::new(vec![ChooserItem::new(
        ADD_LABEL,
        "Writes a repository, which workflows can refer to by id, into your catalogue folder. \
         New tasks can use it after you approve the catalogue.",
    )
    .with_field(
        ChooserField::text(ID)
            .required()
            .described("the name that a workflow uses to point at the repository"),
    )
    .with_field(ChooserField::text(REMOTE).required().described(remote))
    .with_field(ChooserField::text(NAME).described("display name; the id by default"))
    .with_field(
        ChooserField::text(PROVIDER).described("github, gitlab, …; from the address by default"),
    )
    .with_field(ChooserField::text(BRANCH).described(
        "branch, when the workflow gives no `ref`; an explicit `ref` of the workflow wins",
    ))
    .with_field(ChooserField::text(DESCRIPTION).described("any note"))]);
    form.confirming_submit()
}

/// The repository a submitted form stands for.
fn repository_of(submission: &Submission) -> Option<NewRepository> {
    let value = |name: &str| {
        submission
            .values
            .iter()
            .find(|(field, _)| field == name)
            .map(|(_, value)| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    Some(NewRepository {
        id: value(ID)?,
        remote: value(REMOTE)?,
        name: value(NAME),
        provider: value(PROVIDER),
        default_branch: value(BRANCH),
        description: value(DESCRIPTION),
    })
}

/// Which field of the form a refusal is about: the id when it is no good or
/// taken, otherwise the remote.
fn field_of_refusal(message: &str) -> &'static str {
    let said = message.to_ascii_lowercase();
    let about_id = said.starts_with("the id")
        || said.starts_with("repository id")
        || said.contains("usable file name")
        || said.contains("already registered")
        || said.contains("names a repository of the catalog set");
    if about_id {
        ID
    } else {
        REMOTE
    }
}

// ---------------------------------------------------------------------
// The application's part
// ---------------------------------------------------------------------

impl TaskApp {
    /// The repositories, while they are open.
    pub fn repositories(&self) -> Option<&Repositories> {
        match &self.view {
            View::Repositories(repositories) => Some(repositories),
            _ => None,
        }
    }

    /// The read of Repositories is back: opens the repositories over it.
    pub(super) fn on_repositories_read(
        &mut self,
        listing: Result<RepositoryListResponse, ClientError>,
    ) {
        match listing {
            Ok(listing) => self.open_repositories(listing),
            Err(error) => {
                self.note_transport(&error);
                self.notify(
                    Severity::Error,
                    format!(
                        "repositories: could not load the list ({})",
                        failure_reason(&error)
                    ),
                );
            }
        }
    }

    /// Opens the repositories over what was read.
    pub fn open_repositories(&mut self, listing: RepositoryListResponse) {
        let local = self
            .capabilities
            .as_ref()
            .is_some_and(|capabilities| capabilities.local_repository_paths);
        if let View::Repositories(repositories) = &mut self.view {
            repositories.set_listing(listing);
            return;
        }
        self.enter_view(
            View::Repositories(Box::new(Repositories::new(listing, local))),
            Focus::Details,
        );
    }

    /// The context whose keys apply while the repositories are open.
    pub(super) fn repositories_context(&self) -> Option<Context> {
        match &self.view {
            View::Repositories(repositories) => Some(match &repositories.adding {
                Some(form) => chooser_context(form),
                None => Context::Repositories,
            }),
            _ => None,
        }
    }

    /// A key while the repositories are open.
    pub(super) fn on_repositories_key(&mut self, key: KeyEvent) -> Request {
        let View::Repositories(repositories) = &mut self.view else {
            return Request::None;
        };
        let request = match repositories.adding.as_mut() {
            Some(form) => {
                if !form.is_typing() {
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
                match form.on_key(key) {
                    ChooserAction::None | ChooserAction::Cleared => Request::None,
                    ChooserAction::Cancel => {
                        // What was typed is not kept: the form is cheap to fill.
                        repositories.adding = None;
                        Request::None
                    }
                    ChooserAction::Blocked(reason) => {
                        self.notify(Severity::Warning, one_line(&reason));
                        Request::None
                    }
                    ChooserAction::Submit(submission) => self.submit_repository(&submission),
                }
            }
            None => self.on_repositories_list_key(key),
        };
        self.sync_repository_draft();
        request
    }

    /// A paste while the view has the keys: into the field of the form being
    /// filled, if there is one; the list takes none.
    pub(super) fn on_repositories_paste(&mut self, pasted: &str) {
        let View::Repositories(repositories) = &mut self.view else {
            return;
        };
        if repositories
            .adding
            .as_mut()
            .is_some_and(|form| form.paste(pasted))
        {
            self.sync_repository_draft();
        }
    }

    pub(super) fn on_repositories_mouse(&mut self, mouse: ListMouse, column: u16, row: u16) {
        let View::Repositories(repositories) = &mut self.view else {
            return;
        };
        let chooser = match repositories.adding.as_mut() {
            Some(form) => form,
            None => &mut repositories.chooser,
        };
        chooser.on_mouse(mouse, column, row);
    }

    fn on_repositories_list_key(&mut self, key: KeyEvent) -> Request {
        let Some(action) = keymap::lookup(self.key_context(), &key) else {
            return Request::None;
        };
        let View::Repositories(repositories) = &mut self.view else {
            return Request::None;
        };
        match action {
            Action::Help => self.help_open = true,
            Action::Quit => self.on_quit(),
            Action::AddRepository => repositories.open_form(),
            Action::RemoveRepository => self.ask_remove_repository(),
            Action::Down | Action::Up | Action::Pick | Action::PageDown | Action::PageUp => {
                // The chooser reads the same keys of the panel's context.
                repositories.chooser.on_key(key);
            }
            _ => {}
        }
        Request::None
    }

    fn sync_repository_draft(&mut self) {
        let text = self
            .repositories()
            .map(Repositories::draft_text)
            .unwrap_or_default();
        self.detail.set_draft(DRAFT_KEY, text);
    }

    /// `d`: asks before removing the highlighted repository.
    fn ask_remove_repository(&mut self) {
        let Some(repository) = self
            .repositories()
            .and_then(Repositories::selected_repository)
            .cloned()
        else {
            self.notify(Severity::Warning, "delete: no repository selected");
            return;
        };
        let id = repository.id.clone();
        self.overlay = Some(Overlay::Confirm(Confirmation::new(
            id.clone(),
            "Delete the repository !",
            vec![
                format!(
                    "Deletes the repository {} from your catalogue folder.",
                    one_line(&id)
                ),
                format!("remote: {}", one_line(&repository.remote)),
                "After the next approval, workflows that refer to it stop finding it.".to_string(),
            ],
            Confirmed::RemoveRepository(id),
        )));
    }

    /// `Enter` in the form: the request for the folder.
    fn submit_repository(&mut self, submission: &Submission) -> Request {
        match repository_of(submission) {
            Some(repository) => Request::AddRepository(Box::new(repository)),
            None => Request::None,
        }
    }

    /// Writes the repository into the owner's folder, in the background. The
    /// instance knows it after an approval.
    pub(super) fn add_repository(&mut self, repository: NewRepository) {
        self.start_folder_edit("written to", move |folder| {
            folder.add_repository(repository)
        });
    }

    /// Removes the repository `id` from the owner's folder, in the
    /// background. The instance keeps it until an approval.
    pub(super) fn remove_repository(&mut self, id: String) {
        self.start_folder_edit("deleted from", move |folder| folder.remove_repository(&id));
    }

    fn start_folder_edit(
        &mut self,
        done: &'static str,
        edit: impl FnOnce(OwnerFolder) -> Result<RepositoryChange, Error> + Send + 'static,
    ) {
        let Some(client) = self.catalogue_client() else {
            return;
        };
        let folder = client.owner_folder();
        let started =
            self.background
                .start(JobKey::Catalogue(CatalogueJob::Repository), async move {
                    let changed = blocking_edit(move || edit(folder)).await;
                    Outcome::new(move |app: &mut TaskApp| app.on_folder_edited(done, changed))
                });
        if !started {
            self.notify(Severity::Warning, "wait: the folder is being changed");
        }
    }

    /// The folder was changed, or not. A verdict on what was typed stays next
    /// to the field it is about, and the form stays open.
    fn on_folder_edited(&mut self, done: &str, changed: Result<RepositoryChange, Error>) {
        match changed {
            Ok(change) => {
                if let View::Repositories(repositories) = &mut self.view {
                    repositories.adding = None;
                }
                self.sync_repository_draft();
                self.notify(
                    Severity::Success,
                    format!(
                        "repository {} {done} {}: approve it (Catalogue in the view menu)",
                        change.id, change.folder
                    ),
                );
            }
            Err(error) => {
                let message = one_line(&error.to_string());
                let field = field_of_refusal(&message);
                let is_shown = match &mut self.view {
                    View::Repositories(repositories) => repositories
                        .adding
                        .as_mut()
                        .is_some_and(|form| form.set_field_error(0, field, message.clone())),
                    _ => false,
                };
                if !is_shown {
                    self.notify(
                        Severity::Error,
                        format!("the folder was not changed: {message}"),
                    );
                }
            }
        }
        self.reread_catalogue();
    }

    /// Starts the read that brings the open list up to date.
    pub(super) fn reload_repositories(&mut self) {
        self.start_folder_note(false);
        let client = self.client.clone();
        self.background
            .start(JobKey::Reload(OpeningKind::Repositories), async move {
                let listing = client.control_repositories().await;
                Outcome::new(move |app: &mut TaskApp| {
                    let Ok(listing) = listing else {
                        return;
                    };
                    if let View::Repositories(repositories) = &mut app.view {
                        repositories.set_listing(listing);
                    }
                })
            });
    }
}

// ---------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------

/// Draws the repositories into `area`: a frame titled with how many there
/// are, lit while `focused`, and whether they can be edited here, and in it the list and the description, or the
/// form that adds one.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    repositories: &mut Repositories,
    styles: &Styles,
    focused: bool,
    can_edit: bool,
) {
    let mut title = format!(" Repositories ({})", repositories.repositories.len());
    if repositories.adding.is_some() {
        title.push_str(" · new repository");
    } else if !can_edit {
        title.push_str(" · read only: no catalogue folder on this computer");
    } else if repositories.repositories.is_empty() {
        title.push_str(" · none registered — a adds");
    }
    title.push(' ');
    let inner = styles.render_panel(frame, area, title, focused);

    let failures: Vec<Line> = repositories
        .unreadable
        .iter()
        .take(2)
        .map(|failure| {
            Line::styled(
                format!("✗ not loaded: {}", one_line(failure)),
                styles.of(Role::Problem),
            )
        })
        .collect();
    let header_rows = u16::try_from(failures.len()).unwrap_or(0);
    let [header, body] = Layout::vertical([
        Constraint::Length(header_rows.min(inner.height)),
        Constraint::Min(3),
    ])
    .areas(inner);
    frame.render_widget(Paragraph::new(failures), header);
    match repositories.adding.as_mut() {
        Some(form) => chooser::render(frame, body, form, styles, focused),
        None => chooser::render(frame, body, &mut repositories.chooser, styles, focused),
    }
}
