//! The one key map (D-T10, R16).
//!
//! A key means one thing in one context, and the table below is the single
//! source of three things that used to be able to drift apart: what a key
//! *does* ([`lookup`]), the hint at the bottom of the screen that names `?`
//! ([`hint_line`]) and the `?` help ([`help_content`], drawn by
//! [`crate::tui::help_window`]): the keys of the place in [`Section`]s, then
//! the global keys in a compact block.
//! Handlers match on [`Action`], never on a raw key.
//!
//! # Contexts
//!
//! A [`Context`] is "where the operator is": the list, the task details, the
//! answer panel, the action menu, the confirmation window, a form, the view
//! menu, the history (its list and its read-only details), the repositories
//! and the queues. [`Context::Global`]
//! holds what works everywhere and is inherited by every context that is not
//! taking typed text ([`Context::inherits_global`]). A form (or a panel whose
//! focus is in a field) must be able to type `q` and `?`, so it inherits
//! nothing.
//!
//! # Layers
//!
//! The details (the task's and the history's) keep only what works on every
//! tab. The keys of what a tab shows are in a layer over them: the timeline
//! of *Progress* ([`Context::Axis`], [`Context::HistoryAxis`]), the
//! conversation of a step ([`Context::StepConversation`]) or reading any
//! other tab ([`Context::Reading`]). The keys in force are a [`Stack`] —
//! layer, base, then [`Context::Global`] — and [`lookup`], the bar and help
//! all read it in that order. A plain [`Context`] is a stack without a layer.
//!
//! # One action, one key
//!
//! Every action has one key in a stack (R11): there are no aliases and no
//! hidden rows, so what help lists is all that works. Movement is the arrows,
//! `Home`/`End` and `PgUp`/`PgDn` only (R12); the vim keys `j`/`k`/`h`/`l`,
//! `g`/`G` are gone. The views are reached through the view menu (`Esc` on a
//! view's root list, `Alt+0`) or `Alt+1…6`, and so are Harness and Limit; the
//! mouse is `F5`, a new task `N`, a queued task moves with `+`/`-` only. This
//! reverses the aliases A3 of the 2026-11-28 keys plan and KTD4 of the
//! 2026-11-29 removals plan kept for habits and for terminals that do not
//! send a key (`.` stands alone for the action menu, without `Ctrl+.`).
//! The few actions that keep two keys are named, with their reason, in
//! `MORE_KEYS_ALLOWED`.
//!
//! # Consistency
//!
//! [`check_consistency`] is what keeps the table honest: over every stack the
//! interface can be in ([`Stack::all`]), no key twice in one context, no key
//! that a layer would shadow from its base or a context from
//! [`Context::Global`], no action with a second key outside
//! `MORE_KEYS_ALLOWED`, no row without a description. A test runs it over
//! [`BINDINGS`], and others prove it fails when a row is duplicated or an
//! action gets a second key.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use ratatui::text::{Line, Span};

use super::style::Styles;

/// Where the operator is, as far as keys are concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Context {
    /// Works everywhere a context inherits it.
    Global,
    /// The task list has the focus.
    List,
    /// The task details have the focus (the tab content).
    Details,
    /// The "waiting for you" panel has the focus, on its action list.
    Panel,
    /// The action menu is open.
    Menu,
    /// The `y` / `n` window that shows what an action `!` will do.
    Confirm,
    /// A form is taking input: new task, repositories, a panel's fields.
    Form,
    /// The `Enter` / `Esc` window a form shows before it sends.
    FormConfirm,
    /// The history's list has the focus.
    History,
    /// The details of an entry of the history have the focus (read only).
    HistoryDetails,
    /// The list of repositories has the focus.
    Repositories,
    /// A layer over [`Context::Details`]: the step timeline of *Progress*.
    Axis,
    /// A layer over [`Context::HistoryDetails`]: the timeline of a closed
    /// run, which has nothing to follow and no step to open.
    HistoryAxis,
    /// A layer over [`Context::Details`]: the conversation of the step
    /// picked on the timeline.
    StepConversation,
    /// A layer over either details: reading any tab but *Progress*.
    Reading,
    /// A layer over either details: the task-wide agent conversation.
    AgentConversation,
    /// A layer over [`Context::Details`]: the *Conductor* tab, where `Tab`
    /// opens the chat box.
    Conductor,
    /// The list of the queues (read only) has the focus.
    Queues,
    /// One queue: its automations and its entries.
    QueueDetail,
    /// The kept errors of one automation of a queue, with their output.
    QueueErrors,
    /// The view menu under the view name in the header: it takes every key
    /// while it is open, so it inherits no global key.
    ViewMenu,
    /// The `?` help window: its keys scroll it, any other key closes it, so
    /// it inherits no global key.
    Help,
    /// A layer over [`Context::Repositories`]: the edits of the owner's
    /// folder. In force only while this computer has the folder.
    RepositoryEdits,
    /// The catalogue view with the focus on its list of sources.
    CatalogueSets,
    /// The catalogue view with the focus on the details of a source.
    CatalogueDetails,
    /// The catalogue view with the focus on what can be done.
    CatalogueActions,
    /// A question of the catalogue view over the text it is about.
    CatalogueConfirm,
    /// The task egress view: the allowlist, the on/off switch and the
    /// blocked attempts.
    Egress,
}

impl Context {
    /// Every context, in the order help and tests walk them.
    pub const ALL: [Context; 28] = [
        Context::Global,
        Context::List,
        Context::Details,
        Context::Panel,
        Context::Menu,
        Context::Confirm,
        Context::Form,
        Context::FormConfirm,
        Context::History,
        Context::HistoryDetails,
        Context::Repositories,
        Context::Axis,
        Context::HistoryAxis,
        Context::StepConversation,
        Context::Reading,
        Context::AgentConversation,
        Context::Conductor,
        Context::Queues,
        Context::QueueDetail,
        Context::QueueErrors,
        Context::ViewMenu,
        Context::Help,
        Context::RepositoryEdits,
        Context::CatalogueSets,
        Context::CatalogueDetails,
        Context::CatalogueActions,
        Context::CatalogueConfirm,
        Context::Egress,
    ];

    /// The name help uses.
    pub fn name(self) -> &'static str {
        match self {
            Self::Global => "everywhere",
            Self::List => "list",
            Self::Details => "details",
            Self::Panel => "panel",
            Self::Menu => "menu",
            Self::Confirm => "confirmation",
            Self::Form => "form",
            Self::FormConfirm => "form confirmation",
            Self::History => "history",
            Self::HistoryDetails => "history: details",
            Self::Repositories => "repositories",
            Self::Axis | Self::HistoryAxis => "timeline",
            Self::StepConversation => "step conversation",
            Self::Reading => "reading",
            Self::AgentConversation => "conversation",
            Self::Conductor => "conductor",
            Self::Queues => "queues",
            Self::QueueDetail => "queue",
            Self::QueueErrors => "queue: errors",
            Self::ViewMenu => "view menu",
            Self::Help => "help",
            Self::RepositoryEdits => "repositories: edits",
            Self::CatalogueSets => "catalogue: sets",
            Self::CatalogueDetails => "catalogue: details",
            Self::CatalogueActions => "catalogue: actions",
            Self::CatalogueConfirm => "catalogue: question",
            Self::Egress => "egress",
        }
    }

    /// Whether the context is a layer, whose keys only ever apply over a
    /// base ([`Stack`]).
    pub fn is_layer(self) -> bool {
        matches!(
            self,
            Self::Axis
                | Self::HistoryAxis
                | Self::StepConversation
                | Self::Reading
                | Self::AgentConversation
                | Self::Conductor
                | Self::RepositoryEdits
        )
    }

    /// Whether the global keys also work here. False where typed text must
    /// not be intercepted.
    pub fn inherits_global(self) -> bool {
        !matches!(
            self,
            Self::Global | Self::Form | Self::FormConfirm | Self::ViewMenu | Self::Help
        )
    }
}

/// The contexts whose keys apply at once: an optional layer, its base, then
/// [`Context::Global`] where the base inherits it. A key is looked up in
/// that order, and help and the bar list them in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Stack {
    /// The keys of what the details show, over the base.
    pub layer: Option<Context>,
    /// Where the operator is.
    pub base: Context,
}

impl Stack {
    /// The stacks with a layer, each layer over the bases it goes with.
    pub const LAYERED: [Stack; 8] = [
        Stack::layered(Context::Axis, Context::Details),
        Stack::layered(Context::StepConversation, Context::Details),
        Stack::layered(Context::Reading, Context::Details),
        Stack::layered(Context::HistoryAxis, Context::HistoryDetails),
        Stack::layered(Context::Reading, Context::HistoryDetails),
        Stack::layered(Context::AgentConversation, Context::Details),
        Stack::layered(Context::Conductor, Context::Details),
        Stack::layered(Context::RepositoryEdits, Context::Repositories),
    ];

    /// `layer` over `base`.
    pub const fn layered(layer: Context, base: Context) -> Self {
        Self {
            layer: Some(layer),
            base,
        }
    }

    /// Every stack the interface can be in: each context that is not a
    /// layer on its own, then [`Stack::LAYERED`].
    pub fn all() -> impl Iterator<Item = Stack> {
        Context::ALL
            .into_iter()
            .filter(|context| !context.is_layer())
            .map(Stack::from)
            .chain(Self::LAYERED)
    }

    /// The contexts to look in, first to last.
    pub fn scopes(self) -> impl Iterator<Item = Context> {
        let global = self.base.inherits_global().then_some(Context::Global);
        // The agent conversation and the *Conductor* tab refine the reader:
        // its keys work under theirs.
        let reading = matches!(
            self.layer,
            Some(Context::AgentConversation | Context::Conductor)
        )
        .then_some(Context::Reading);
        [self.layer, reading, Some(self.base), global]
            .into_iter()
            .flatten()
    }
}

impl From<Context> for Stack {
    fn from(base: Context) -> Self {
        Self { layer: None, base }
    }
}

/// What a key does. Handlers match on this, never on the key itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    /// Show the contextual help.
    Help,
    /// Open the view menu on Quit; in the menu, leave the interface.
    Quit,
    /// Open the view menu under the view name, on the current view.
    ViewMenu,
    /// Show the main view at this index of the view menu (`Alt+1` is 0).
    GoToView(u8),
    /// Cursor one row down.
    Down,
    /// Cursor one row up.
    Up,
    /// Cursor to the first row.
    Top,
    /// Cursor to the last row.
    Bottom,
    /// Scroll a page down.
    PageDown,
    /// Scroll a page up.
    PageUp,
    /// Select the next task that waits for the operator.
    NextWaiting,
    /// Answer the waiting task, or go to its details.
    Open,
    /// Open the action menu.
    ActionMenu,
    /// Open the new-task form.
    NewTask,
    /// Hide or show finished tasks.
    ToggleDone,
    /// Search the task list.
    Filter,
    /// Previous details tab.
    PrevTab,
    /// Next details tab.
    NextTab,
    /// Move the focus between the content and the panel, or between a
    /// panel's actions and fields.
    SwitchFocus,
    /// Expand or collapse the selected entry.
    Expand,
    /// The raw view of the selected entry.
    RawEntry,
    /// The raw view of everything.
    RawAll,
    /// Advance an agent conversation through Conversation, Chronology and RAW.
    NextConversationView,
    /// Follow the step that is running; in a reader, to the end and after
    /// what comes.
    Follow,
    /// From the task list: turn on the follow of *Progress* and *Conversation* of the
    /// running task, and stay on the list.
    FollowTask,
    /// Switch the axis of *Progress* between one row per step and full rows.
    ToggleAxisRows,
    /// Enter the conversation of the step picked on the timeline.
    EnterStep,
    /// Leave the step's conversation for the timeline, on the same step.
    LeaveStep,
    /// *Conversation*: the newer step on the strip of steps.
    NewerStep,
    /// *Conversation*: the older step on the strip of steps.
    OlderStep,
    /// Back to the list.
    Back,
    /// Move a queued task one place up.
    MoveUp,
    /// Move a queued task one place down.
    MoveDown,
    /// Open a link.
    OpenLink,
    /// Comment to the agent.
    Comment,
    /// Pick the n-th entry of a list; the digit comes from the key event
    /// ([`digit_of`]).
    Pick,
    /// Submit, or go on to the first field that needs filling.
    Submit,
    /// A new line in a text field.
    Newline,
    /// Throw away a reply draft: empty the text field in focus, or remove
    /// the drafts of the box without a waiting.
    ClearDraft,
    /// Collapse the panel, close the menu, leave the form.
    Cancel,
    /// The previous waiting item of the task.
    PrevPending,
    /// The next waiting item of the task.
    NextPending,
    /// The next field.
    NextField,
    /// The previous field.
    PrevField,
    /// Step an option, or the cursor of a text field.
    Step,
    /// Confirm the chosen place or entry.
    Confirm,
    /// Say yes to what the confirmation window shows.
    Accept,
    /// Write to the conductor (the *Conductor* tab).
    Compose,
    /// Undo the selected decision of the conductor.
    UndoDecision,
    /// Read the next page of the conductor's chat.
    LoadMore,
    /// *Conductor*: the chat to the left on the chat list.
    PrevChat,
    /// *Conductor*: the chat to the right on the chat list.
    NextChat,
    RereadState,
    /// Send a task again that did not get through (the new-task form).
    RetrySend,
    /// Open the editor for a new catalog set.
    NewSet,
    /// Open the editor for the selected catalog set.
    EditSet,
    /// Add a repository to the owner's folder.
    AddRepository,
    /// Remove the selected repository from the owner's folder.
    RemoveRepository,
    /// Add an own entry to the task egress allowlist.
    AddEgressEntry,
    /// Remove the selected own entry from the task egress allowlist.
    RemoveEgressEntry,
    /// Turn the task egress filter on or off.
    ToggleEgress,
    /// Write the problem log of the last half hour to a temporary file.
    DumpProblems,
    ToggleMouse,
    /// Open the sign-in window.
    SignIn,
}

/// The part of help's "here" a key is listed under. The keys of
/// [`Context::Global`] are in neither: help gathers them in its "everywhere"
/// block ([`HelpContent::everywhere`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
    /// What is seen and where the focus or the cursor is: moving, scrolling,
    /// tabs, views, leaving a place and picking an item.
    Navigation,
    /// What changes the task, the server or the app, or opens a tool.
    Actions,
}

impl Section {
    /// The sections in the order help shows them.
    pub const ALL: [Section; 2] = [Section::Navigation, Section::Actions];

    /// What help writes after the name of the place (`Progress — navigation`).
    pub fn title(self) -> &'static str {
        match self {
            Self::Navigation => "navigation",
            Self::Actions => "actions",
        }
    }
}

/// The one section `action` is listed under in help.
pub fn section_of(action: Action) -> Section {
    use Action::*;
    match action {
        ViewMenu | GoToView(_) | Down | Up | Top | Bottom | PageDown | PageUp | NextWaiting
        | Open | Filter | Follow | FollowTask | ToggleDone | PrevTab | NextTab | SwitchFocus
        | Expand | RawEntry | RawAll | NextConversationView | ToggleAxisRows | EnterStep
        | LeaveStep | NewerStep | OlderStep | Back | Cancel | PrevPending | NextPending
        | NextField | PrevField | Step | Pick | PrevChat | NextChat | LoadMore => {
            Section::Navigation
        }
        ActionMenu | NewTask | MoveUp | MoveDown | OpenLink | Comment | Submit | Newline
        | ClearDraft | Confirm | Accept | Compose | UndoDecision | RereadState | RetrySend
        | NewSet | EditSet | AddRepository | RemoveRepository | AddEgressEntry
        | RemoveEgressEntry | ToggleEgress | Quit | Help | DumpProblems | ToggleMouse | SignIn => {
            Section::Actions
        }
    }
}

/// A details tab whose own keys help lists only while that tab is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TabKeys {
    /// *Conductor*: the conductor's chat and decisions.
    Conductor,
    /// *State*: the values the workflow sees.
    State,
}

/// The tab `action` belongs to, when it acts on one tab only; `None` for an
/// action of every tab (or of no tab at all).
pub fn tab_of(action: Action) -> Option<TabKeys> {
    use Action::*;
    match action {
        Compose | UndoDecision | LoadMore | PrevChat | NextChat => Some(TabKeys::Conductor),
        RereadState => Some(TabKeys::State),
        _ => None,
    }
}

/// A key a binding listens to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// A key with the modifiers (Control, Alt) it needs. Shift is never
    /// listed here: an upper-case letter is its own character. A
    /// non-character key that needs Shift is [`Key::Shifted`].
    Press(KeyCode, KeyModifiers),
    /// A non-character key that needs Shift and no other modifier
    /// (`Shift+Delete`).
    Shifted(KeyCode),
    /// Any of `1`–`9`.
    Digit,
}

impl Key {
    /// A plain character.
    pub const fn char(character: char) -> Self {
        Self::Press(KeyCode::Char(character), KeyModifiers::NONE)
    }

    /// A non-character key without modifiers.
    pub const fn code(code: KeyCode) -> Self {
        Self::Press(code, KeyModifiers::NONE)
    }

    /// A key with Alt held.
    pub const fn alt(code: KeyCode) -> Self {
        Self::Press(code, KeyModifiers::ALT)
    }

    /// A non-character key with Control held.
    pub const fn ctrl_code(code: KeyCode) -> Self {
        Self::Press(code, KeyModifiers::CONTROL)
    }

    /// A non-character key with Shift held and nothing else.
    pub const fn shift_code(code: KeyCode) -> Self {
        Self::Shifted(code)
    }

    /// A character with Control held.
    pub const fn ctrl(character: char) -> Self {
        Self::Press(KeyCode::Char(character), KeyModifiers::CONTROL)
    }

    /// Whether `event` is this key. Shift is ignored on both sides, except
    /// for a [`Key::Shifted`] key, which needs it.
    pub fn matches(self, event: &KeyEvent) -> bool {
        let held = event.modifiers - KeyModifiers::SHIFT;
        match self {
            Self::Digit => digit_of(event).is_some(),
            Self::Shifted(code) => {
                event.code == code
                    && event.modifiers.contains(KeyModifiers::SHIFT)
                    && held.is_empty()
            }
            Self::Press(code, modifiers) => event.code == code && held == modifiers,
        }
    }

    /// How the key is written in the bar and in help.
    pub fn display(self) -> String {
        let (code, modifiers) = match self {
            Self::Press(code, modifiers) => (code, modifiers),
            Self::Shifted(code) => (code, KeyModifiers::NONE),
            Self::Digit => return "1-9".to_string(),
        };
        let mut text = String::new();
        if matches!(self, Self::Shifted(_)) {
            text.push_str("Shift+");
        }
        if modifiers.contains(KeyModifiers::CONTROL) {
            text.push_str("Ctrl+");
        }
        if modifiers.contains(KeyModifiers::ALT) {
            text.push_str("Alt+");
        }
        match code {
            KeyCode::Char(' ') => text.push_str("Space"),
            KeyCode::Char(character) if modifiers.contains(KeyModifiers::CONTROL) => {
                text.push(character.to_ascii_uppercase());
            }
            KeyCode::Char(character) => text.push(character),
            KeyCode::Enter => text.push_str("Enter"),
            KeyCode::Esc => text.push_str("Esc"),
            KeyCode::Tab => text.push_str("Tab"),
            KeyCode::BackTab => text.push_str("Shift+Tab"),
            KeyCode::Left => text.push('←'),
            KeyCode::Right => text.push('→'),
            KeyCode::Up => text.push('↑'),
            KeyCode::Down => text.push('↓'),
            KeyCode::PageUp => text.push_str("PgUp"),
            KeyCode::PageDown => text.push_str("PgDn"),
            KeyCode::F(number) => text.push_str(&format!("F{number}")),
            other => text.push_str(&format!("{other:?}")),
        }
        text
    }

    /// A key event that presses this key; for [`Key::Digit`], `1`.
    pub fn to_event(self) -> KeyEvent {
        let (code, modifiers) = match self {
            Self::Press(code, modifiers) => (code, modifiers),
            Self::Shifted(code) => (code, KeyModifiers::SHIFT),
            Self::Digit => (KeyCode::Char('1'), KeyModifiers::NONE),
        };
        KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }
}

/// The digit `1`–`9` an event carries, when it is a bare digit press.
pub fn digit_of(event: &KeyEvent) -> Option<u8> {
    let held = event.modifiers - KeyModifiers::SHIFT;
    match event.code {
        KeyCode::Char(character @ '1'..='9') if held.is_empty() => Some(character as u8 - b'0'),
        _ => None,
    }
}

/// One row of the table: `(context, key, action, label, description)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    /// Where the key works.
    pub context: Context,
    /// The key.
    pub key: Key,
    /// What it does.
    pub action: Action,
    /// The short name on the shortcut bar. Empty keeps the row off the bar
    /// and in help only.
    pub label: &'static str,
    /// The sentence help shows.
    pub description: &'static str,
}

/// Shorthand that keeps the table one row per line.
pub const fn bind(
    context: Context,
    key: Key,
    action: Action,
    label: &'static str,
    description: &'static str,
) -> Binding {
    Binding {
        context,
        key,
        action,
        label,
        description,
    }
}

/// What `Esc` does on the root list of a view (KTD5).
const VIEW_MENU_FROM_LIST: &str =
    "view menu: views, Harness, Limit, Help, Quit (from anywhere also Alt+0)";

const GO_TO_TASKS: &str = "show Tasks";
const GO_TO_HISTORY: &str = "show History";
const GO_TO_AUTOMATIONS: &str = "show Automations";
const GO_TO_REPOSITORIES: &str = "show Repositories";
const GO_TO_CATALOGUE: &str = "show Catalogue";
const NEW_SET: &str = "add a catalog set: its address, its linked files and its secrets; only \
    catalog-sets.yaml is written, and the set is not approved";
const EDIT_SET: &str = "change the selected catalog set in the same editor; only its entry in \
    catalog-sets.yaml is written, and the set is not approved";
const GO_TO_EGRESS: &str = "show Egress";

const MOUSE_ON_DESCRIPTION: &str =
    "mouse on: wheel and click; F5 turns it off so a drag selects text";

/// The key map.
pub static BINDINGS: &[Binding] = &[
    // Everywhere a context inherits them.
    bind(
        Context::Global,
        Key::char('?'),
        Action::Help,
        "?",
        "help for the current view",
    ),
    bind(
        Context::Global,
        Key::char('q'),
        Action::Quit,
        "quit",
        "quit: open the view menu on Quit (q again quits, Esc stays)",
    ),
    bind(
        Context::Global,
        Key::alt(KeyCode::Char('0')),
        Action::ViewMenu,
        "",
        "view menu: views, Harness, Limit, Help, Quit (on a view's list also Esc)",
    ),
    bind(
        Context::Global,
        Key::alt(KeyCode::Char('1')),
        Action::GoToView(0),
        "",
        GO_TO_TASKS,
    ),
    bind(
        Context::Global,
        Key::alt(KeyCode::Char('2')),
        Action::GoToView(1),
        "",
        GO_TO_HISTORY,
    ),
    bind(
        Context::Global,
        Key::alt(KeyCode::Char('3')),
        Action::GoToView(2),
        "",
        GO_TO_AUTOMATIONS,
    ),
    bind(
        Context::Global,
        Key::alt(KeyCode::Char('4')),
        Action::GoToView(3),
        "",
        GO_TO_REPOSITORIES,
    ),
    bind(
        Context::Global,
        Key::alt(KeyCode::Char('5')),
        Action::GoToView(4),
        "",
        GO_TO_CATALOGUE,
    ),
    bind(
        Context::Global,
        Key::alt(KeyCode::Char('6')),
        Action::GoToView(5),
        "",
        GO_TO_EGRESS,
    ),
    bind(
        Context::Global,
        Key::char('D'),
        Action::DumpProblems,
        "",
        "dump logs: write the problem log of the last 30 minutes to a temporary file",
    ),
    bind(
        Context::Global,
        Key::code(KeyCode::F(5)),
        Action::ToggleMouse,
        "",
        MOUSE_ON_DESCRIPTION,
    ),
    bind(
        Context::Global,
        Key::char('L'),
        Action::SignIn,
        "",
        "sign in to the server again (a remote server with a login of its own)",
    ),

    // The task list.
    bind(
        Context::List,
        Key::code(KeyCode::Esc),
        Action::ViewMenu,
        "menu",
        VIEW_MENU_FROM_LIST,
    ),
    bind(Context::List, Key::code(KeyCode::Down), Action::Down, "", "cursor down"),
    bind(Context::List, Key::code(KeyCode::Up), Action::Up, "", "cursor up"),
    bind(Context::List, Key::code(KeyCode::Home), Action::Top, "", "cursor to the first task"),
    bind(Context::List, Key::code(KeyCode::End), Action::Bottom, "", "cursor to the last task"),
    bind(
        Context::List,
        Key::char(' '),
        Action::NextWaiting,
        "next waiting",
        "select the next task that waits for you",
    ),
    bind(
        Context::List,
        Key::code(KeyCode::Enter),
        Action::Open,
        "open",
        "open the task: answer it when it waits, otherwise show its details",
    ),
    bind(
        Context::List,
        Key::char('.'),
        Action::ActionMenu,
        "actions",
        "task context menu",
    ),
    bind(
        Context::List,
        Key::char('N'),
        Action::NewTask,
        "new",
        "new task",
    ),
    bind(
        Context::List,
        Key::char('z'),
        Action::ToggleDone,
        "finished",
        "hide or show finished tasks",
    ),
    bind(
        Context::List,
        Key::char('/'),
        Action::Filter,
        "",
        "filter the list by ticket, title or identifier",
    ),
    bind(
        Context::List,
        Key::char('f'),
        Action::FollowTask,
        "",
        "follow: turn on the follow of the running task and stay on the list",
    ),
    bind(
        Context::List,
        Key::char('+'),
        Action::MoveUp,
        "",
        "move the queued task one place up the queue",
    ),
    bind(
        Context::List,
        Key::char('-'),
        Action::MoveDown,
        "",
        "move the queued task one place down the queue",
    ),

    // The task details: what works on every tab. What reads the tab
    // itself is in a layer over these (below the history's).
    bind(
        Context::Details,
        Key::char('['),
        Action::PrevTab,
        "tabs",
        "previous tab",
    ),
    bind(
        Context::Details,
        Key::char(']'),
        Action::NextTab,
        "",
        "next tab",
    ),
    bind(
        Context::Details,
        Key::code(KeyCode::Tab),
        Action::SwitchFocus,
        "panel",
        "switch focus between the details and the answer panel",
    ),
    bind(
        Context::Details,
        Key::code(KeyCode::BackTab),
        Action::SwitchFocus,
        "panel",
        "switch focus between the details and the answer panel",
    ),
    bind(
        Context::Details,
        Key::char('.'),
        Action::ActionMenu,
        "actions",
        "task action panel",
    ),
    bind(
        Context::Details,
        Key::char('+'),
        Action::MoveUp,
        "",
        "move the queued task one place up the queue",
    ),
    bind(
        Context::Details,
        Key::char('-'),
        Action::MoveDown,
        "",
        "move the queued task one place down the queue",
    ),
    bind(
        Context::Details,
        Key::char('o'),
        Action::OpenLink,
        "",
        "open the task link in the browser",
    ),
    bind(
        Context::Details,
        Key::char('r'),
        Action::RetrySend,
        "",
        "send again a new task that did not reach the server",
    ),
    // The *Conductor* tab. Help only: the tab draws its own line of them, and
    // help lists them only on that tab ([`tab_of`]); so `Ctrl+R` of *State*.
    // `Tab` writes there: the answer panel never takes the focus on that tab.
    bind(
        Context::Conductor,
        Key::code(KeyCode::Tab),
        Action::Compose,
        "",
        "write to the conductor (Enter sends, Ctrl+J new line, Tab or Esc ends)",
    ),
    bind(
        Context::Conductor,
        Key::code(KeyCode::BackTab),
        Action::Compose,
        "",
        "write to the conductor (Enter sends, Ctrl+J new line, Tab or Esc ends)",
    ),
    bind(
        Context::Details,
        Key::char('u'),
        Action::UndoDecision,
        "",
        "undo the selected conductor decision (needs confirmation)",
    ),
    bind(
        Context::Details,
        Key::char('m'),
        Action::LoadMore,
        "",
        "load more chat entries",
    ),
    bind(
        Context::Details,
        Key::ctrl('r'),
        Action::RereadState,
        "",
        "read the state again",
    ),

    // The "waiting for you" panel, focus on its actions. Focus in a field
    // types text; the chooser handles those keys.
    bind(
        Context::Panel,
        Key::code(KeyCode::Tab),
        Action::SwitchFocus,
        "details",
        "back to the details; a panel with server forms folds to `[TAB] answer` and keeps the drafts",
    ),
    bind(
        Context::Panel,
        Key::code(KeyCode::BackTab),
        Action::SwitchFocus,
        "details",
        "back to the details; a panel with server forms folds to `[TAB] answer` and keeps the drafts",
    ),
    bind(
        Context::Panel,
        Key::code(KeyCode::Enter),
        Action::Submit,
        "send",
        "send; when the action has required fields, go to the first of them",
    ),
    bind(
        Context::Panel,
        Key::ctrl('j'),
        Action::Newline,
        "↵",
        "new line in a text field (also Shift+Enter and Alt+Enter when the terminal tells them apart)",
    ),
    bind(
        Context::Panel,
        Key::shift_code(KeyCode::Delete),
        Action::ClearDraft,
        "",
        "reply to the agent or the conductor: clear the text of the field, or remove the drafts of `Draft without a wait` (the terminal must report Shift)",
    ),
    bind(
        Context::Panel,
        Key::code(KeyCode::Esc),
        Action::Cancel,
        "back",
        "with server forms: leave and fold the panel as Tab does, also from a field (a confirmation keeps its own Esc); without them: from a field back to the actions, from the actions fold the panel; drafts stay",
    ),
    bind(
        Context::Panel,
        Key::code(KeyCode::Down),
        Action::Down,
        "",
        "next action (in fields: next field)",
    ),
    bind(
        Context::Panel,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "previous action (in fields: previous field)",
    ),
    bind(
        Context::Panel,
        Key::Digit,
        Action::Pick,
        "",
        "pick an action by its number",
    ),
    bind(
        Context::Panel,
        Key::code(KeyCode::PageDown),
        Action::PageDown,
        "",
        "next kind of reply (answer, chat, action), also from a field; on an unfolded question that does not fit: scroll it a page down; without server forms: scroll the description down",
    ),
    bind(
        Context::Panel,
        Key::code(KeyCode::PageUp),
        Action::PageUp,
        "",
        "previous kind of reply, also from a field; on an unfolded question that does not fit: scroll it a page up; without server forms: scroll the description up",
    ),
    bind(
        Context::Panel,
        Key::char('['),
        Action::PrevPending,
        "",
        "previous wait of the task (panel without server forms)",
    ),
    bind(
        Context::Panel,
        Key::char(']'),
        Action::NextPending,
        "",
        "next wait of the task (panel without server forms)",
    ),

    // The action menu.
    bind(
        Context::Menu,
        Key::code(KeyCode::Down),
        Action::Down,
        "selection",
        "next item",
    ),
    bind(
        Context::Menu,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "previous item",
    ),
    bind(
        Context::Menu,
        Key::Digit,
        Action::Pick,
        "",
        "pick an item by its number",
    ),
    bind(
        Context::Menu,
        Key::code(KeyCode::Enter),
        Action::Confirm,
        "run",
        "run the selected action",
    ),
    bind(
        Context::Menu,
        Key::code(KeyCode::Esc),
        Action::Cancel,
        "close",
        "close the menu",
    ),
    bind(
        Context::Menu,
        Key::char('+'),
        Action::MoveUp,
        "",
        "move the queued task one place up the queue",
    ),
    bind(
        Context::Menu,
        Key::char('-'),
        Action::MoveDown,
        "",
        "move the queued task one place down the queue",
    ),
    bind(
        Context::Menu,
        Key::char('o'),
        Action::OpenLink,
        "",
        "open the task link in the browser",
    ),
    // The confirmation window of an action `!`: the same for all of them.
    bind(
        Context::Confirm,
        Key::char('y'),
        Action::Accept,
        "confirm",
        "confirm the action shown in the window",
    ),
    bind(
        Context::Confirm,
        Key::char('n'),
        Action::Cancel,
        "cancel",
        "do nothing and go back",
    ),
    bind(
        Context::Confirm,
        Key::code(KeyCode::Esc),
        Action::Cancel,
        "",
        "do nothing and go back",
    ),
    // The window a form shows before it sends: only these keys act.
    bind(
        Context::FormConfirm,
        Key::code(KeyCode::Enter),
        Action::Accept,
        "send",
        "accept the form and send it",
    ),
    bind(
        Context::FormConfirm,
        Key::code(KeyCode::Esc),
        Action::Cancel,
        "back",
        "back to the form without sending; the typed values stay",
    ),
    // A form: new task, repositories.
    bind(
        Context::Form,
        Key::code(KeyCode::Tab),
        Action::SwitchFocus,
        "panel",
        "switch focus between the form and the next panel",
    ),
    bind(
        Context::Form,
        Key::code(KeyCode::Down),
        Action::NextField,
        "",
        "next field",
    ),
    bind(
        Context::Form,
        Key::code(KeyCode::BackTab),
        Action::SwitchFocus,
        "panel",
        "switch focus between the form and the next panel",
    ),
    bind(
        Context::Form,
        Key::code(KeyCode::Up),
        Action::PrevField,
        "",
        "previous field",
    ),
    bind(
        Context::Form,
        Key::code(KeyCode::Left),
        Action::Step,
        "",
        "previous option or cursor left",
    ),
    bind(
        Context::Form,
        Key::code(KeyCode::Right),
        Action::Step,
        "",
        "next option or cursor right",
    ),
    bind(
        Context::Form,
        Key::code(KeyCode::Enter),
        Action::Submit,
        "send",
        "send the form",
    ),
    bind(
        Context::Form,
        Key::ctrl('j'),
        Action::Newline,
        "↵",
        "new line in a text field (also Shift+Enter and Alt+Enter when the terminal tells them apart)",
    ),
    bind(
        Context::Form,
        Key::code(KeyCode::Esc),
        Action::Cancel,
        "back",
        "leave a field of the new-task form to the list, or close the form; the typed data stays",
    ),
    // The history: the list, then the details of an entry (read only).
    bind(
        Context::History,
        Key::code(KeyCode::Esc),
        Action::ViewMenu,
        "menu",
        VIEW_MENU_FROM_LIST,
    ),
    bind(
        Context::History,
        Key::code(KeyCode::Tab),
        Action::SwitchFocus,
        "details",
        "switch focus between the history list and its details",
    ),
    bind(
        Context::History,
        Key::code(KeyCode::BackTab),
        Action::SwitchFocus,
        "details",
        "switch focus between the history list and its details",
    ),
    bind(
        Context::History,
        Key::code(KeyCode::Down),
        Action::Down,
        "selection",
        "cursor down",
    ),
    bind(
        Context::History,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "cursor up",
    ),
    bind(
        Context::History,
        Key::code(KeyCode::Home),
        Action::Top,
        "",
        "to the top of the list",
    ),
    bind(
        Context::History,
        Key::code(KeyCode::End),
        Action::Bottom,
        "",
        "to the end of the list",
    ),
    bind(
        Context::History,
        Key::code(KeyCode::Enter),
        Action::Open,
        "details",
        "go to the details of the selected entry",
    ),
    bind(
        Context::History,
        Key::char('['),
        Action::PrevTab,
        "",
        "previous tab",
    ),
    bind(
        Context::History,
        Key::char(']'),
        Action::NextTab,
        "",
        "next tab",
    ),
    bind(
        Context::HistoryDetails,
        Key::char('['),
        Action::PrevTab,
        "tabs",
        "previous tab",
    ),
    bind(
        Context::HistoryDetails,
        Key::code(KeyCode::Tab),
        Action::SwitchFocus,
        "list",
        "switch focus between the history list and its details",
    ),
    bind(
        Context::HistoryDetails,
        Key::code(KeyCode::BackTab),
        Action::SwitchFocus,
        "list",
        "switch focus between the history list and its details",
    ),
    bind(
        Context::HistoryDetails,
        Key::char(']'),
        Action::NextTab,
        "",
        "next tab",
    ),

    // The layers over the details, the task's and the history's: the keys of
    // what the tab shows. They change nothing on the server, so nothing of
    // the task's menu leaks into the read-only history. Each has its own
    // `Esc`, first: on a narrow screen the details are full screen and the way
    // back must survive a shortened bar, which drops hints from the end.
    //
    // The timeline of *Progress* in the task details.
    bind(
        Context::Axis,
        Key::code(KeyCode::Esc),
        Action::Back,
        "list",
        "back to the list, keeping the selection",
    ),
    bind(
        Context::Axis,
        Key::code(KeyCode::Down),
        Action::Down,
        "steps",
        "next step",
    ),
    bind(
        Context::Axis,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "previous step",
    ),
    bind(
        Context::Axis,
        Key::code(KeyCode::Home),
        Action::Top,
        "",
        "first step",
    ),
    bind(
        Context::Axis,
        Key::code(KeyCode::End),
        Action::Bottom,
        "",
        "last step",
    ),
    bind(
        Context::Axis,
        Key::code(KeyCode::Enter),
        Action::EnterStep,
        "step conversation",
        "enter the conversation of the selected step",
    ),
    bind(
        Context::Axis,
        Key::char('f'),
        Action::Follow,
        "follow",
        "turn following of the current step on or off",
    ),
    bind(
        Context::Axis,
        Key::char('v'),
        Action::ToggleAxisRows,
        "view",
        "one-line or multi-line list of steps",
    ),
    // The timeline of *Progress* in the history: a closed run, so the steps can
    // be picked but there is nothing to follow, and no step conversation to
    // enter.
    bind(
        Context::HistoryAxis,
        Key::code(KeyCode::Esc),
        Action::Back,
        "list",
        "back to the history list",
    ),
    bind(Context::HistoryAxis, Key::code(KeyCode::Down), Action::Down, "steps", "next step"),
    bind(Context::HistoryAxis, Key::code(KeyCode::Home), Action::Top, "", "first step"),
    bind(Context::HistoryAxis, Key::code(KeyCode::End), Action::Bottom, "", "last step"),
    bind(Context::HistoryAxis, Key::code(KeyCode::Up), Action::Up, "", "previous step"),
    bind(
        Context::HistoryAxis,
        Key::char('v'),
        Action::ToggleAxisRows,
        "view",
        "one-line or multi-line list of steps",
    ),
    // The conversation of the step picked on the timeline.
    bind(
        Context::StepConversation,
        Key::code(KeyCode::Esc),
        Action::LeaveStep,
        "timeline",
        "back to the timeline, to the same step",
    ),
    bind(
        Context::StepConversation,
        Key::code(KeyCode::Down),
        Action::Down,
        "item",
        "next item",
    ),
    bind(
        Context::StepConversation,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "previous item",
    ),
    bind(
        Context::StepConversation,
        Key::code(KeyCode::PageDown),
        Action::PageDown,
        "",
        "page down",
    ),
    bind(
        Context::StepConversation,
        Key::code(KeyCode::PageUp),
        Action::PageUp,
        "",
        "page up",
    ),
    bind(
        Context::StepConversation,
        Key::code(KeyCode::Home),
        Action::Top,
        "",
        "to the top",
    ),
    bind(
        Context::StepConversation,
        Key::code(KeyCode::End),
        Action::Bottom,
        "",
        "to the end",
    ),
    bind(
        Context::StepConversation,
        Key::code(KeyCode::Enter),
        Action::Expand,
        "expand",
        "expand or collapse the entry",
    ),
    bind(
        Context::StepConversation,
        Key::char('v'),
        Action::NextConversationView,
        "view",
        "next conversation view",
    ),
    bind(
        Context::StepConversation,
        Key::char('r'),
        Action::RawEntry,
        "source",
        "show or hide the source of the entry",
    ),
    // The complete agent conversation reuses reading navigation through its
    // stack, while its view-specific keys do not alter generic readers.
    bind(
        Context::AgentConversation,
        Key::char('v'),
        Action::NextConversationView,
        "view",
        "next conversation view",
    ),
    bind(
        Context::AgentConversation,
        Key::char('r'),
        Action::RawEntry,
        "source",
        "show or hide the source of the entry",
    ),
    bind(
        Context::AgentConversation,
        Key::char('f'),
        Action::Follow,
        "track",
        "turn tracking of the newest step and its newest entry on or off",
    ),
    bind(
        Context::AgentConversation,
        Key::code(KeyCode::Left),
        Action::NewerStep,
        "steps",
        "newer step (left on the step bar)",
    ),
    bind(
        Context::AgentConversation,
        Key::code(KeyCode::Right),
        Action::OlderStep,
        "",
        "older step (right on the step bar)",
    ),
    // Every other tab: reading what it shows.
    bind(
        Context::Reading,
        Key::code(KeyCode::Esc),
        Action::Back,
        "list",
        "back to the list",
    ),
    bind(
        Context::Reading,
        Key::code(KeyCode::Down),
        Action::Down,
        "item",
        "next item",
    ),
    bind(
        Context::Reading,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "previous item",
    ),
    bind(
        Context::Reading,
        Key::code(KeyCode::PageDown),
        Action::PageDown,
        "",
        "page down",
    ),
    bind(
        Context::Reading,
        Key::code(KeyCode::PageUp),
        Action::PageUp,
        "",
        "page up",
    ),
    bind(
        Context::Reading,
        Key::code(KeyCode::Home),
        Action::Top,
        "",
        "to the top",
    ),
    bind(
        Context::Reading,
        Key::code(KeyCode::End),
        Action::Bottom,
        "",
        "to the end",
    ),
    bind(
        Context::Reading,
        Key::code(KeyCode::Enter),
        Action::Expand,
        "expand",
        "expand or collapse the entry",
    ),
    bind(
        Context::Reading,
        Key::char('v'),
        Action::RawEntry,
        "",
        "raw view of the entry",
    ),
    bind(
        Context::Reading,
        Key::ctrl('v'),
        Action::RawAll,
        "",
        "raw view of the whole",
    ),
    bind(
        Context::Reading,
        Key::char('f'),
        Action::Follow,
        "",
        "turn following of new entries on or off",
    ),
    // The chat list of the *Conductor* tab. Help only: the tab draws its own
    // line of keys, and help lists them only on that tab ([`tab_of`]).
    bind(
        Context::Reading,
        Key::code(KeyCode::Left),
        Action::PrevChat,
        "",
        "chat to the left in the chat list (first: new chat)",
    ),
    bind(
        Context::Reading,
        Key::code(KeyCode::Right),
        Action::NextChat,
        "",
        "chat to the right in the chat list",
    ),
    // The repositories: a list and a description. `a` and `d` change the
    // owner's folder, so they are a layer that is there only with the folder.
    // The list itself is the chooser, which reads the panel's keys for moving.
    bind(
        Context::Repositories,
        Key::code(KeyCode::Esc),
        Action::ViewMenu,
        "menu",
        VIEW_MENU_FROM_LIST,
    ),
    bind(
        Context::RepositoryEdits,
        Key::char('a'),
        Action::AddRepository,
        "add",
        "add a repository to your catalogue folder",
    ),
    bind(
        Context::RepositoryEdits,
        Key::char('d'),
        Action::RemoveRepository,
        "delete",
        "delete the selected repository from your catalogue folder (needs confirmation)",
    ),
    bind(
        Context::Repositories,
        Key::code(KeyCode::Down),
        Action::Down,
        "selection",
        "next repository",
    ),
    bind(
        Context::Repositories,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "previous repository",
    ),
    bind(
        Context::Repositories,
        Key::Digit,
        Action::Pick,
        "",
        "pick a repository by its number",
    ),
    bind(
        Context::Repositories,
        Key::code(KeyCode::PageDown),
        Action::PageDown,
        "",
        "scroll the description down",
    ),
    bind(
        Context::Repositories,
        Key::code(KeyCode::PageUp),
        Action::PageUp,
        "",
        "scroll the description up",
    ),

    // The task egress view: the own entries and the set entries, the switch,
    // and the blocked attempts under them.
    bind(
        Context::Egress,
        Key::code(KeyCode::Esc),
        Action::ViewMenu,
        "menu",
        VIEW_MENU_FROM_LIST,
    ),
    bind(
        Context::Egress,
        Key::char('a'),
        Action::AddEgressEntry,
        "add",
        "add an own entry: host, host:22,2222 or 10.0.0.0/8:5432",
    ),
    bind(
        Context::Egress,
        Key::char('d'),
        Action::RemoveEgressEntry,
        "delete",
        "delete the selected own entry (needs confirmation); set entries change only in their set",
    ),
    bind(
        Context::Egress,
        Key::char('o'),
        Action::ToggleEgress,
        "on/off",
        "turn the egress filter on or off; not while the platform administrator requires it",
    ),
    bind(
        Context::Egress,
        Key::code(KeyCode::Down),
        Action::Down,
        "selection",
        "next entry",
    ),
    bind(
        Context::Egress,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "previous entry",
    ),

    // The catalogue view: the sources, the details of one, and the actions.
    // `Tab` and `Shift+Tab` go round the three panels as in the other views;
    // `N` and `E` open the editor of catalog sets in each of them, and not
    // while a question is open.
    bind(
        Context::CatalogueSets,
        Key::code(KeyCode::Enter),
        Action::Confirm,
        "only this set",
        "limit the actions to the selected source, with its own approval and check",
    ),
    bind(
        Context::CatalogueSets,
        Key::code(KeyCode::Esc),
        Action::ViewMenu,
        "menu",
        VIEW_MENU_FROM_LIST,
    ),
    bind(
        Context::CatalogueSets,
        Key::char('N'),
        Action::NewSet,
        "new set",
        NEW_SET,
    ),
    bind(
        Context::CatalogueSets,
        Key::char('E'),
        Action::EditSet,
        "edit set",
        EDIT_SET,
    ),
    bind(
        Context::CatalogueSets,
        Key::code(KeyCode::Tab),
        Action::SwitchFocus,
        "focus",
        "move the focus: sets, details, actions (Shift+Tab goes back)",
    ),
    bind(
        Context::CatalogueSets,
        Key::code(KeyCode::BackTab),
        Action::SwitchFocus,
        "focus",
        "move the focus: sets, details, actions (Shift+Tab goes back)",
    ),
    bind(
        Context::CatalogueSets,
        Key::code(KeyCode::Down),
        Action::Down,
        "",
        "next source",
    ),
    bind(
        Context::CatalogueSets,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "previous source",
    ),
    bind(
        Context::CatalogueDetails,
        Key::code(KeyCode::Esc),
        Action::Back,
        "sets",
        "back to the sets",
    ),
    bind(
        Context::CatalogueDetails,
        Key::char('N'),
        Action::NewSet,
        "new set",
        NEW_SET,
    ),
    bind(
        Context::CatalogueDetails,
        Key::char('E'),
        Action::EditSet,
        "edit set",
        EDIT_SET,
    ),
    bind(
        Context::CatalogueDetails,
        Key::code(KeyCode::Tab),
        Action::SwitchFocus,
        "focus",
        "move the focus: sets, details, actions (Shift+Tab goes back)",
    ),
    bind(
        Context::CatalogueDetails,
        Key::code(KeyCode::BackTab),
        Action::SwitchFocus,
        "focus",
        "move the focus: sets, details, actions (Shift+Tab goes back)",
    ),
    bind(
        Context::CatalogueDetails,
        Key::code(KeyCode::Down),
        Action::Down,
        "",
        "scroll the text a line down",
    ),
    bind(
        Context::CatalogueDetails,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "scroll the text a line up",
    ),
    bind(
        Context::CatalogueDetails,
        Key::code(KeyCode::PageDown),
        Action::PageDown,
        "scroll",
        "scroll the text a page down",
    ),
    bind(
        Context::CatalogueDetails,
        Key::code(KeyCode::PageUp),
        Action::PageUp,
        "",
        "scroll the text a page up",
    ),
    bind(
        Context::CatalogueDetails,
        Key::code(KeyCode::Home),
        Action::Top,
        "",
        "to the start of the text",
    ),
    bind(
        Context::CatalogueDetails,
        Key::code(KeyCode::End),
        Action::Bottom,
        "",
        "to the end of the text",
    ),
    bind(
        Context::CatalogueActions,
        Key::code(KeyCode::Enter),
        Action::Confirm,
        "choose",
        "do what the selected entry says; what changes something asks first",
    ),
    bind(
        Context::CatalogueActions,
        Key::code(KeyCode::Esc),
        Action::Back,
        "back",
        "show every action again; without a limit, back to the sets",
    ),
    bind(
        Context::CatalogueActions,
        Key::char('N'),
        Action::NewSet,
        "new set",
        NEW_SET,
    ),
    bind(
        Context::CatalogueActions,
        Key::char('E'),
        Action::EditSet,
        "edit set",
        EDIT_SET,
    ),
    bind(
        Context::CatalogueActions,
        Key::code(KeyCode::Tab),
        Action::SwitchFocus,
        "focus",
        "move the focus: sets, details, actions (Shift+Tab goes back)",
    ),
    bind(
        Context::CatalogueActions,
        Key::code(KeyCode::BackTab),
        Action::SwitchFocus,
        "focus",
        "move the focus: sets, details, actions (Shift+Tab goes back)",
    ),
    bind(
        Context::CatalogueActions,
        Key::code(KeyCode::Down),
        Action::Down,
        "",
        "next entry",
    ),
    bind(
        Context::CatalogueActions,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "previous entry",
    ),
    bind(
        Context::CatalogueActions,
        Key::Digit,
        Action::Pick,
        "",
        "pick an entry by its number",
    ),
    bind(
        Context::CatalogueActions,
        Key::code(KeyCode::PageDown),
        Action::PageDown,
        "scroll",
        "scroll the details a page down",
    ),
    bind(
        Context::CatalogueActions,
        Key::code(KeyCode::PageUp),
        Action::PageUp,
        "",
        "scroll the details a page up",
    ),
    bind(
        Context::CatalogueActions,
        Key::code(KeyCode::Home),
        Action::Top,
        "",
        "to the start of the details",
    ),
    bind(
        Context::CatalogueActions,
        Key::code(KeyCode::End),
        Action::Bottom,
        "",
        "to the end of the details",
    ),
    // A question of that view: the text above it is what the answer is about.
    bind(
        Context::CatalogueConfirm,
        Key::char('y'),
        Action::Accept,
        "yes",
        "answer yes to the question",
    ),
    bind(
        Context::CatalogueConfirm,
        Key::char('n'),
        Action::Cancel,
        "no",
        "do nothing and go back",
    ),
    bind(
        Context::CatalogueConfirm,
        Key::code(KeyCode::Esc),
        Action::Cancel,
        "",
        "do nothing and go back",
    ),
    bind(
        Context::CatalogueConfirm,
        Key::code(KeyCode::Down),
        Action::Down,
        "",
        "scroll the text a line down",
    ),
    bind(
        Context::CatalogueConfirm,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "scroll the text a line up",
    ),
    bind(
        Context::CatalogueConfirm,
        Key::code(KeyCode::PageDown),
        Action::PageDown,
        "scroll",
        "scroll the text a page down",
    ),
    bind(
        Context::CatalogueConfirm,
        Key::code(KeyCode::PageUp),
        Action::PageUp,
        "",
        "scroll the text a page up",
    ),
    bind(
        Context::CatalogueConfirm,
        Key::code(KeyCode::Home),
        Action::Top,
        "",
        "to the start of the text",
    ),
    bind(
        Context::CatalogueConfirm,
        Key::code(KeyCode::End),
        Action::Bottom,
        "",
        "to the end of the text",
    ),
    // The queues (read only): the list, then one queue with its automations.
    bind(
        Context::Queues,
        Key::code(KeyCode::Esc),
        Action::ViewMenu,
        "menu",
        VIEW_MENU_FROM_LIST,
    ),
    bind(
        Context::Queues,
        Key::code(KeyCode::Enter),
        Action::Open,
        "open",
        "open the selected queue: its automations and its entries",
    ),
    bind(
        Context::Queues,
        Key::code(KeyCode::Down),
        Action::Down,
        "",
        "next queue",
    ),
    bind(
        Context::Queues,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "previous queue",
    ),
    bind(
        Context::Queues,
        Key::Digit,
        Action::Pick,
        "",
        "pick a queue by its number",
    ),
    bind(
        Context::Queues,
        Key::code(KeyCode::PageDown),
        Action::PageDown,
        "",
        "scroll the description down",
    ),
    bind(
        Context::Queues,
        Key::code(KeyCode::PageUp),
        Action::PageUp,
        "",
        "scroll the description up",
    ),
    bind(
        Context::QueueDetail,
        Key::code(KeyCode::Esc),
        Action::Back,
        "queues",
        "back to the list of queues",
    ),
    bind(
        Context::QueueDetail,
        Key::code(KeyCode::Enter),
        Action::Open,
        "errors",
        "show the kept errors of the selected automation with their stderr and stdout",
    ),
    bind(
        Context::QueueDetail,
        Key::code(KeyCode::Down),
        Action::Down,
        "",
        "next automation",
    ),
    bind(
        Context::QueueDetail,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "previous automation",
    ),
    bind(
        Context::QueueDetail,
        Key::Digit,
        Action::Pick,
        "",
        "pick an automation by its number",
    ),
    bind(
        Context::QueueDetail,
        Key::code(KeyCode::PageDown),
        Action::PageDown,
        "",
        "scroll the entries down",
    ),
    bind(
        Context::QueueDetail,
        Key::code(KeyCode::PageUp),
        Action::PageUp,
        "",
        "scroll the entries up",
    ),
    bind(
        Context::QueueErrors,
        Key::code(KeyCode::Esc),
        Action::Back,
        "queue",
        "back to the queue",
    ),
    bind(
        Context::QueueErrors,
        Key::code(KeyCode::Down),
        Action::Down,
        "",
        "scroll down a line",
    ),
    bind(
        Context::QueueErrors,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "scroll up a line",
    ),
    bind(
        Context::QueueErrors,
        Key::code(KeyCode::PageDown),
        Action::PageDown,
        "",
        "scroll down a page",
    ),
    bind(
        Context::QueueErrors,
        Key::code(KeyCode::PageUp),
        Action::PageUp,
        "",
        "scroll up a page",
    ),
    bind(
        Context::QueueErrors,
        Key::code(KeyCode::Home),
        Action::Top,
        "",
        "to the first line",
    ),
    bind(
        Context::QueueErrors,
        Key::code(KeyCode::End),
        Action::Bottom,
        "",
        "to the last line",
    ),
    // The view menu: it takes every key while it is open (the modal
    // contract), so it lists its own `q` and `Alt+1…6`.
    bind(
        Context::ViewMenu,
        Key::code(KeyCode::Up),
        Action::Up,
        "",
        "previous item",
    ),
    bind(
        Context::ViewMenu,
        Key::code(KeyCode::Down),
        Action::Down,
        "",
        "next item",
    ),
    bind(
        Context::ViewMenu,
        Key::code(KeyCode::Enter),
        Action::Confirm,
        "select",
        "open the selected view or item; the current view only closes the menu",
    ),
    bind(
        Context::ViewMenu,
        Key::code(KeyCode::Esc),
        Action::Cancel,
        "close",
        "close the menu and change nothing",
    ),
    bind(
        Context::ViewMenu,
        Key::char('q'),
        Action::Quit,
        "quit",
        "on Quit quit narsor; elsewhere go to Quit",
    ),
    bind(
        Context::ViewMenu,
        Key::alt(KeyCode::Char('1')),
        Action::GoToView(0),
        "",
        GO_TO_TASKS,
    ),
    bind(
        Context::ViewMenu,
        Key::alt(KeyCode::Char('2')),
        Action::GoToView(1),
        "",
        GO_TO_HISTORY,
    ),
    bind(
        Context::ViewMenu,
        Key::alt(KeyCode::Char('3')),
        Action::GoToView(2),
        "",
        GO_TO_AUTOMATIONS,
    ),
    bind(
        Context::ViewMenu,
        Key::alt(KeyCode::Char('4')),
        Action::GoToView(3),
        "",
        GO_TO_REPOSITORIES,
    ),
    bind(
        Context::ViewMenu,
        Key::alt(KeyCode::Char('5')),
        Action::GoToView(4),
        "",
        GO_TO_CATALOGUE,
    ),
    bind(
        Context::ViewMenu,
        Key::alt(KeyCode::Char('6')),
        Action::GoToView(5),
        "",
        GO_TO_EGRESS,
    ),
    // The `?` help window: these keys scroll it; any other key closes it.
    bind(Context::Help, Key::code(KeyCode::Up), Action::Up, "", "scroll the help up"),
    bind(Context::Help, Key::code(KeyCode::Down), Action::Down, "", "scroll the help down"),
    bind(
        Context::Help,
        Key::code(KeyCode::PageUp),
        Action::PageUp,
        "",
        "scroll the help one page up",
    ),
    bind(
        Context::Help,
        Key::code(KeyCode::PageDown),
        Action::PageDown,
        "",
        "scroll the help one page down",
    ),
];

/// Whether the terminal tells `Shift+Enter` and `Alt+Enter` from `Enter`
/// (the keyboard enhancement protocol). Set once, when the terminal is taken
/// over; it only decides which keys the bar and help promise.
static MODIFIERS_DISTINGUISHED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// A thread's own answer to [`modifiers_distinguished`], so that tests
    /// can run side by side without sharing the process flag.
    static MODIFIERS_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Records whether the terminal reports modifiers on `Enter`.
pub fn set_modifiers_distinguished(distinguished: bool) {
    MODIFIERS_DISTINGUISHED.store(distinguished, Ordering::SeqCst);
}

/// Whether the terminal reports modifiers on `Enter`; what the bar and help
/// may promise.
pub fn modifiers_distinguished() -> bool {
    MODIFIERS_OVERRIDE
        .with(Cell::get)
        .unwrap_or_else(|| MODIFIERS_DISTINGUISHED.load(Ordering::SeqCst))
}

/// Overrides [`modifiers_distinguished`] on the calling thread only (`None`
/// takes the override away). For tests.
pub fn override_modifiers_distinguished(distinguished: Option<bool>) {
    MODIFIERS_OVERRIDE.with(|cell| cell.set(distinguished));
}

/// The one rule of the new line: `Ctrl+J` always; `Enter` carrying Shift or
/// Alt, which only a terminal that reports modifiers delivers (any other
/// sends a plain `Enter`, and that sends). Decided on the raw event, because
/// [`Key::matches`] does not see Shift.
pub fn is_newline(event: &KeyEvent) -> bool {
    match event.code {
        KeyCode::Char('j') => (event.modifiers - KeyModifiers::SHIFT) == KeyModifiers::CONTROL,
        KeyCode::Enter => {
            event
                .modifiers
                .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
                && !event.modifiers.contains(KeyModifiers::CONTROL)
        }
        _ => false,
    }
}

/// The keys of the new line that work in this terminal, as written.
pub fn newline_keys() -> Vec<&'static str> {
    if modifiers_distinguished() {
        vec!["Ctrl+J", "Shift+Enter", "Alt+Enter"]
    } else {
        vec!["Ctrl+J"]
    }
}

/// What `event` does in `stack`: the layer's keys first, then the base's,
/// then the global ones where the base inherits them.
pub fn lookup(stack: impl Into<Stack>, event: &KeyEvent) -> Option<Action> {
    let stack = stack.into();
    let action = lookup_in(BINDINGS, stack, event)?;
    (stack.layer != Some(Context::AgentConversation) || action != Action::RawAll).then_some(action)
}

/// [`lookup`] over an arbitrary table.
pub fn lookup_in(
    bindings: &[Binding],
    stack: impl Into<Stack>,
    event: &KeyEvent,
) -> Option<Action> {
    let stack = stack.into();
    if matches!(stack.base, Context::Panel | Context::Form) && is_newline(event) {
        return Some(Action::Newline);
    }
    stack
        .scopes()
        .find_map(|scope| {
            bindings
                .iter()
                .find(|binding| binding.context == scope && binding.key.matches(event))
        })
        .map(|binding| binding.action)
}

/// The first key that does `action` in `stack`, as it is written in the bar
/// and in help; for text that names a key.
pub fn key_of(stack: impl Into<Stack>, action: Action) -> Option<String> {
    let binding = stack.into().scopes().find_map(|scope| {
        BINDINGS
            .iter()
            .find(|binding| binding.context == scope && binding.action == action)
    })?;
    Some(if action == Action::Newline {
        newline_keys().join("/")
    } else {
        binding.key.display()
    })
}

/// The actions that may have more than one key in one stack, each with the
/// exact keys it may have. Everything else has one key (R11); a row that
/// gives an action a second key fails [`check_consistency`].
const MORE_KEYS_ALLOWED: &[(Action, &[Key])] = &[
    // `Esc` on a view's root list is the main way to the view menu, and
    // `Alt+0` the accelerator from anywhere, which a terminal may take for
    // its own tabs (R8, R13).
    (
        Action::ViewMenu,
        &[Key::code(KeyCode::Esc), Key::alt(KeyCode::Char('0'))],
    ),
    // `Tab` and `Shift+Tab` are the two directions of one focus cycle.
    (
        Action::SwitchFocus,
        &[Key::code(KeyCode::Tab), Key::code(KeyCode::BackTab)],
    ),
    // On *Conductor* the same two keys go into the chat box and out of it.
    (
        Action::Compose,
        &[Key::code(KeyCode::Tab), Key::code(KeyCode::BackTab)],
    ),
    // The key gives the direction of the step, as a digit gives the entry.
    (
        Action::Step,
        &[Key::code(KeyCode::Left), Key::code(KeyCode::Right)],
    ),
    // The `y` / `n` window: `n` is its answer, `Esc` closes every window.
    (Action::Cancel, &[Key::char('n'), Key::code(KeyCode::Esc)]),
];

/// The actions of `stack` that answer to more than one key, as problems.
/// `rows` are the stack's rows in lookup order; a row whose key an earlier
/// row takes is never reached, so its key does not count.
fn actions_with_more_keys(stack: Stack, rows: &[&Binding]) -> Vec<String> {
    let mut keys_of: Vec<(Action, Vec<Key>)> = Vec::new();
    for (index, binding) in rows.iter().enumerate() {
        if rows[..index].iter().any(|other| other.key == binding.key) {
            continue;
        }
        match keys_of
            .iter_mut()
            .find(|(action, _)| *action == binding.action)
        {
            Some((_, keys)) => keys.push(binding.key),
            None => keys_of.push((binding.action, vec![binding.key])),
        }
    }
    keys_of
        .into_iter()
        .filter(|(action, keys)| {
            keys.len() > 1
                && !MORE_KEYS_ALLOWED.iter().any(|(allowed, allowed_keys)| {
                    allowed == action && keys.iter().all(|key| allowed_keys.contains(key))
                })
        })
        .map(|(action, keys)| {
            let keys: Vec<String> = keys.iter().map(|key| key.display()).collect();
            format!(
                "({}) {action:?} has more than one key: {}",
                stack_name(stack),
                keys.join(", ")
            )
        })
        .collect()
}

/// How a problem names `stack`: the layer over the base, or the base.
fn stack_name(stack: Stack) -> String {
    match stack.layer {
        Some(layer) => format!("{} over {}", layer.name(), stack.base.name()),
        None => stack.base.name().to_string(),
    }
}

/// Why a table is not consistent: one message per problem. Every stack the
/// interface can be in ([`Stack::all`]) is checked whole, so a key may not
/// mean two things in one context, nor in a layer and its base, nor shadow a
/// global key, and an action may not have two keys (`MORE_KEYS_ALLOWED`
/// names the few that may).
pub fn check_consistency(bindings: &[Binding]) -> Result<(), Vec<String>> {
    let mut problems = Vec::new();
    for binding in bindings {
        if binding.description.trim().is_empty() {
            problems.push(format!(
                "({}, {}) has no description",
                binding.context.name(),
                binding.key.display()
            ));
        }
    }
    for stack in Stack::all() {
        // In the order a key is looked up: an earlier row shadows a later one.
        let rows: Vec<&Binding> = stack
            .scopes()
            .flat_map(|scope| bindings.iter().filter(move |row| row.context == scope))
            .collect();
        for (index, binding) in rows.iter().enumerate() {
            let label = binding.key.display();
            for other in rows[..index]
                .iter()
                .filter(|other| other.key == binding.key)
            {
                // Agent conversations deliberately refine the generic reader:
                // `v` changes their projection while generic readers retain
                // their local raw shortcut. The *Conductor* tab refines `Tab`
                // of the details: there it opens the chat box.
                if (other.context == Context::AgentConversation
                    && binding.context == Context::Reading)
                    || (matches!(
                        other.context,
                        Context::AgentConversation | Context::StepConversation | Context::Conductor
                    ) && binding.context == Context::Details)
                {
                    continue;
                }
                let problem = if other.context == binding.context {
                    format!(
                        "({}, {label}) is bound twice: {:?} and {:?}",
                        binding.context.name(),
                        other.action,
                        binding.action
                    )
                } else {
                    format!(
                        "({}, {label}) shadows ({}, {label})",
                        other.context.name(),
                        binding.context.name()
                    )
                };
                if !problems.contains(&problem) {
                    problems.push(problem);
                }
            }
        }
        for problem in actions_with_more_keys(stack, &rows) {
            if !problems.contains(&problem) {
                problems.push(problem);
            }
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

/// One line of help: the keys that do one thing, and what it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpEntry {
    /// The context the keys belong to.
    pub context: Context,
    pub action: Action,
    /// The keys, as written (`↓`, `Ctrl+J`, `Tab/Shift+Tab`).
    pub keys: String,
    /// The label for the bar; empty when the row is help-only.
    pub label: &'static str,
    /// What it does.
    pub description: &'static str,
}

/// The help for `stack`: the layer's keys, the base's, then the global ones
/// the base inherits. Keys that do the same thing are written on one line.
pub fn help_entries(stack: impl Into<Stack>) -> Vec<HelpEntry> {
    let stack = stack.into();
    let bindings: Vec<_> = BINDINGS
        .iter()
        .copied()
        .filter(|binding| {
            !(stack.layer == Some(Context::AgentConversation) && binding.action == Action::RawAll)
        })
        .collect();
    help_entries_in(&bindings, stack)
}

/// [`help_entries`] over an arbitrary table.
pub fn help_entries_in(bindings: &[Binding], stack: impl Into<Stack>) -> Vec<HelpEntry> {
    let stack = stack.into();
    let mut entries: Vec<(Context, Action, Vec<String>, &Binding)> = Vec::new();
    for scope in stack.scopes() {
        for binding in bindings.iter().filter(|binding| binding.context == scope) {
            let key = binding.key.display();
            match entries.iter_mut().find(|(entry_scope, action, ..)| {
                *entry_scope == scope && *action == binding.action
            }) {
                Some((_, _, keys, _)) => keys.push(key),
                None => entries.push((scope, binding.action, vec![key], binding)),
            }
        }
    }
    entries
        .into_iter()
        .map(|(context, action, keys, binding)| HelpEntry {
            context,
            action,
            keys: if action == Action::Newline {
                newline_keys().join("/")
            } else {
                keys.join("/")
            },
            label: binding.label,
            description: binding.description,
        })
        .collect()
}

/// The shortcut bar for `stack`: `key label` pairs, in the order of help,
/// only the rows that carry a label.
pub fn hints(stack: impl Into<Stack>) -> Vec<(String, &'static str)> {
    help_entries(stack)
        .into_iter()
        .filter(|entry| !entry.label.is_empty())
        .map(|entry| (entry.keys, entry.label))
        .collect()
}

/// The shortcut bar for `stack`: the one key that opens help, where help
/// opens. Where typed text must not be intercepted the bar is empty, since
/// `?` is text there. Every other key is in help ([`help_content`]).
/// The hint is dropped when it does not fit `width`.
pub fn hint_line(stack: impl Into<Stack>, styles: &Styles, width: usize) -> Line<'static> {
    let stack = stack.into();
    // The Catalogue view has keys that its owner needs at hand: the bar lists
    // every key that carries a label, then help (once, as `help`).
    if stack.scopes().any(|scope| {
        matches!(
            scope,
            Context::CatalogueSets
                | Context::CatalogueDetails
                | Context::CatalogueActions
                | Context::CatalogueConfirm
        )
    }) {
        let help = key_of(stack, Action::Help).map(|key| (key, "help"));
        let keys = help_entries(stack)
            .into_iter()
            .filter(|entry| !entry.label.is_empty() && entry.action != Action::Help)
            .map(|entry| (entry.keys, entry.label));
        return hint_line_from(keys.chain(help).collect(), styles, width);
    }
    // On a view's root list `Esc` opens the view menu, and the bar says so
    // (R15); `Alt+0`, which a terminal may take, is only in help.
    let menu = stack
        .scopes()
        .filter(|scope| *scope != Context::Global)
        .find_map(|scope| {
            BINDINGS
                .iter()
                .find(|binding| binding.context == scope && binding.action == Action::ViewMenu)
        })
        .map(|binding| (binding.key.display(), binding.label));
    let help = key_of(stack, Action::Help).map(|key| (key, "help"));
    hint_line_from(menu.into_iter().chain(help).collect(), styles, width)
}

/// The bar of a window that takes every key (the view menu): all its keys
/// that carry a label, in the order of help.
pub fn modal_hint_line(stack: impl Into<Stack>, styles: &Styles, width: usize) -> Line<'static> {
    hint_line_from(hints(stack), styles, width)
}

/// The bar made of `hints`, each key in its cap and its label after it; the
/// hints that do not fit `width` are dropped.
pub(crate) fn hint_line_from(
    hints: Vec<(String, &'static str)>,
    styles: &Styles,
    width: usize,
) -> Line<'static> {
    let mut spans = Vec::new();
    let mut used = 0;
    for (keys, label) in hints {
        let needed = keys.chars().count() + label.chars().count() + 3;
        if used + needed > width {
            break;
        }
        used += needed;
        spans.push(Span::styled(format!(" {keys} "), styles.key_cap()));
        spans.push(Span::raw(format!("{label} ")));
    }
    Line::from(spans)
}

/// The actions a conversation in its RAW projection does not take: the
/// payload is already visible and entries do not expand.
const RAW_HIDDEN: [Action; 3] = [Action::Expand, Action::RawEntry, Action::RawAll];

/// Opposite actions that share one row of help, first key first (R8).
const PAIRS: &[(Action, Action)] = &[
    (Action::Up, Action::Down),
    (Action::PrevField, Action::NextField),
    (Action::PrevTab, Action::NextTab),
    (Action::PrevPending, Action::NextPending),
    (Action::MoveUp, Action::MoveDown),
    (Action::PageUp, Action::PageDown),
    (Action::Top, Action::Bottom),
    (Action::NewerStep, Action::OlderStep),
    (Action::PrevChat, Action::NextChat),
];

/// The short name of a global key in help's "everywhere" block; the mouse
/// key names what it does now.
pub fn everywhere_label(action: Action, mouse_captured: bool) -> Option<&'static str> {
    Some(match action {
        Action::Help => "help",
        Action::Quit => "quit",
        Action::ViewMenu => "view menu",
        Action::GoToView(0) => "Tasks",
        Action::GoToView(1) => "History",
        Action::GoToView(2) => "Automations",
        Action::GoToView(3) => "Repositories",
        Action::GoToView(4) => "Catalogue",
        Action::GoToView(5) => "Egress",
        Action::DumpProblems => "dump logs",
        Action::ToggleMouse if mouse_captured => "mouse off",
        Action::ToggleMouse => "mouse on",
        Action::SignIn => "sign in",
        _ => return None,
    })
}

/// One row of help: the keys, as written (`↑/↓`, `Tab/Shift+Tab`), and what
/// they do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpRow {
    /// The context the keys belong to.
    pub context: Context,
    /// What the first key does; a pair's row carries its first action.
    pub actions: Vec<Action>,
    pub keys: String,
    pub description: String,
}

/// The rows of one section of help's "here" part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpSection {
    pub section: Section,
    pub rows: Vec<HelpRow>,
}

/// What the `?` help shows: the keys of the place ("here"), in sections, and
/// the global keys ("everywhere") as `key label` pairs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HelpContent {
    /// The sections that have keys, in [`Section::ALL`] order.
    pub here: Vec<HelpSection>,
    /// The global keys with their short labels; empty where the place does
    /// not inherit them (R7).
    pub everywhere: Vec<(String, &'static str)>,
}

impl HelpContent {
    /// Every row of the "here" part, section after section.
    pub fn rows(&self) -> impl Iterator<Item = &HelpRow> {
        self.here.iter().flat_map(|section| section.rows.iter())
    }
}

/// What help shows for `stack` while `tab` is shown (`None`: a tab with no
/// keys of its own, or no tab at all). `raw` is an agent conversation in its
/// RAW projection; `mouse_captured` names what `F5` does now.
pub fn help_content(
    stack: impl Into<Stack>,
    tab: Option<TabKeys>,
    raw: bool,
    mouse_captured: bool,
) -> HelpContent {
    help_content_in(BINDINGS, stack, tab, raw, mouse_captured)
}

/// [`help_content`] over an arbitrary table.
///
/// The rows are taken in lookup order over the whole table, and a row whose
/// key an earlier row has is never reached, so it is not listed (R1). Only
/// then are the rows of another tab and the actions RAW hides dropped: a key
/// the layer takes does not fall through to its base because the layer
/// ignores it now.
pub fn help_content_in(
    bindings: &[Binding],
    stack: impl Into<Stack>,
    tab: Option<TabKeys>,
    raw: bool,
    mouse_captured: bool,
) -> HelpContent {
    let stack = stack.into();
    let mut reached: Vec<&Binding> = Vec::new();
    for scope in stack.scopes() {
        for binding in bindings.iter().filter(|binding| binding.context == scope) {
            if !reached.iter().any(|earlier| earlier.key == binding.key) {
                reached.push(binding);
            }
        }
    }
    let shown = reached.into_iter().filter(|binding| {
        let hidden_by_raw = raw && RAW_HIDDEN.contains(&binding.action);
        let hidden_by_layer =
            stack.layer == Some(Context::AgentConversation) && binding.action == Action::RawAll;
        let other_tab = tab_of(binding.action).is_some_and(|only| Some(only) != tab);
        !hidden_by_raw && !hidden_by_layer && !other_tab
    });

    // One row per action of a context, its keys and descriptions in order.
    let mut rows: Vec<(HelpRow, Vec<&'static str>)> = Vec::new();
    for binding in shown {
        let key = binding.key.display();
        match rows
            .iter_mut()
            .find(|(row, _)| row.context == binding.context && row.actions[0] == binding.action)
        {
            Some((row, descriptions)) => {
                row.keys = format!("{}/{key}", row.keys);
                descriptions.push(binding.description);
            }
            None => rows.push((
                HelpRow {
                    context: binding.context,
                    actions: vec![binding.action],
                    keys: key,
                    description: String::new(),
                },
                vec![binding.description],
            )),
        }
    }
    let mut rows: Vec<HelpRow> = rows
        .into_iter()
        .map(|(mut row, descriptions)| {
            if row.actions[0] == Action::Newline {
                row.keys = newline_keys().join("/");
            }
            row.description = joined(&descriptions);
            row
        })
        .collect();

    let everywhere = rows
        .iter()
        .filter(|row| row.context == Context::Global)
        .filter_map(|row| {
            everywhere_label(row.actions[0], mouse_captured).map(|label| (row.keys.clone(), label))
        })
        .collect();
    rows.retain(|row| row.context != Context::Global);
    merge_pairs(&mut rows);

    let here = Section::ALL
        .into_iter()
        .map(|section| HelpSection {
            section,
            rows: rows
                .iter()
                .filter(|row| section_of(row.actions[0]) == section)
                .cloned()
                .collect(),
        })
        .filter(|section| !section.rows.is_empty())
        .collect();
    HelpContent { here, everywhere }
}

/// The descriptions of one row: each once, joined with ` / `.
fn joined(descriptions: &[&str]) -> String {
    let mut unique: Vec<&str> = Vec::new();
    for description in descriptions {
        if !unique.contains(description) {
            unique.push(description);
        }
    }
    unique.join(" / ")
}

/// Puts each pair of [`PAIRS`] listed in one context on one row, where the
/// earlier of the two was.
fn merge_pairs(rows: &mut Vec<HelpRow>) {
    for (first, second) in PAIRS {
        while let Some((at_first, at_second)) = rows.iter().enumerate().find_map(|(at, row)| {
            let second_at = rows
                .iter()
                .position(|other| other.context == row.context && other.actions == [*second]);
            (row.actions == [*first])
                .then_some(second_at?)
                .map(|second_at| (at, second_at))
        }) {
            let (first_row, second_row) = (rows[at_first].clone(), rows[at_second].clone());
            rows[at_first.min(at_second)] = HelpRow {
                context: first_row.context,
                actions: vec![*first, *second],
                keys: format!("{}/{}", first_row.keys, second_row.keys),
                description: joined(&[&first_row.description, &second_row.description]),
            };
            rows.remove(at_first.max(at_second));
        }
    }
}
