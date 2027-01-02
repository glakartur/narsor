//! The screen: geometry, the header line and the shortcut bar.
//!
//! ```text
//! narsor · local ● live      harness claude-code (config) · slots 2/3 · ? 1 · ! 1
//! ╭▸ Tasks ─────────────────╮╭ NAR-14 Edit ───────────────────────────╮
//! │ ● NAR-14  edit          ││ details                                  │
//! │ …                       ││                                          │
//! ╰─────────────────────────╯╰──────────────────────────────────────────╯
//! keys …                                                    notification
//! ```
//!
//! There is no frame around the screen: the header is the first row, the
//! bar the last, and each panel between them draws its own frame
//! ([`Styles::panel`]) — rounded; in the focus role with a `▸` before the title
//! when it has the keys, grey when it does not (R1–R3).
//!
//! # Three layouts (origin §1)
//!
//! * `100` columns or more: the list is a narrow column ([`LIST_WIDTH`]) and
//!   the details take the rest — [`Screen::Split`];
//! * fewer than `100`: the list and the details switch full screen, `Enter`
//!   and `Esc` — [`Screen::Full`], showing whichever has the focus (so the
//!   one panel shown always has the focus frame, R5);
//! * fewer than [`MIN_WIDTH`]×[`MIN_HEIGHT`]: only a message asking for a
//!   bigger window — [`Screen::TooSmall`].
//!
//! [`areas`] is pure geometry, so `tests/tui_render.rs` checks the three
//! without drawing anything. [`render`] draws one frame of a
//! [`super::TaskApp`]: the header, the list, the details and the bar.
//!
//! The details are [`super::detail`]: they draw their frame and what is in
//! it into [`Areas::detail`].

use std::time::Instant;

use chrono::{DateTime, Utc};
use ratatui::layout::{Alignment, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::super::keymap::{self, Action, Context};
use super::super::scroll::one_line;
use super::super::style::{Role, Styles};
use super::detail::fit_cells;
use super::harness::HarnessHeader;
use super::list::{Counters, Slots};
use super::mouse::Panel;
use super::{
    actions, catalogue, detail, egress, history, new_task, repositories, usage, view_menu,
};
use super::{Focus, TaskApp, View};

/// The narrowest terminal that shows anything but a request for more room.
pub const MIN_WIDTH: u16 = 60;

/// The lowest terminal that shows anything but a request for more room.
pub const MIN_HEIGHT: u16 = 20;

/// From this width the list and the details sit side by side.
pub const SPLIT_MIN_WIDTH: u16 = 100;

/// The width of the list column in the split layout, its frame included.
pub const LIST_WIDTH: u16 = 28;

/// The share of the body the History list takes in the split layout, in
/// percent: its table has six columns, the details only a header and tabs.
pub const HISTORY_LIST_PERCENT: u16 = 50;

/// The least width the details of the History keep in the split layout, their
/// frame included, whatever the share above gives the list.
pub const HISTORY_DETAILS_MIN_WIDTH: u16 = 48;

/// The width of the list column of a body of `body_width` cells: the one of
/// the Tasks view, or, for the History, its share of the body, as much as
/// leaves the details their least width, and never less than the Tasks list.
pub fn list_width(body_width: u16, history: bool) -> u16 {
    if !history {
        return LIST_WIDTH;
    }
    let share = u32::from(body_width) * u32::from(HISTORY_LIST_PERCENT) / 100;
    let share = u16::try_from(share).unwrap_or(body_width);
    share
        .min(body_width.saturating_sub(HISTORY_DETAILS_MIN_WIDTH))
        .max(LIST_WIDTH)
}

/// Which of the three layouts a terminal gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// List and details side by side.
    Split,
    /// One of them at a time, full screen.
    Full,
    /// Too small for either.
    TooSmall,
}

/// Where everything goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Areas {
    /// Which layout it is.
    pub screen: Screen,
    /// The whole screen.
    pub outer: Rect,
    /// The first row: the header.
    pub header: Rect,
    /// The list, when it is shown.
    pub list: Option<Rect>,
    /// The details, when they are shown.
    pub detail: Option<Rect>,
    /// The shortcut bar and the notification.
    pub bar: Rect,
}

/// The first row of `area`: a single line for a notice above a body. Empty
/// when `area` has no height, so that nothing is drawn outside it.
pub fn first_row(area: Rect) -> Rect {
    Rect::new(area.x, area.y, area.width, area.height.min(1))
}

/// The layout for a terminal of `area`, with the focus on `focus`.
pub fn areas(area: Rect, focus: Focus) -> Areas {
    areas_for(area, focus, false)
}

/// As [`areas`], for a view that takes the `whole_body` — the region of the
/// list and the details as one area, in [`Areas::detail`], and no list
/// (Repositories and Automations, R20) — or not.
pub fn areas_for(area: Rect, focus: Focus, whole_body: bool) -> Areas {
    areas_of(area, focus, whole_body, false)
}

/// As [`areas_for`]; for the `history` the list is wider ([`list_width`]).
pub fn areas_of(area: Rect, focus: Focus, whole_body: bool, history: bool) -> Areas {
    let screen = if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        Screen::TooSmall
    } else if area.width < SPLIT_MIN_WIDTH {
        Screen::Full
    } else {
        Screen::Split
    };
    if screen == Screen::TooSmall {
        return Areas {
            screen,
            outer: area,
            header: Rect::default(),
            list: None,
            detail: None,
            bar: Rect::default(),
        };
    }
    let header = Rect::new(area.x, area.y, area.width, 1);
    let bar = Rect::new(area.x, area.y + area.height - 1, area.width, 1);
    let body = Rect::new(area.x, area.y + 1, area.width, area.height - 2);
    let (list, detail) = match (screen, focus) {
        _ if whole_body => (None, Some(body)),
        (Screen::Split, _) => {
            let width = list_width(body.width, history);
            let list = Rect::new(body.x, body.y, width, body.height);
            let detail = Rect::new(body.x + width, body.y, body.width - width, body.height);
            (Some(list), Some(detail))
        }
        (_, Focus::List) => (Some(body), None),
        (_, Focus::Details) => (None, Some(body)),
    };
    Areas {
        screen,
        outer: area,
        header,
        list,
        detail,
        bar,
    }
}

/// Draws one frame of `app`. `now` decides how old the data looks and
/// whether the notification is still on the bar.
pub fn render(frame: &mut Frame, app: &mut TaskApp, styles: &Styles, now: Instant) {
    render_at(frame, app, styles, now, Utc::now());
}

/// Draws one frame using the supplied UTC clock for task activity ages.
pub fn render_at(
    frame: &mut Frame,
    app: &mut TaskApp,
    styles: &Styles,
    now: Instant,
    now_utc: DateTime<Utc>,
) {
    let areas = areas_of(
        frame.area(),
        app.focus(),
        app.takes_whole_body(),
        app.history().is_some(),
    );
    // The mouse reaches only what this frame draws.
    app.panels_mut().clear();
    if areas.screen == Screen::TooSmall {
        render_too_small(frame, areas.outer, styles);
        if app.form_confirming() {
            crate::tui::form::confirm::render(frame, areas.outer, styles);
        }
        // The help takes the keys here too, so it is drawn here too.
        if app.is_help_open() {
            app.render_help(frame, overlay_area(areas.outer), styles);
        }
        // The menu stays visible, at the corner; the view name it hangs
        // from is not drawn, and the mouse reaches nothing here.
        super::sign_in::render(frame, areas.outer, app, styles);
        app.view_menu.set_name_area(None);
        view_menu::render(frame, areas.outer, app, styles);
        return;
    }

    let stale = app.connection().is_stale();
    let name = render_header(frame, areas.header, app, styles, now);
    app.view_menu.set_name_area(Some(name));

    let list_focused = app.keys_on_list();
    if let Some(list_area) = areas.list {
        app.panels_mut().record(Panel::List, list_area);
        if let View::History(open) = &mut app.view {
            history::render_list(frame, list_area, open, styles, list_focused, stale);
        } else {
            let mark = (app.is_refreshing() && !app.list().tasks().is_empty())
                .then(|| app.loading_glyph());
            app.list_mut().set_title_mark(mark);
            app.list_mut()
                .render(frame, list_area, styles, list_focused, stale, now_utc);
            if app.list().tasks().is_empty() && app.list().pending().is_empty() {
                render_empty(frame, list_area, app, styles);
            }
        }
    }
    app.unplace_action_panel();
    if let Some(detail_area) = areas.detail {
        app.panels_mut().record(Panel::Details, detail_area);
        render_view(frame, detail_area, app, styles, stale);
    }
    render_bar(frame, areas.bar, app, styles, now, now_utc);
    let body = overlay_area(areas.outer);
    if let Some(place) = actions::render(frame, body, app, styles) {
        app.panels_mut().record(Panel::Overlay, place);
    }
    if app.form_confirming() {
        crate::tui::form::confirm::render(frame, body, styles);
    }
    if app.is_help_open() {
        app.render_help(frame, body, styles);
    }
    // The sign-in window takes every key; only the view menu (its `q`) goes
    // over it.
    super::sign_in::render(frame, body, app, styles);
    // Last, over everything; the view keeps drawing under it (AE1).
    view_menu::render(frame, areas.outer, app, styles);
}

/// Where the overlays go: between the header and the bar, a column in from
/// either side of the screen.
fn overlay_area(screen: Rect) -> Rect {
    Rect::new(
        screen.x + 1,
        screen.y + 1,
        screen.width.saturating_sub(2),
        screen.height.saturating_sub(2),
    )
}

/// Draws what the details area shows: the details of the selected task, or
/// the view `N` or the view menu opened.
fn render_view(frame: &mut Frame, area: Rect, app: &mut TaskApp, styles: &Styles, stale: bool) {
    let focused = app.focus == Focus::Details;
    let hyperlinks = app.detail.hyperlinks();
    let axis_rows = app.detail.axis_rows();
    let glyph = app.loading_glyph();
    let still = app.standing_glyph();
    let loading = app.loading_label("loading…");
    let can_edit = app.has_catalogue_folder();
    let catalogue_loading = app.is_loading().then(|| app.loading_glyph());
    if let View::Opening(kind) = app.view {
        let text = app.loading_label("loading…");
        let inner = styles.render_panel(frame, area, kind.title(), focused);
        frame.render_widget(
            Paragraph::new(Line::styled(text, styles.of(Role::Done))),
            inner,
        );
        return;
    }
    match &mut app.view {
        View::Opening(_) => {}
        View::Tasks => detail::render(frame, area, app, styles, stale),
        View::NewTask(form) => new_task::render(frame, area, form, styles, focused),
        View::History(open) => {
            let look = history::DetailsLook {
                focused,
                stale,
                hyperlinks,
                glyph,
                still,
                axis_rows,
            };
            if let Some(content) = history::render_details(frame, area, open, styles, look) {
                app.panels.record(Panel::Content, content);
            }
        }
        View::Repositories(open) => {
            repositories::render(frame, area, open, styles, focused, can_edit)
        }
        View::Queues(open) => {
            crate::tui::queues::render(frame, area, open, styles, focused, &loading)
        }
        View::Catalogue(dialog) => {
            catalogue::render(frame, area, dialog, catalogue_loading, styles)
        }
        View::Egress(open) => egress::render(frame, area, open, styles, focused),
    }
}

fn render_too_small(frame: &mut Frame, area: Rect, styles: &Styles) {
    let lines = vec![
        Line::styled(
            "Terminal too small — enlarge the window",
            styles.of(Role::Attention),
        ),
        Line::styled(
            format!(
                "min. {MIN_WIDTH}×{MIN_HEIGHT}, now {}×{}",
                area.width, area.height
            ),
            styles.of(Role::Done),
        ),
    ];
    let top = area.y + area.height.saturating_sub(2) / 2;
    let centred = Rect::new(
        area.x,
        top,
        area.width,
        area.height.saturating_sub(top - area.y).min(2),
    );
    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), centred);
}

/// The header row: [`header_left`] from the left edge, the view name right
/// after it ([`view_name`]), [`header_right`] at the right edge, shortened by
/// [`header_lines`] to fit. The view name is never cut (R4, KTD9); the right
/// part wins the room left, and the left one is cut at both. Returns where
/// the view name went: the view menu hangs under it and the mouse finds it.
fn render_header(
    frame: &mut Frame,
    area: Rect,
    app: &TaskApp,
    styles: &Styles,
    now: Instant,
) -> Rect {
    let (left, name, right) = header_lines(app, styles, now, usize::from(area.width));
    let cells = |line: &Line| u16::try_from(line.width()).unwrap_or(u16::MAX);
    let name_width = cells(&name).min(area.width);
    let right_width = cells(&right).min(area.width - name_width);
    let left_width = cells(&left).min(area.width - name_width - right_width);
    frame.render_widget(
        Paragraph::new(left),
        Rect::new(area.x, area.y, left_width, area.height),
    );
    let name_area = Rect::new(area.x + left_width, area.y, name_width, area.height);
    frame.render_widget(Paragraph::new(name), name_area);
    frame.render_widget(
        Paragraph::new(right),
        Rect::new(
            area.x + area.width - right_width,
            area.y,
            right_width,
            area.height,
        ),
    );
    // The trailing blank is not a part of the name.
    Rect::new(
        name_area.x,
        name_area.y,
        name_area.width.saturating_sub(1),
        name_area.height.min(1),
    )
}

/// `▾ Tasks`: the view shown, and the mark that it opens a menu.
fn view_name(app: &TaskApp, styles: &Styles) -> Line<'static> {
    Line::from(Span::styled(
        format!("▾ {} ", app.main_view().title()),
        styles.strong(Role::Focus),
    ))
}

/// How far the header gave up detail to fit, step by step (R12): first the
/// slots, then the age of the data, then `(config)` becomes `(cfg)`,
/// then the connection's name. What is still missing comes off the harness
/// name. The counters `? n · ! n` always stay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Fit {
    Full,
    NoSlots,
    NoAge,
    ShortConfig,
    NoName,
}

impl Fit {
    const ALL: [Fit; 5] = [
        Fit::Full,
        Fit::NoSlots,
        Fit::NoAge,
        Fit::ShortConfig,
        Fit::NoName,
    ];
}

/// The three parts of the header for `width` columns — the left, the view
/// name, the right — shortened in the order of [`Fit`] until they fit. The
/// view name never shortens.
fn header_lines(
    app: &TaskApp,
    styles: &Styles,
    now: Instant,
    width: usize,
) -> (Line<'static>, Line<'static>, Line<'static>) {
    let name = view_name(app, styles);
    let width = width.saturating_sub(name.width());
    let [shorter @ .., tightest] = Fit::ALL;
    for fit in shorter {
        let left = header_left(app, styles, now, fit);
        let right = header_right(app, styles, fit, usize::MAX);
        if left.width() + right.width() <= width {
            return (left, name, right);
        }
    }
    let left = header_left(app, styles, now, tightest);
    let right = header_right(app, styles, tightest, usize::MAX);
    let over = (left.width() + right.width()).saturating_sub(width);
    if over == 0 {
        return (left, name, right);
    }
    let harness = harness_name(app).chars().count();
    let room = harness.saturating_sub(over).max(1);
    (left, name, header_right(app, styles, tightest, room))
}

/// `narsor · name ● live`, and how old the data is when it is not live.
fn header_left(app: &TaskApp, styles: &Styles, now: Instant, fit: Fit) -> Line<'static> {
    let connection = app.connection();
    let mut spans = vec![Span::styled(" narsor ", styles.of(Role::Focus))];
    if fit < Fit::NoName {
        spans.push(Span::styled(
            format!("· {} ", connection.name()),
            styles.of(Role::Calm),
        ));
    }
    spans.push(connection.status(now).span(styles));
    if fit < Fit::NoAge {
        if let Some(age) = connection.age_label(now) {
            spans.push(Span::styled(format!(" · {age}"), styles.of(Role::Done)));
        }
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}

/// The name of the harness the header shows, before any cut.
fn harness_name(app: &TaskApp) -> String {
    match app.harness_header() {
        HarnessHeader::Unknown => "?".to_string(),
        HarnessHeader::Pending(name) | HarnessHeader::Known { name, .. } => one_line(name),
    }
}

/// `harness claude-code (config)`, `harness opencode`, `harness ?`, or
/// `harness opencode…` while a change waits for its answer. The name is cut
/// to `room` columns.
fn harness_spans(app: &TaskApp, styles: &Styles, fit: Fit, room: usize) -> Vec<Span<'static>> {
    let name = fit_cells(&harness_name(app), room);
    let mut spans = vec![
        Span::styled("harness ", styles.of(Role::Done)),
        Span::styled(name, styles.of(Role::Calm)),
    ];
    match app.harness_header() {
        HarnessHeader::Pending(_) => spans.push(Span::styled("…", styles.of(Role::Done))),
        HarnessHeader::Known {
            configured: true, ..
        } => {
            let note = if fit < Fit::ShortConfig {
                " (config)"
            } else {
                " (cfg)"
            };
            spans.push(Span::styled(note, styles.of(Role::Done)));
        }
        _ => {}
    }
    spans
}

/// `harness … · slots 2/3 · ? 1 · ! 1`; the slots go once `fit` says so.
fn header_right(app: &TaskApp, styles: &Styles, fit: Fit, room: usize) -> Line<'static> {
    let Counters {
        questions,
        problems,
    } = app.list().counters();
    let separator = || Span::styled(" · ", styles.of(Role::Done));
    let mut spans = vec![Span::raw(" ")];
    spans.extend(harness_spans(app, styles, fit, room));
    if fit < Fit::NoSlots {
        if let Some(Slots { used, limit }) = app.list().slots() {
            let text = match limit {
                Some(limit) => format!("slots {used}/{limit}"),
                None => format!("slots {used}"),
            };
            spans.push(separator());
            spans.push(Span::styled(text, styles.of(Role::Calm)));
        }
    }
    let count_role = |count: usize, role: Role| if count == 0 { Role::Done } else { role };
    spans.push(separator());
    spans.push(Span::styled(
        format!("? {questions}"),
        styles.of(count_role(questions, Role::Attention)),
    ));
    spans.push(separator());
    spans.push(Span::styled(
        format!("! {problems}"),
        styles.of(count_role(problems, Role::Problem)),
    ));
    spans.push(Span::raw(" "));
    Line::from(spans)
}

fn render_empty(frame: &mut Frame, area: Rect, app: &TaskApp, styles: &Styles) {
    let text = if app.is_refreshing() {
        app.loading_label("loading tasks…")
    } else if app.connection().is_live() {
        "no tasks".to_string()
    } else {
        "no data".to_string()
    };
    let line = Line::styled(format!(" {text}"), styles.of(Role::Done));
    // Inside the list's frame, on its first row.
    frame.render_widget(
        Paragraph::new(line),
        Rect::new(
            area.x + 1,
            area.y + 1,
            area.width.saturating_sub(2),
            area.height.saturating_sub(2).min(1),
        ),
    );
}

/// The bottom bar: the `? help` hint on the left, except while a notification
/// is up, which takes the place of every shortcut, `?` included, and shows on
/// the left from the first column. On the right the mouse-off mark and the
/// usage limits. Without a notification the right side takes the room it
/// needs up to the whole row and the hint gets what is left but one column;
/// with one, the notification is drawn whole first and the right side gets the
/// room left but one column. Public so a test can draw it into an area that
/// does not start at the corner of the screen.
pub fn render_bar(
    frame: &mut Frame,
    area: Rect,
    app: &TaskApp,
    styles: &Styles,
    now: Instant,
    now_utc: DateTime<Utc>,
) {
    if app.view_menu().is_open() {
        // Only the menu's keys: it takes every key while it is open.
        let hints = keymap::modal_hint_line(Context::ViewMenu, styles, usize::from(area.width));
        frame.render_widget(Paragraph::new(hints), area);
        return;
    }
    if let Some(hints) = app.sign_in_hints() {
        // Only the window's keys: it takes every key while it is shown.
        let hints = keymap::hint_line_from(hints, styles, usize::from(area.width));
        frame.render_widget(Paragraph::new(hints), area);
        return;
    }
    if matches!(app.view, View::Opening(_)) {
        // The keys `on_opening_key` takes: `Esc`, and `q`, which opens the
        // view menu on Quit, as everywhere (R9).
        let hints = vec![
            (
                keymap::Key::code(crossterm::event::KeyCode::Esc).display(),
                "back",
            ),
            (
                keymap::key_of(Context::Global, Action::Quit).unwrap_or_default(),
                "quit",
            ),
        ];
        let hints = keymap::hint_line_from(hints, styles, usize::from(area.width));
        frame.render_widget(Paragraph::new(hints), area);
        return;
    }
    let room = usize::from(area.width);
    let (left, right) = if let Some(news) = bar_news(app, styles, now, room) {
        let left_width = news.width().min(room);
        let right = bar_right(
            app,
            styles,
            now_utc,
            room.saturating_sub(left_width + 1),
            true,
        );
        (news, right)
    } else {
        let right = bar_right(app, styles, now_utc, room, false);
        let hints_width = room.saturating_sub(right.width().min(room) + 1);
        (bar_hints(app, styles, hints_width), right)
    };
    frame.render_widget(Paragraph::new(left), area);
    let right_width = right.width().min(room);
    if right_width > 0 {
        let width = u16::try_from(right_width).unwrap_or(area.width);
        frame.render_widget(
            Paragraph::new(right).alignment(Alignment::Right),
            Rect::new(area.x + area.width - width, area.y, width, 1),
        );
    }
}

/// The keys on the left of the bar: `L` first while a sign-in is offered,
/// then the hint of the place.
fn bar_hints(app: &TaskApp, styles: &Styles, width: usize) -> Line<'static> {
    if !app.sign_in_offered() {
        return keymap::hint_line(app.key_context(), styles, width);
    }
    let sign_in = keymap::key_of(Context::Global, Action::SignIn).unwrap_or_default();
    let mut line = keymap::hint_line_from(vec![(sign_in, "sign in")], styles, width);
    let rest = keymap::hint_line(
        app.key_context(),
        styles,
        width.saturating_sub(line.width()),
    );
    line.spans.extend(rest.spans);
    line
}

/// What the bar says while the mouse is not reported, before what else is on
/// its right: the operator switched it off and `F5` gives it back.
const MOUSE_OFF_MARK: &str = "mouse off [F5] ";

/// The right of the bar in at most `room` columns: the mouse-off mark when the
/// mouse is off, then the usage limits. Beside a notification (`beside_news`)
/// the mark shows whole or not at all, and the limits are whole harnesses
/// from the first or nothing; otherwise the limits are cut with `…`.
fn bar_right(
    app: &TaskApp,
    styles: &Styles,
    now_utc: DateTime<Utc>,
    room: usize,
    beside_news: bool,
) -> Line<'static> {
    let mut spans = Vec::new();
    let mut rest = room;
    if !app.mouse_captured() {
        let mark = Span::styled(MOUSE_OFF_MARK, styles.of(Role::Attention));
        if !beside_news || mark.width() <= room {
            rest = room.saturating_sub(mark.width());
            spans.push(mark);
        }
    }
    if let Some(state) = app.harness_usage() {
        spans.extend(if beside_news {
            usage::whole_harness_spans(state, now_utc, styles, rest)
        } else {
            usage::bar_spans(state, now_utc, styles, rest)
        });
    }
    Line::from(spans)
}

/// The notification for the left of the bar in at most `room` columns, cut
/// with `…` when longer (a held one, which may end in a path, from the
/// directory side); `None` while none is up.
fn bar_news(app: &TaskApp, styles: &Styles, now: Instant, room: usize) -> Option<Line<'static>> {
    let (note, held) = app.notifier().span(styles, now)?;
    let text = if held {
        fit_path(&note.content, room)
    } else {
        fit_cells(&note.content, room)
    };
    Some(Line::from(Span::styled(text, note.style)))
}

/// `text`, which ends in a path, in at most `width` cells. When it is
/// longer, characters go from the start of the path's directory part, where
/// `…` marks the cut; the words before the path go too once they and the
/// file name do not fit together. The file name is cut only when it alone is
/// wider than `width`. Text without a path is cut at the end.
fn fit_path(text: &str, width: usize) -> String {
    let cells = |part: &str| Span::raw(part).width();
    if cells(text) <= width {
        return text.to_string();
    }
    let Some(path_start) = text.find('/') else {
        return fit_cells(text, width);
    };
    let (words, path) = text.split_at(path_start);
    let name = path.rsplit('/').next().unwrap_or_default();
    let words = if cells(words) + 1 + cells(name) <= width {
        words
    } else {
        ""
    };
    let room = width.saturating_sub(cells(words) + 1);
    let mut tail = path.len();
    let mut used = 0;
    for (index, character) in path.char_indices().rev() {
        let wide = cells(character.encode_utf8(&mut [0; 4]));
        if used + wide > room {
            break;
        }
        used += wide;
        tail = index;
    }
    format!("{words}…{}", &path[tail..])
}

/// The context whose keys the bar and help describe.
pub fn context_of(focus: Focus) -> Context {
    match focus {
        Focus::List => Context::List,
        Focus::Details => Context::Details,
    }
}
