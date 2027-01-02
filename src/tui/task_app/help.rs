//! The `?` help of the task app: where the operator is, as help names it, the
//! tab whose own keys help lists, and the scrolling of the help window
//! ([`crate::tui::help_window`]).

use crossterm::event::KeyEvent;
use ratatui::layout::Rect;
use ratatui::Frame;

use super::{DetailTab, TaskApp};
use crate::tui::help_window;
use crate::tui::keymap::{self, Action, Context, Stack, TabKeys};
use crate::tui::style::Styles;
use crate::tui::transcript::DisplayMode;

/// What the help is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpPlace {
    /// The keys in force.
    pub stack: Stack,
    /// The shown tab, when it has keys of its own.
    pub tab: Option<TabKeys>,
    /// The name of the place, for the section titles.
    pub name: String,
    /// An agent conversation shown in its RAW projection.
    pub raw: bool,
}

impl TaskApp {
    /// Where the operator is, as the help sees it.
    pub fn help_place(&self) -> HelpPlace {
        let stack = self.key_context();
        let tab = match stack.base {
            Context::Details => Some(self.detail.tab()),
            Context::HistoryDetails => self.history().map(|history| history.tab()),
            _ => None,
        };
        HelpPlace {
            stack,
            tab: tab.and_then(tab_keys),
            name: place_name(stack, tab),
            raw: self.active_agent_transcript_mode() == Some(DisplayMode::Raw),
        }
    }

    /// How far the help is scrolled.
    pub fn help_scroll(&self) -> u16 {
        self.help_scroll
    }

    /// A key while the help is open: a scroll key of [`Context::Help`]
    /// scrolls it and keeps it (`true`); any other key closes it (`false`).
    pub(super) fn on_help_key(&mut self, key: &KeyEvent) -> bool {
        let page = self.help_view.visible.saturating_sub(1).max(1);
        let scroll = self.help_scroll;
        self.help_scroll = match keymap::lookup(Context::Help, key) {
            Some(Action::Up) => scroll.saturating_sub(1),
            Some(Action::Down) => scroll.saturating_add(1),
            Some(Action::PageUp) => scroll.saturating_sub(page),
            Some(Action::PageDown) => scroll.saturating_add(page),
            _ => {
                self.help_open = false;
                self.help_scroll = 0;
                return false;
            }
        }
        .min(self.help_view.max_scroll);
        true
    }

    /// Draws the open help in the middle of `area` and keeps what it allows
    /// for the next scroll.
    pub(super) fn render_help(&mut self, frame: &mut Frame, area: Rect, styles: &Styles) {
        let place = self.help_place();
        let content =
            keymap::help_content(place.stack, place.tab, place.raw, self.mouse_captured());
        let view =
            help_window::render(frame, area, &place.name, &content, self.help_scroll, styles);
        self.help_scroll = self.help_scroll.min(view.max_scroll);
        self.help_view = view;
    }
}

/// The tab's own keys, for the tabs that have some.
fn tab_keys(tab: DetailTab) -> Option<TabKeys> {
    match tab {
        DetailTab::Conductor => Some(TabKeys::Conductor),
        DetailTab::State => Some(TabKeys::State),
        _ => None,
    }
}

/// How the help names the place of `stack`; `tab` is the shown tab of the
/// details.
fn place_name(stack: Stack, tab: Option<DetailTab>) -> String {
    let history = stack.base == Context::HistoryDetails;
    let in_details = |name: &str| {
        if history {
            format!("History: {name}")
        } else {
            name.to_string()
        }
    };
    match stack.layer {
        Some(Context::Axis | Context::HistoryAxis) => in_details("Progress"),
        Some(Context::StepConversation) => in_details("Progress: step conversation"),
        Some(Context::AgentConversation) => in_details("Conversation"),
        Some(Context::Conductor) => in_details("Conductor"),
        Some(Context::RepositoryEdits) => "Repositories".to_string(),
        Some(_) => in_details(tab.map_or("Details", DetailTab::title)),
        None => match stack.base {
            Context::Global => "Narsor",
            Context::List => "Task list",
            Context::Details => "Details",
            Context::Panel => "Answer panel",
            Context::Menu => "Action menu",
            Context::Confirm => "Confirmation",
            Context::Form => "Form",
            Context::FormConfirm => "Form confirmation",
            Context::History => "History",
            Context::HistoryDetails => "History: details",
            Context::Repositories => "Repositories",
            Context::Queues => "Automations",
            Context::QueueDetail => "Queue",
            Context::QueueErrors => "Queue: errors",
            Context::ViewMenu => "View menu",
            Context::Help => "Help",
            Context::CatalogueSets => "Catalogue: sets",
            Context::CatalogueDetails => "Catalogue: details",
            Context::CatalogueActions => "Catalogue: actions",
            Context::CatalogueConfirm => "Catalogue: question",
            Context::RepositoryEdits => "Repositories",
            Context::Egress => "Egress",
            Context::Axis
            | Context::HistoryAxis
            | Context::StepConversation
            | Context::Reading
            | Context::AgentConversation
            | Context::Conductor => "Details",
        }
        .to_string(),
    }
}
