//! The view menu (KTD2–KTD4): a small window that drops down under the name
//! of the view in the header.
//!
//! ```text
//! narsor · local ● live ▾ Tasks
//!                       ╭ Menu ──────────────╮
//!                       │ ▸ Tasks      Alt+1 │
//!                       │   History    Alt+2 │
//!                       │   …                │
//!                       │ ────────────────── │
//!                       │   Harness          │
//!                       │   Limit            │
//!                       │   Runner image     │
//!                       │   Automation image │
//!                       │   Help             │
//!                       │   Quit             │
//!                       ╰────────────────────╯
//! ```
//!
//! It is a modal layer, not an [`super::actions::Overlay`]: while it is open
//! it takes every key and every paste first ([`super::TaskApp::on_key`],
//! [`super::TaskApp::on_paste`]), the bar shows only its keys
//! ([`keymap::Context::ViewMenu`]), and it is drawn over everything, on the
//! too-small screen as well. The view under it keeps drawing and refreshing
//! (AE1): nothing but its own keys closes it. It replaces the old quit
//! confirmation: `q` opens it on Quit, and a second `q` there quits.
//!
//! The items reuse the entry points the keys had: a view goes through
//! [`super::TaskApp::switch_view`] (by [`Request::SwitchView`]), Harness and
//! Limit through [`Request::OpenHarness`] and [`Request::OpenLimit`], an
//! image opens its dialog ([`super::task_image`]) and is listed only while the
//! TUI checks it and the instance uses its runtime, Help opens the help.
//!
//! The geometry of the last frame is kept for the mouse: where the header
//! drew the view name ([`ViewMenu::name_area`]) and where each item was drawn
//! ([`ViewMenu::item_at`]).

use crossterm::event::KeyEvent;
use narsor_api_client::task_image::text::title;
use narsor_protocol::controller::RuntimeKind;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::super::keymap::{self, Action, Context};
use super::super::style::{Role, Styles};
use super::{actions, MainView, Request, TaskApp};

/// One item of the view menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuItem {
    /// Show this main view.
    View(MainView),
    /// Choose the installation's default harness.
    Harness,
    /// Change the limit of tasks processed at once.
    Limit,
    /// The image of a runtime: the proposal, the build. Only while it is
    /// available ([`super::task_image::TaskImage::is_available`]).
    TaskImage(RuntimeKind),
    /// The help of the view below.
    Help,
    /// Leave the interface.
    Quit,
}

impl MenuItem {
    /// Every item, top to bottom (R6): the views, then — below a separator —
    /// the installation items.
    pub const ALL: [MenuItem; 10] = [
        MenuItem::View(MainView::Tasks),
        MenuItem::View(MainView::History),
        MenuItem::View(MainView::Queues),
        MenuItem::View(MainView::Repositories),
        MenuItem::Harness,
        MenuItem::Limit,
        MenuItem::TaskImage(RuntimeKind::Runner),
        MenuItem::TaskImage(RuntimeKind::Automation),
        MenuItem::Help,
        MenuItem::Quit,
    ];

    /// The name in the menu.
    pub fn label(self) -> &'static str {
        match self {
            Self::View(view) => view.title(),
            Self::Harness => "Harness",
            Self::Limit => "Limit",
            Self::TaskImage(runtime) => title(runtime),
            Self::Help => "Help",
            Self::Quit => "Quit",
        }
    }
}

/// The separator is drawn before the first item that is not a view.
const FIRST_AFTER_SEPARATOR: usize = MainView::ALL.len();

/// What is said under Quit while a draft would be lost (R24).
pub const DRAFT_WARNING: &str = "The unsent draft will be lost.";

/// The state of the view menu: whether it is open and which item has the
/// cursor; and where the last frame drew the view name and the items.
#[derive(Debug, Clone, Default)]
pub struct ViewMenu {
    open: bool,
    cursor: usize,
    /// The items of the open menu: [`MenuItem::ALL`] without the ones that
    /// do not apply now.
    items: Vec<MenuItem>,
    /// The images that need the user: their items carry a marker.
    attention: Vec<RuntimeKind>,
    name_area: Option<Rect>,
    area: Option<Rect>,
    item_areas: Vec<(Rect, MenuItem)>,
}

impl ViewMenu {
    /// Whether the menu is open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The item with the cursor, while the menu is open.
    pub fn selected(&self) -> Option<MenuItem> {
        self.open
            .then(|| self.items.get(self.cursor).copied())
            .flatten()
    }

    /// The items of the open menu, top to bottom.
    pub fn items(&self) -> &[MenuItem] {
        &self.items
    }

    /// Where the header drew the view name in the last frame (`▾ Tasks`);
    /// `None` on the too-small screen.
    pub fn name_area(&self) -> Option<Rect> {
        self.name_area
    }

    /// The item the last frame drew at `column`, `row`, while the menu is
    /// open. Nothing on the too-small screen.
    pub fn item_at(&self, column: u16, row: u16) -> Option<MenuItem> {
        if !self.open {
            return None;
        }
        self.item_areas
            .iter()
            .find(|(area, _)| area.contains(Position::new(column, row)))
            .map(|&(_, item)| item)
    }

    /// Whether the last frame drew the open menu, frame included, at
    /// `column`, `row`. Never on the too-small screen.
    pub fn covers(&self, column: u16, row: u16) -> bool {
        self.open
            && self
                .area
                .is_some_and(|area| area.contains(Position::new(column, row)))
    }

    fn open_on(&mut self, item: MenuItem) {
        self.open = true;
        self.cursor = self.items.iter().position(|it| *it == item).unwrap_or(0);
    }

    pub(super) fn close(&mut self) {
        self.open = false;
    }

    /// `by` items along, stopping at the ends; the separator is not an item,
    /// so it is never under the cursor.
    fn step(&mut self, by: isize) {
        let last = self.items.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(by).min(last);
    }

    pub(super) fn set_name_area(&mut self, area: Option<Rect>) {
        self.name_area = area;
    }
}

impl TaskApp {
    /// The view menu.
    pub fn view_menu(&self) -> &ViewMenu {
        &self.view_menu
    }

    /// Opens the view menu with the cursor on `item`.
    pub fn open_view_menu(&mut self, item: MenuItem) {
        self.view_menu.items = MenuItem::ALL
            .into_iter()
            .filter(|item| match item {
                MenuItem::TaskImage(runtime) => self.task_image(*runtime).is_available(),
                _ => true,
            })
            .collect();
        self.view_menu.attention = RuntimeKind::ALL
            .into_iter()
            .filter(|runtime| self.task_image(*runtime).needs_attention())
            .collect();
        self.view_menu.open_on(item);
    }

    /// Opens the view menu on the view shown (`Esc` on a root list, `Alt+0`).
    pub(super) fn open_view_menu_here(&mut self) {
        self.open_view_menu(MenuItem::View(self.main_view()));
    }

    /// `Alt+0`, `Alt+1…4` and the root `Esc`, before any view takes the key.
    /// Where typed text must reach the field (`accepts_text`) the key goes
    /// to the field, which takes no `Alt` chord as text (AE4). `None` leaves
    /// the key to the view.
    pub(super) fn on_view_keys(&mut self, key: &KeyEvent) -> Option<Request> {
        if self.accepts_text() {
            return None;
        }
        match keymap::lookup(self.key_context(), key)? {
            Action::ViewMenu => {
                self.open_view_menu_here();
                Some(Request::None)
            }
            Action::GoToView(index) => Some(self.go_to_view(index)),
            _ => None,
        }
    }

    /// The view at `index` of the menu, or nothing for an index no view has.
    fn go_to_view(&mut self, index: u8) -> Request {
        match MainView::at(usize::from(index)) {
            Some(view) if view != self.main_view() => Request::SwitchView(view),
            _ => Request::None,
        }
    }

    /// A key while the menu is open: only its own keys act (the modal
    /// contract); any other leaves it open.
    pub(super) fn on_view_menu_key(&mut self, key: KeyEvent) -> Request {
        let Some(action) = keymap::lookup(Context::ViewMenu, &key) else {
            return Request::None;
        };
        match action {
            Action::Up => self.view_menu.step(-1),
            Action::Down => self.view_menu.step(1),
            Action::Cancel => self.view_menu.close(),
            Action::Confirm => {
                if let Some(item) = self.view_menu.selected() {
                    return self.choose_menu_item(item);
                }
            }
            Action::Quit => {
                if self.view_menu.selected() == Some(MenuItem::Quit) {
                    self.view_menu.close();
                    self.quit = true;
                } else {
                    self.view_menu.open_on(MenuItem::Quit);
                }
            }
            Action::GoToView(index) => {
                self.view_menu.close();
                return self.go_to_view(index);
            }
            _ => {}
        }
        Request::None
    }

    /// Does what `item` stands for and closes the menu. The current view
    /// only closes it: no read starts.
    pub fn choose_menu_item(&mut self, item: MenuItem) -> Request {
        self.view_menu.close();
        match item {
            MenuItem::View(view) if view == self.main_view() => Request::None,
            MenuItem::View(view) => Request::SwitchView(view),
            MenuItem::Harness => Request::OpenHarness,
            MenuItem::Limit => Request::OpenLimit,
            MenuItem::TaskImage(runtime) => {
                self.open_task_image(runtime);
                Request::None
            }
            MenuItem::Help => {
                self.help_open = true;
                Request::None
            }
            MenuItem::Quit => {
                self.quit = true;
                Request::None
            }
        }
    }
}

/// Draws the open menu over `screen`, right under the view name in the
/// header ([`ViewMenu::name_area`], set by the caller first); at the top left
/// corner of `screen` when there is none (the too-small screen). Where each
/// item went is kept for the mouse, but only under the name: on the
/// too-small screen the mouse does nothing.
pub(super) fn render(frame: &mut Frame, screen: Rect, app: &mut TaskApp, styles: &Styles) {
    let anchor = app.view_menu.name_area();
    app.view_menu.item_areas.clear();
    app.view_menu.area = None;
    let Some(cursor) = app.view_menu.selected() else {
        return;
    };
    let current = app.main_view();
    let warn = app.detail().has_drafts();
    let rows = menu_rows(
        &app.view_menu.items,
        &app.view_menu.attention,
        cursor,
        current,
        warn,
        styles,
    );
    let content = rows.iter().map(|(line, _)| line.width()).max().unwrap_or(0);
    // The frame and one blank column inside it on either side.
    let width = u16::try_from(content + 4)
        .unwrap_or(u16::MAX)
        .min(screen.width);
    let height = u16::try_from(rows.len() + 2)
        .unwrap_or(u16::MAX)
        .min(screen.height);
    let (x, y) = match anchor {
        Some(name) => (name.x, name.y + name.height),
        None => (screen.x, screen.y),
    };
    let right = screen.x + screen.width;
    let bottom = screen.y + screen.height;
    let x = x.min(right.saturating_sub(width)).max(screen.x);
    let y = y.min(bottom.saturating_sub(height)).max(screen.y);
    let place = Rect::new(x, y, width, height);
    let inner = actions::framed(frame, place, Role::Focus, "Menu", styles);
    if anchor.is_some() {
        app.view_menu.area = Some(place);
    }
    // A screen too low for every row still shows the one with the cursor.
    let cursor_row = rows
        .iter()
        .position(|(_, item)| *item == Some(cursor))
        .unwrap_or(0);
    let skip = (cursor_row + 1).saturating_sub(usize::from(inner.height));
    for (offset, (line, item)) in rows.into_iter().skip(skip).enumerate() {
        let Ok(offset) = u16::try_from(offset) else {
            break;
        };
        if offset >= inner.height {
            break;
        }
        let row = Rect::new(inner.x, inner.y + offset, inner.width, 1);
        frame.render_widget(Paragraph::new(line), row);
        if let (Some(item), Some(_)) = (item, anchor) {
            app.view_menu.item_areas.push((row, item));
        }
    }
}

/// The lines of the menu, each with the item it shows (none for the
/// separator and the warning).
fn menu_rows(
    items: &[MenuItem],
    attention: &[RuntimeKind],
    cursor: MenuItem,
    current: MainView,
    warn: bool,
    styles: &Styles,
) -> Vec<(Line<'static>, Option<MenuItem>)> {
    let keys: Vec<String> = items
        .iter()
        .map(|item| match item {
            MenuItem::View(view) => {
                let index = u8::try_from(view.index()).unwrap_or(u8::MAX);
                keymap::key_of(Context::ViewMenu, Action::GoToView(index)).unwrap_or_default()
            }
            _ => String::new(),
        })
        .collect();
    let label_width = items
        .iter()
        .map(|item| item.label().chars().count())
        .max()
        .unwrap_or(0);
    let item_width = 2
        + label_width
        + 1
        + keys
            .iter()
            .map(|key| key.chars().count())
            .max()
            .unwrap_or(0);
    let mut rows = Vec::new();
    for (index, &item) in items.iter().enumerate() {
        if index == FIRST_AFTER_SEPARATOR {
            rows.push((
                Line::styled("─".repeat(item_width), styles.of(Role::Done)),
                None,
            ));
        }
        let selected = item == cursor;
        let marker = if selected { "▸ " } else { "  " };
        let label_role = if item == MenuItem::View(current) {
            styles.strong(Role::Focus)
        } else {
            styles.of(Role::Calm)
        };
        let mut spans = vec![
            Span::styled(marker, styles.of(Role::Focus)),
            Span::styled(format!("{:<label_width$}", item.label()), label_role),
            Span::styled(format!(" {}", keys[index]), styles.of(Role::Done)),
        ];
        if matches!(item, MenuItem::TaskImage(runtime) if attention.contains(&runtime)) {
            spans.push(Span::styled("!", styles.of(Role::Attention)));
        }
        let mut line = Line::from(spans);
        if selected {
            line = line.style(styles.selection_fill());
        }
        rows.push((line, Some(item)));
    }
    if warn {
        rows.push((
            Line::styled(format!("  {DRAFT_WARNING}"), styles.of(Role::Problem)),
            None,
        ));
    }
    rows
}
